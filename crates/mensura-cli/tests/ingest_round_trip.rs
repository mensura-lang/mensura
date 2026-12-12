//! The M4 loop end to end: ingest a batch, then materialize the views over
//! it (`docs/toolkit/05-ingestion.md`, ADRs 0033 and 0034).
//!
//! This exercises the whole slice against the committed fleet example: the
//! typed decoder, the delta-shaped write path, and the
//! completeness-by-mechanism that lets `machine_temperature` reduce with
//! no `assume { complete }` anywhere in the program.

use mensura_runtime::{
    Delta, SqliteBackend, StorageBackend, Value, decode_jsonl, materialize_views,
};
use mensura_syntax::{parse, tokenize};
use mensura_types::{ResolvedProgram, Schema};

const FLEET: &str = include_str!("../../../docs/examples/fleet-monitoring.mensura");

fn resolve(src: &str) -> ResolvedProgram {
    let tokens = tokenize(src).expect("should lex");
    let program = parse(&tokens).expect("should parse");
    mensura_types::resolve(&program).expect("should resolve")
}

fn table<'a>(program: &'a ResolvedProgram, name: &str) -> &'a Schema {
    program
        .schemas
        .iter()
        .find(|s| s.store == name)
        .unwrap_or_else(|| panic!("no table named {name}"))
}

/// Open a database with every table of `program` created.
fn seeded(program: &ResolvedProgram) -> SqliteBackend {
    let mut db = SqliteBackend::open_in_memory().expect("in-memory database");
    for schema in &program.schemas {
        db.ensure_store(schema).expect("create table");
    }
    db
}

#[test]
fn ingesting_the_fleet_registry_feeds_its_views() {
    let program = resolve(FLEET);
    let mut db = seeded(&program);

    // `readings` has no `domain`, so it needs no machines to reference; the
    // views below nonetheless read both tables.
    let machines = table(&program, "machines");
    let rows = decode_jsonl(
        machines,
        r#"{"machine_id":"m-01","commissioned":"2026-01-05","activated":"2026-01-09T08:00:00Z","status":"operational","last_service":null}
{"machine_id":"m-02","commissioned":"2026-02-11","activated":"2026-02-15T09:30:00Z","status":"degraded","last_service":"2026-06-01"}
"#,
    )
    .expect("machines decode");
    assert_eq!(
        db.apply(&machines.shape(), &Delta::appending(rows))
            .expect("append machines")
            .inserted,
        2
    );

    // The producer emits a local offset; the decoder stores normalized UTC
    // (ADR 0036 decision 7), and the views below order by the stored form.
    let readings = table(&program, "readings");
    let rows = decode_jsonl(
        readings,
        r#"{"machine_id":"m-01","taken_at":"2026-07-30T12:00:00+02:00","temperature":300.0}
{"machine_id":"m-01","taken_at":"2026-07-31T12:00:00+02:00","temperature":312.5}
{"machine_id":"m-02","taken_at":"2026-07-31T12:00:00+02:00","temperature":355.0}
"#,
    )
    .expect("readings decode");
    assert_eq!(
        db.apply(&readings.shape(), &Delta::appending(rows))
            .expect("append readings")
            .inserted,
        3
    );

    let materialized = materialize_views(&mut db, &program)
        .expect("materialize")
        .views;
    let count = |name: &str| {
        materialized
            .iter()
            .find(|(n, _)| n == name)
            .unwrap_or_else(|| panic!("no view named {name}"))
            .1
    };

    // The payoff: a reducing fold over the registry, with no completeness
    // discharge anywhere in the program (ADR 0033).  One row per machine,
    // carrying that machine's maximum.
    assert_eq!(count("machine_temperature"), 2);
    let peaks = db
        .scan(
            &program
                .views
                .iter()
                .find(|v| v.name == "machine_temperature")
                .expect("the view")
                .shape(),
        )
        .expect("scan");
    assert_eq!(
        peaks,
        vec![
            vec![Value::Text("m-01".into()), Value::Real(312.5)],
            vec![Value::Text("m-02".into()), Value::Real(355.0)],
        ]
    );

    // The windowed view emits one row per input row, and `overheating`
    // filters against the 350 K threshold, so only m-02's reading survives.
    assert_eq!(count("reading_trend"), 3);
    assert_eq!(count("overheating"), 1);
    // `attention_needed` reads `machines`, where m-02 is degraded.
    assert_eq!(count("attention_needed"), 1);
}

#[test]
fn a_bad_record_stops_the_batch_before_anything_is_written() {
    // The decode runs over the whole batch first, so a bad record at the end
    // means no write is attempted at all.
    let program = resolve(FLEET);
    let db = seeded(&program);
    let readings = table(&program, "readings");

    let err = decode_jsonl(
        readings,
        r#"{"machine_id":"m-01","taken_at":"2026-07-30T12:00:00Z","temperature":300.0}
{"machine_id":"m-02","taken_at":"2026-07-31T12:00:00Z","temperature":"warm"}
"#,
    )
    .expect_err("the second record's temperature is not a number");
    assert_eq!(err.record, 2);
    assert!(err.message.contains("temperature"), "{err}");
    assert!(db.scan(&readings.shape()).expect("scan").is_empty());
}

