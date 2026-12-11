//! Unrepresentable results at materialization (ADR 0060 decision 3): a
//! view drops the outputs that hold one and keeps the rest, a view reading
//! it drops exactly the outputs that depend on them, and a failure no
//! single output can carry drops the view's whole output.  Each drop is
//! reported, and every view it touches is degraded.

use mensura_runtime::{SqliteBackend, StorageBackend, materialize_views};

const SOURCE: &str = r#"
import bag

unit Reading {
  site: text
  seq: int
}

store readings {
  unit { Reading }
  attr { n: int }
}

view squared {
  readings |> flat_map |_, r| (.sq = r.n * r.n)
}

view per_site {
  squared |> demote seq
          |> assume { complete }
          |> map_bags |_, b| (.total = bag.sum b.sq)
}

view large {
  readings |> flat_map |_, r| if r.n * r.n > 10 then r else ()
}

view large_count {
  large |> demote seq
        |> assume { complete }
        |> map_bags |_, b| (.count = #b)
}
"#;

#[test]
fn an_unrepresentable_output_is_dropped_and_reported() {
    let tokens = mensura_syntax::tokenize(SOURCE).expect("should lex");
    let program = mensura_syntax::parse(&tokens).expect("should parse");
    let program = mensura_types::resolve(&program).expect("should resolve");

    let mut db = SqliteBackend::open_in_memory().unwrap();
    for schema in &program.schemas {
        db.ensure_store(schema).unwrap();
    }
    // `north`'s second reading squares past the `int` range.
    db.execute_sql(&format!(
        r#"INSERT INTO "readings" VALUES
             ('north', 1, 2),
             ('north', 2, {}),
             ('south', 3, 3);"#,
        i64::MAX
    ))
    .unwrap();

    let materialized = materialize_views(&mut db, &program).expect("never stalls");
    assert_eq!(
        materialized.views,
        vec![
            ("squared".to_string(), 2),
            ("per_site".to_string(), 1),
            ("large".to_string(), 0),
            ("large_count".to_string(), 0),
        ]
    );
    let key = |pairs: &[(&str, &str)]| {
        Some(
            pairs
                .iter()
                .map(|(c, v)| (c.to_string(), v.to_string()))
                .collect::<Vec<_>>(),
        )
    };
    let dropped: Vec<_> = materialized
        .dropped
        .iter()
        .map(|d| (d.view.as_str(), d.key.clone()))
        .collect();
    assert_eq!(
        dropped,
        vec![
            // The reading itself, then the site total that reads it: not a
            // total over the readings that survived.
            ("squared", key(&[("seq", "2"), ("site", "north")])),
            ("per_site", key(&[("site", "north")])),
            // A filter whose condition cannot be computed leaves no output
            // known, and a view reading it has no input.
            ("large", None),
            ("large_count", None),
        ]
    );
    assert!(materialized.dropped[0].reason.contains("overflow in `*`"));
    assert!(materialized.dropped[3].reason.contains("reads `large`"));
    assert_eq!(materialized.degraded.len(), 4);
}
