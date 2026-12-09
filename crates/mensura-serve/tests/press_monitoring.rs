//! The bridged demonstration's criterion as a test (ADR 0049 decision 9).
//!
//! Runs the stand-in program, `docs/examples/press-monitoring.mensura`,
//! through the HTTP projection over rows from a deterministic generator.
//! The generator models a few presses with a varying number of sensors, one
//! reading per sensor per second, temperatures following the set point with
//! noise, warm-up ramps, and a set point change, and injects each defect the
//! criterion names, every one paired with the status the intake must answer.
//! The floor follows the replay's own cursor (decision 7), never the host's
//! clock.
//!
//! A simulator finds only the defects it was given; the rehearsal on the
//! platform's own data is what finds the others.  This test pins the
//! contract that rehearsal exercises.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use axum::Router;
use axum::body::Body;
use axum::http::{Request, StatusCode, header};
use mensura_runtime::SqliteBackend;
use mensura_serve::{AppState, Config, StartError, auth, frontend, materialize_once, router};
use serde_json::{Value, json};
use tower::ServiceExt;

const PROGRAM: &str = include_str!("../../../docs/examples/press-monitoring.mensura");

const BRIDGE: &str = "bridge-token";
const FLOOR: &str = "floor-token";
const INVENTORY: &str = "inventory-token";
const READER: &str = "reader-token";

/// The replay starts here; every sensor is activated at the same instant,
/// on the grid, so its first full window is the replay's first.
const START_HOUR: u64 = 6;
/// Three hours of history: the bound is one hour, so a quarter-hour window
/// of a sensor that stopped reporting closes only once the replay's cursor
/// is an hour and a quarter past it.
const DURATION: u64 = 3 * 3600;
const BOUND: u64 = 3600;
/// One batch per replayed minute, as the bridge posts.
const BATCH: u64 = 60;

/// The runtime configuration of decision 7: the bridge writes and never
/// advances a floor, the floor caller does nothing else, and readers read.
fn config() -> Config {
    let text = format!(
        r#"
program   = "press-monitoring.mensura"
database  = {{ env = "MENSURA_PRESS_TEST_UNUSED" }}
namespace = "press"
listen    = "127.0.0.1:0"

[limits]
max_body_bytes    = 8388608
min_position_wait = "150ms"

[[principal]]
id           = "spiffe://plant.example/connector/telemetry-bridge/press"
token_sha256 = "{}"
scopes       = ["write:readings", "write:faults"]

[[principal]]
id           = "spiffe://plant.example/service/press-floor"
token_sha256 = "{}"
scopes       = ["floor:readings", "floor:faults"]

[[principal]]
id           = "spiffe://plant.example/operator/press-inventory"
token_sha256 = "{}"
scopes       = ["write:sensors"]

[[principal]]
id           = "spiffe://plant.example/service/press-dashboard"
token_sha256 = "{}"
scopes       = ["read:all"]
"#,
        auth::digest(BRIDGE),
        auth::digest(FLOOR),
        auth::digest(INVENTORY),
        auth::digest(READER),
    );
    Config::parse(&text, Path::new("/tmp")).expect("valid configuration")
}

fn program(src: &str) -> mensura_types::ResolvedProgram {
    frontend::resolve_source(Path::new("press-monitoring.mensura"), src).expect("resolves")
}

fn temp_db(tag: &str) -> PathBuf {
    std::env::temp_dir().join(format!(
        "mensura-press-{tag}-{}-{}.db",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ))
}

// ---------------------------------------------------------------------------
// the generator

/// A small deterministic PRNG (SplitMix64), so the generator needs no
/// dependency and every run sees the same rows.
struct Rng(u64);