#[test]
fn a_key_spelled_composed_and_decomposed_is_one_key() {
    // Strings are NFC at ingestion (ADR 0054): `m-é` composed and `m-e`
    // plus a combining acute are the same key, so the second batch is the
    // first one again (skipped as a repeat) instead of a lookalike machine.
    let program = resolve(FLEET);
    let mut db = seeded(&program);
    let machines = table(&program, "machines");

    let composed = decode_jsonl(
        machines,
        r#"{"machine_id":"m-é","commissioned":"2026-01-05","activated":"2026-01-09T08:00:00Z","status":"operational","last_service":null}
"#,
    )
    .expect("composed decodes");
    let decomposed = decode_jsonl(
        machines,
        r#"{"machine_id":"m-é","commissioned":"2026-01-05","activated":"2026-01-09T08:00:00Z","status":"operational","last_service":null}
"#,
    )
    .expect("decomposed decodes");
    assert_eq!(composed, decomposed, "the two payloads decode to one row");

    db.apply(&machines.shape(), &Delta::appending(composed))
        .expect("append the composed spelling");
    let again = db
        .apply(&machines.shape(), &Delta::appending(decomposed))
        .expect("the decomposed spelling is the same row");
    assert_eq!((again.inserted, again.skipped), (0, 1));
    let stored = db.scan(&machines.shape()).expect("scan");
    assert_eq!(stored.len(), 1);
    assert_eq!(stored[0][0], Value::Text("m-\u{e9}".into()));
}

#[test]
fn a_store_accepts_late_rows() {
    // ADR 0037 decision 4: the `lateness` contract belongs to the registry
    // (its rejections are tested in the runtime's `sqlite.rs`).  A store's
    // intake carries no watermark, so it accepts arbitrarily late rows.
    let src = r#"
        unit Reading { machine_id: text  taken_at: instant }
        store observations {
          unit { Reading }
          attr { temperature: real }
        }
    "#;
    let program = resolve(src);
    let mut db = seeded(&program);
    let observations = table(&program, "observations");

    let fresh = r#"{"machine_id":"m-01","taken_at":"2026-08-10T10:31:12Z","temperature":300.0}
"#;
    let late = r#"{"machine_id":"m-01","taken_at":"2026-08-10T10:20:45Z","temperature":301.0}
"#;
    for payload in [fresh, late] {
        let rows = decode_jsonl(observations, payload).expect("decodes");
        db.apply(&observations.shape(), &Delta::appending(rows))
            .expect("a store accepts late rows");
    }
    assert_eq!(db.scan(&observations.shape()).expect("scan").len(), 2);
}

#[test]
fn a_single_row_store_takes_one_row_and_feeds_its_lookups() {
    // ADR 0067 decision 9: ingestion into a store of a unit with no fields
    // follows the keyed rule at the empty key, and a keyless lookup reads
    // the one row; the keyless statistic materializes as one row.
    let src = r#"
        import bag
        unit Fleet {}
        unit Reading { ts: int }
        store settings { unit { Fleet } attr { cap: real } }
        store readings { unit { Reading } attr { temperature: real } }
        view over {
          readings |> lookup_total settings
                   |> flat_map |_, r| if r.temperature > r.cap then r else ()
        }
        view hottest {
          readings |> demote ts |> assume { complete }
                   |> map_bags |_, b| (.top = bag.max b.temperature)
        }
    "#;
    let program = resolve(src);
    let mut db = seeded(&program);
    let settings = table(&program, "settings");
    let append = |db: &mut SqliteBackend, payload: &str| {
        let rows = decode_jsonl(settings, payload).expect("decodes");
        db.apply(&settings.shape(), &Delta::appending(rows))
    };
    append(&mut db, "{\"cap\":80.0}\n{\"cap\":90.0}\n").expect_err("two rows");
    append(&mut db, "{\"cap\":80.0}\n").expect("one row");
    let again = append(&mut db, "{\"cap\":80.0}\n").expect("the same row");
    assert_eq!((again.inserted, again.skipped), (0, 1));
    append(&mut db, "{\"cap\":85.0}\n").expect_err("a different row");

    let readings = table(&program, "readings");
    let rows = decode_jsonl(
        readings,
        "{\"ts\":1,\"temperature\":70.0}\n{\"ts\":2,\"temperature\":95.0}\n",
    )
    .expect("decodes");
    db.apply(&readings.shape(), &Delta::appending(rows))
        .expect("append readings");
    let materialized = materialize_views(&mut db, &program)
        .expect("materialize")
        .views;
    let count = |name: &str| {
        materialized
            .iter()
            .find(|(n, _)| n == name)
            .expect("view")
            .1
    };
    assert_eq!(count("over"), 1);
    assert_eq!(count("hottest"), 1);
}