impl Rng {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9e37_79b9_7f4a_7c15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        z ^ (z >> 31)
    }

    /// Uniform in `[-1, 1)`.
    fn unit(&mut self) -> f64 {
        (self.next() >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
struct Sensor {
    serial: &'static str,
    sensor: i64,
}

/// Press A carries three sensors and a controller that reports its set
/// point; press B carries two and does not.  Press C is commissioned and
/// inventoried, and its one sensor never reports.
const REPORTING: [Sensor; 5] = [
    Sensor {
        serial: "A",
        sensor: 1,
    },
    Sensor {
        serial: "A",
        sensor: 2,
    },
    Sensor {
        serial: "A",
        sensor: 3,
    },
    Sensor {
        serial: "B",
        sensor: 1,
    },
    Sensor {
        serial: "B",
        sensor: 2,
    },
];
const NEVER: Sensor = Sensor {
    serial: "C",
    sensor: 1,
};
/// A press the inventory does not list.
const UNLISTED: Sensor = Sensor {
    serial: "Z",
    sensor: 1,
};

/// The sensor that buffers through a short outage and flushes within the
/// bound, and the window of that outage in seconds.
const BUFFERED: Sensor = REPORTING[0];
const BUFFERED_OUTAGE: (u64, u64) = (20 * 60, 25 * 60);
/// The sensor whose buffer arrives past the bound, the outage, and when the
/// flush is attempted.
const OVERAGE: Sensor = REPORTING[1];
const OVERAGE_OUTAGE: (u64, u64) = (10 * 60, 12 * 60);
const OVERAGE_FLUSH: u64 = 80 * 60;
/// The sensor that reports faults in bursts instead of temperatures.
const FAULTY: Sensor = REPORTING[3];
const BURSTS: [(u64, u64, &str); 2] = [
    (33 * 60, 33 * 60 + 30, "over_range"),
    (70 * 60, 70 * 60 + 20, "no_value"),
];
/// The sensor that stops reporting for good.
const STOPPING: Sensor = REPORTING[4];
const STOPS_AT: u64 = 40 * 60;

fn instant(offset: u64) -> String {
    let s = START_HOUR * 3600 + offset;
    format!(
        "2026-03-02T{:02}:{:02}:{:02}Z",
        s / 3600,
        (s / 60) % 60,
        s % 60
    )
}

/// An instant as the read path serves it: normalized UTC, milliseconds.
fn served(offset: u64) -> String {
    instant(offset).replace('Z', ".000Z")
}

fn key(s: Sensor, offset: u64) -> serde_json::Map<String, Value> {
    let mut m = serde_json::Map::new();
    m.insert("sensor.plant".into(), json!("north"));
    m.insert("sensor.serial".into(), json!(s.serial));
    m.insert("sensor.sensor".into(), json!(s.sensor));
    m.insert("taken_at".into(), json!(instant(offset)));
    m
}

/// The set point the press's controller holds at `offset`, in kelvin (the
/// bridge has already converted from Celsius): 180 C, raised to 200 C an
/// hour and a half in.
fn setpoint(offset: u64) -> f64 {
    if offset < 90 * 60 { 453.15 } else { 473.15 }
}

/// One reading: a ten-minute warm-up ramp from ambient, then the set point
/// with noise, following a set point change with a short lag.
fn temperature(rng: &mut Rng, offset: u64) -> f64 {
    let target = setpoint(offset);
    let ramp = (offset as f64 / 600.0).min(1.0);
    let lagged = if (90 * 60..95 * 60).contains(&offset) {
        453.15 + (offset - 90 * 60) as f64 / 300.0 * 20.0
    } else {
        target
    };
    let base = 293.15 + (lagged - 293.15) * ramp;
    // Rounded to a centikelvin so the JSON round trip is exact.
    ((base + rng.unit() * 0.5) * 100.0).round() / 100.0
}

fn reading(rng: &mut Rng, s: Sensor, offset: u64) -> String {
    let mut m = key(s, offset);
    m.insert("temperature".into(), json!(temperature(rng, offset)));
    if s.serial == "A" {
        m.insert("setpoint".into(), json!(setpoint(offset)));
    }
    Value::Object(m).to_string()
}

fn fault(s: Sensor, offset: u64, kind: &str) -> String {
    let mut m = key(s, offset);
    m.insert("fault".into(), json!(kind));
    Value::Object(m).to_string()
}

fn lines(rows: &[String]) -> String {
    let mut out = rows.join("\n");
    out.push('\n');
    out
}

/// What the bridge posts for the minute starting at `minute_start`: the
/// readings and faults of every sensor that reported, with the outages and
/// bursts carved out.
struct Minute {
    readings: Vec<String>,
    faults: Vec<String>,
}

fn generate_minute(rng: &mut Rng, minute_start: u64) -> Minute {
    let mut readings = Vec::new();
    let mut faults = Vec::new();
    for t in minute_start..minute_start + BATCH {
        for s in REPORTING {
            let in_window = |(a, b): (u64, u64)| (a..b).contains(&t);
            if s == STOPPING && t >= STOPS_AT {
                continue;
            }
            if s == BUFFERED && in_window(BUFFERED_OUTAGE) {
                continue;
            }
            if s == OVERAGE && in_window(OVERAGE_OUTAGE) {
                continue;
            }
            let burst = BURSTS.iter().find(|(a, b, _)| (*a..*b).contains(&t));
            if let (true, Some(&(_, _, kind))) = (s == FAULTY, burst) {
                faults.push(fault(s, t, kind));
                continue;
            }
            readings.push(reading(rng, s, t));
        }
    }
    Minute { readings, faults }
}

/// The buffer a sensor holds through an outage.  Its own seed, so it does
/// not perturb the main stream.
fn buffer(s: Sensor, (a, b): (u64, u64)) -> String {
    let mut rng = Rng(a ^ 0x5eed);
    lines(&(a..b).map(|t| reading(&mut rng, s, t)).collect::<Vec<_>>())
}

// ---------------------------------------------------------------------------
// the HTTP side

fn request(method: &str, uri: &str, token: &str, body: String) -> Request<Body> {
    Request::builder()
        .method(method)
        .uri(uri)
        .header(header::AUTHORIZATION, format!("Bearer {token}"))
        .body(Body::from(body))
        .unwrap()
}

async fn call(app: &Router, req: Request<Body>) -> (StatusCode, Value) {
    let response = app.clone().oneshot(req).await.unwrap();
    let status = response.status();
    let bytes = axum::body::to_bytes(response.into_body(), usize::MAX)
        .await
        .unwrap();
    let body = if bytes.is_empty() {
        Value::Null
    } else {
        serde_json::from_slice(&bytes).unwrap()
    };
    (status, body)
}

/// One accepted write, kept so the rerun can replay exactly the log the
/// intake committed.
#[derive(Clone)]
struct Write {
    uri: String,
    token: &'static str,
    body: String,
}

/// The intake as the replay sees it: every accepted write is logged, and
/// every refusal is returned for the test to check against the status the
/// bridge would log.
struct Replay {
    app: Router,
    log: Vec<Write>,
}

impl Replay {
    async fn post(&mut self, uri: &str, token: &'static str, body: String) -> (StatusCode, Value) {
        let (status, answer) = call(&self.app, request("POST", uri, token, body.clone())).await;
        if status == StatusCode::OK {
            self.log.push(Write {
                uri: uri.to_string(),
                token,
                body,
            });
        }
        (status, answer)
    }

    async fn accept(&mut self, uri: &str, token: &'static str, body: String) -> Value {
        let (status, answer) = self.post(uri, token, body).await;
        assert_eq!(status, StatusCode::OK, "{uri}: {answer}");
        answer
    }

    /// Advance both floors to the replay's own cursor minus the bound
    /// (decision 7).  A floor taken from the host's clock would sit years
    /// ahead of this history and refuse every batch.
    async fn advance_floors(&mut self, cursor: u64) {
        let Some(point) = cursor.checked_sub(BOUND) else {
            return;
        };
        let body = json!({ "point": instant(point) }).to_string();
        for table in ["readings", "faults"] {
            self.accept(
                &format!("/_mensura/floors/{table}/taken_at"),
                FLOOR,
                body.clone(),
            )
            .await;
        }
    }
}

fn inventory() -> String {
    let rows: Vec<String> = REPORTING
        .iter()
        .chain([&NEVER])
        .map(|s| {
            json!({
                "plant": "north",
                "serial": s.serial,
                "sensor": s.sensor,
                "label": format!("press {} sensor {}", s.serial, s.sensor),
                "activated": instant(0),
            })
            .to_string()
        })
        .collect();
    lines(&rows)
}

/// Read a table or view; the HTTP projection names it in kebab case.
async fn read(app: &Router, view: &str) -> Value {
    let uri = format!("/{}", view.replace('_', "-"));
    let (status, body) = call(app, request("GET", &uri, READER, String::new())).await;
    assert_eq!(status, StatusCode::OK, "{view}: {body}");
    body
}

/// `(serial, sensor, window start)` of every row of `silent_windows`.
fn silent(rows: &Value) -> BTreeSet<(String, i64, String)> {
    rows.as_array()
        .unwrap()
        .iter()
        .map(|r| {
            (
                r["sensor.serial"].as_str().unwrap().to_string(),
                r["sensor.sensor"].as_i64().unwrap(),
                r["w"].as_str().unwrap().to_string(),
            )
        })
        .collect()
}

fn error_of(body: &Value) -> &str {
    body["error"].as_str().unwrap_or_default()
}

// ---------------------------------------------------------------------------
// the criterion

/// Criteria 1 and 2 of ADR 0049 decision 9: every defect is refused with the
/// status and message the bridge will log, accepted defects become typed
/// facts, and `silent_windows` is stable across re-reads and a rerun over
/// the same log, and grows to include a sensor that stopped reporting once
/// the floor passes its windows.
#[tokio::test]
async fn the_replay_meets_the_criterion() {
    let state = AppState::open(
        config(),
        program(PROGRAM),
        SqliteBackend::open_in_memory().unwrap(),
    )
    .expect("starts");
    let mut replay = Replay {
        app: router(state.clone()),
        log: Vec::new(),
    };

    // The population, loaded by hand before the bridge starts.
    let answer = replay.accept("/sensors", INVENTORY, inventory()).await;
    assert_eq!(answer["appended"], 6, "{answer}");

    let mut rng = Rng(49);
    let mut silent_midway = None;
    let mut minute = 0;
    while minute < DURATION {
        let batch = generate_minute(&mut rng, minute);
        let readings = lines(&batch.readings);
        replay.accept("/readings", BRIDGE, readings.clone()).await;
        if !batch.faults.is_empty() {
            let answer = replay.accept("/faults", BRIDGE, lines(&batch.faults)).await;
            assert_eq!(answer["appended"], batch.faults.len(), "{answer}");
        }

        match minute {
            // A re-sent identical batch is a no-op (ADR 0045 decision 11).
            m if m == 7 * 60 => {
                let answer = replay.accept("/readings", BRIDGE, readings).await;
                assert_eq!(answer["appended"], 0, "{answer}");
                assert_eq!(answer["skipped"], batch.readings.len(), "{answer}");
            }
            // A reading from a sensor the inventory does not list.
            m if m == 15 * 60 => {
                let row = reading(&mut Rng(1), UNLISTED, m);
                let (status, body) = replay.post("/readings", BRIDGE, lines(&[row])).await;
                assert_eq!(status, StatusCode::CONFLICT, "{body}");
                assert!(
                    error_of(&body).contains("does not exist")
                        && error_of(&body).contains("sensors"),
                    "{body}"
                );
            }
            // A string sent for a `real`: the value does not decode.  An
            // integer-spelled number would (ADR 0057 decision 8).
            m if m == 16 * 60 => {
                let mut row = key(REPORTING[2], m + 30);
                row.insert("temperature".into(), json!("453.15"));
                let (status, body) = replay
                    .post(
                        "/readings",
                        BRIDGE,
                        lines(&[Value::Object(row).to_string()]),
                    )
                    .await;
                assert_eq!(status, StatusCode::UNPROCESSABLE_ENTITY, "{body}");
                assert!(
                    error_of(&body).starts_with("record 1")
                        && error_of(&body).contains("temperature"),
                    "{body}"
                );
            }
            // The short outage's buffer arrives within the bound.
            m if m == 30 * 60 => {
                let answer = replay
                    .accept("/readings", BRIDGE, buffer(BUFFERED, BUFFERED_OUTAGE))
                    .await;
                assert_eq!(answer["appended"], 300, "{answer}");
            }
            // A re-sent reading with a different value.
            m if m == 50 * 60 => {
                let mut row = key(REPORTING[2], 5 * 60);
                row.insert("temperature".into(), json!(1.0));
                row.insert("setpoint".into(), json!(setpoint(5 * 60)));
                let (status, body) = replay
                    .post(
                        "/readings",
                        BRIDGE,
                        lines(&[Value::Object(row).to_string()]),
                    )
                    .await;
                assert_eq!(status, StatusCode::CONFLICT, "{body}");
                assert!(
                    error_of(&body).contains("already holds a different row"),
                    "{body}"
                );
            }
            // The long outage's buffer arrives past the bound: refused
            // whole, naming the sensor whose grain it broke.
            m if m == OVERAGE_FLUSH => {
                let (status, body) = replay
                    .post("/readings", BRIDGE, buffer(OVERAGE, OVERAGE_OUTAGE))
                    .await;
                assert_eq!(status, StatusCode::CONFLICT, "{body}");
                assert!(
                    error_of(&body).contains("too late")
                        && error_of(&body).contains("`sensor.serial` = A"),
                    "{body}"
                );
            }
            _ => {}
        }

        minute += BATCH;
        replay.advance_floors(minute).await;

        // Midway, before the floor passes the stopped sensor's windows.
        if minute == 2 * 3600 {
            materialize_once(&state).await.unwrap();
            silent_midway = Some(silent(&read(&replay.app, "silent_windows").await));
        }
    }

    materialize_once(&state).await.unwrap();
    let first = read(&replay.app, "silent_windows").await;
    let again = read(&replay.app, "silent_windows").await;
    assert_eq!(first, again, "a re-read changed `silent_windows`");
    let final_set = silent(&first);

    // The floor ends at 08:00.  A quarter hour closes an hour and a quarter
    // after it starts, so the closed windows run up to 06:45.
    let windows: Vec<String> = (0..4).map(|q| served(q * 15 * 60)).collect();

    // The sensor that never reported is silent in every closed window,
    // from its activation: it did not vanish.
    for w in &windows {
        assert!(
            final_set.contains(&("C".to_string(), 1, w.clone())),
            "C/1 at {w}: {final_set:?}"
        );
    }
    // The sensor that stopped at 06:40 is silent from 06:45, the first
    // window it reported nothing in, and not before.
    assert!(final_set.contains(&("B".to_string(), 2, served(45 * 60))));
    assert!(!final_set.contains(&("B".to_string(), 2, served(30 * 60))));
    // Every other sensor reported a temperature in every closed window
    // (the bursts and outages are shorter than a window).
    for s in &REPORTING[..4] {
        assert!(
            !final_set
                .iter()
                .any(|(serial, n, _)| serial == s.serial && *n == s.sensor),
            "{s:?} is not silent: {final_set:?}"
        );
    }
    assert_eq!(final_set.len(), windows.len() + 1, "{final_set:?}");

    // `silent_windows` only grows, and the stopped sensor appears once the
    // floor passes its window rather than before.
    let midway = silent_midway.expect("read midway");
    assert!(midway.is_subset(&final_set), "{midway:?} vs {final_set:?}");
    assert!(!midway.contains(&("B".to_string(), 2, served(45 * 60))));

    // The faults are typed facts beside the readings, keyed identically.
    let faults = read(&replay.app, "faults").await;
    let bursts: u64 = BURSTS.iter().map(|(a, b, _)| b - a).sum();
    assert_eq!(faults.as_array().unwrap().len() as u64, bursts);

    // The heating rate is honestly absent on each sensor's first reading.
    let rates = read(&replay.app, "heating_rate").await;
    let absent = rates
        .as_array()
        .unwrap()
        .iter()
        .filter(|r| r["rate"].is_null())
        .count();
    assert_eq!(absent, REPORTING.len(), "one absent rate per sensor");

    // A rerun over the same log, on an independent database, materializes
    // the same `silent_windows`.
    let rerun = AppState::open(
        config(),
        program(PROGRAM),
        SqliteBackend::open_in_memory().unwrap(),
    )
    .expect("starts");
    let rerun_app = router(rerun.clone());
    for w in &replay.log {
        let (status, body) =
            call(&rerun_app, request("POST", &w.uri, w.token, w.body.clone())).await;
        assert_eq!(status, StatusCode::OK, "{}: {body}", w.uri);
    }
    materialize_once(&rerun).await.unwrap();
    assert_eq!(read(&rerun_app, "silent_windows").await, first);
}

/// Criterion 3: a program differing in a view body redeploys over the same
/// database with no migration, and one differing in `readings` is refused
/// by the schema guard with a diagnostic naming the table.
#[tokio::test]
async fn a_view_change_redeploys_and_a_registry_change_is_refused() {
    let path = temp_db("redeploy");
    let open = || SqliteBackend::open(&path).unwrap();

    let first = AppState::open(config(), program(PROGRAM), open()).expect("creates");
    let app = router(first.clone());
    let (status, body) = call(&app, request("POST", "/sensors", INVENTORY, inventory())).await;
    assert_eq!(status, StatusCode::OK, "{body}");
    let mut rng = Rng(7);
    let batch = generate_minute(&mut rng, 0);
    let (status, body) = call(
        &app,
        request("POST", "/readings", BRIDGE, lines(&batch.readings)),
    )
    .await;
    assert_eq!(status, StatusCode::OK, "{body}");
    materialize_once(&first).await.unwrap();
    drop(app);
    drop(first);

    let view_edited = PROGRAM.replace(
        "(.peak = bag.max b.temperature, .n = #b)",
        "(.peak = bag.max b.temperature, .low = bag.min b.temperature, .n = #b)",
    );
    assert_ne!(view_edited, PROGRAM, "the view edit must apply");
    let second = AppState::open(config(), program(&view_edited), open())
        .expect("a view change needs no migration");
    materialize_once(&second).await.unwrap();
    let app = router(second.clone());
    // No quarter hour has closed yet, so `peaks` is empty, and served
    // under the new definition.
    assert_eq!(read(&app, "peaks").await, json!([]));
    let heating = read(&app, "heating_rate").await;
    assert_eq!(heating.as_array().unwrap().len(), batch.readings.len());
    drop(app);
    drop(second);

    let registry_edited = PROGRAM.replace(
        "lateness { taken_at: 1.0 * si.hour }\n}\n\nenum",
        "lateness { taken_at: 2.0 * si.hour }\n}\n\nenum",
    );
    assert_ne!(registry_edited, PROGRAM, "the registry edit must apply");
    let Err(err) = AppState::open(config(), program(&registry_edited), open()) else {
        panic!("a changed `readings` must be refused");
    };
    let message = err.to_string();
    let StartError::SchemaMismatch { tables, .. } = err else {
        panic!("expected a schema mismatch, got {err}");
    };
    assert_eq!(tables, vec!["readings".to_string()]);
    assert!(message.contains("readings"), "{message}");
    let _ = std::fs::remove_file(&path);
}
