//! Batch load and export: one run from files to tables (ADR 0058,
//! `docs/toolkit/08-batch-io.md`).
//!
//! [`batch`] is a function of a resolved program, its [`Bindings`], and the
//! bytes of the files they name.  It reads no filesystem, clock, or
//! environment, so a command-line run, an agent harness, and a playground
//! are shells around it.

//!
//! The bindings file is read in `file`, the stores are loaded in `load`,
//! a table is exported in `export`, and declarations for a file are
//! profiled and written in `scaffold`.

mod export;
mod file;
mod load;
mod scaffold;

use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use mensura_types::{ResolvedProgram, Schema};

pub use self::export::Export;
pub use self::scaffold::{
    ColumnProfile, Decisions, Key, Profile, Rows, Scaffold, ScaffoldFile, header_name, profile,
    scaffold,
};
use crate::backend::{Delta, StorageBackend};
use crate::eval::{DroppedOutput, materialize_views};
use crate::sqlite::SqliteBackend;

/// How one file is read (ADR 0058 decisions 2 and 3).
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// The field delimiter, one byte.
    pub delimiter: u8,
    /// The cell texts read as missing.
    pub missing: Vec<String>,
    /// Whether each cell is trimmed of `White_Space` at both ends first.
    pub trim: bool,
    /// The lines discarded, unparsed, before the table (ADR 0070).
    pub skip_lines: usize,
    /// Whether the table's first record is its header (ADR 0070).
    pub has_header: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            delimiter: b',',
            missing: vec![String::new()],
            trim: true,
            skip_lines: 0,
            has_header: true,
        }
    }
}

/// Where a field's values come from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The column under this header, which must name exactly one column.
    Header(String),
    /// The column at this 1-based position, for a header that is repeated
    /// or blank, or a file with none (ADR 0070 decision 3).  Under a
    /// header, the column must be headed by `header`, or by the field's
    /// own name when `header` is `None`.
    Position { at: usize, header: Option<String> },
    /// The record's 1-based position in the file: a row is an entity.
    Index,
}

/// The binding of one field.  A field with none binds to the header of its
/// own name.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnBinding {
    pub source: Source,
    /// A one-placeholder `parse` template.  Not supported yet: a binding
    /// that carries one is rejected.
    pub template: Option<String>,
    /// This column's missing spellings, replacing the file's.
    pub missing: Option<Vec<String>>,
    /// The unit a quantity's cells are written in: a constant expression
    /// in the program's scope, such as `si.kilometer`.  Without one, the
    /// header must state the base unit, as an export's does.
    pub unit: Option<String>,
}

/// One `load` entry: the file that feeds a store or registry.
#[derive(Clone, Debug, PartialEq)]
pub struct Load {
    pub store: String,
    pub file: String,
    pub options: Options,
    /// Whether a key repeated with identical attributes loads as one row,
    /// for a wide file that repeats a store's columns (ADR 0064).  Without
    /// it, any repeated key is an error.
    pub collapse: bool,
    /// By column name, dotted for a flattened key component (ADR 0032).
    pub columns: BTreeMap<String, ColumnBinding>,
}

/// One `floor` entry: a declared closure floor (ADR 0058 decision 5).
#[derive(Clone, Debug, PartialEq)]
pub struct FloorBinding {
    pub store: String,
    pub column: String,
    /// The point, in the scalar grammar of the column's type.
    pub point: String,
}

/// Which file feeds each store and which header feeds each field.  The
/// program declares the meaning; bindings never do.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Bindings {
    pub loads: Vec<Load>,
    pub floors: Vec<FloorBinding>,
}

impl Bindings {
    /// The default bindings: store `s` reads `s.csv`, every field from the
    /// header of its name, under the default options.
    pub fn default_for(program: &ResolvedProgram) -> Bindings {
        Bindings {
            loads: program
                .schemas
                .iter()
                .map(|s| Load {
                    store: s.store.clone(),
                    file: format!("{}.csv", s.store),
                    options: Options::default(),
                    collapse: false,
                    columns: BTreeMap::new(),
                })
                .collect(),
            floors: Vec::new(),
        }
    }

    /// The files these bindings read, each once.
    pub fn files(&self) -> BTreeSet<&str> {
        self.loads.iter().map(|l| l.file.as_str()).collect()
    }
}

/// One reason a batch run failed.  A run reports every load error it
/// finds, and evaluates nothing if there is any.
#[derive(Clone, Debug, PartialEq)]
pub struct BatchError {
    /// The store or registry the error is about, when it is about one.
    pub store: Option<String>,
    pub message: String,
}

impl fmt::Display for BatchError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.message)
    }
}

impl std::error::Error for BatchError {}

/// What a batch run produced: every store as loaded, every view, and the
/// view outputs dropped as unrepresentable (ADR 0060 decision 3), which
/// are only ever kept under [`OnDrop::KeepGoing`].
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outputs {
    pub stores: BTreeMap<String, Export>,
    pub views: BTreeMap<String, Export>,
    pub dropped: Vec<DroppedOutput>,
}

/// What a batch run does with a view output it cannot compute (ADR 0060
/// decision 3).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum OnDrop {
    /// Fail the run, naming every dropped output.  The default: the input
    /// is files the user can fix and run again.
    #[default]
    Stop,
    /// Complete the run without the dropped outputs, and report them.
    KeepGoing,
}

/// Run `program` over `files`: load every store, evaluate every view, and
/// export both.  The result depends on the arguments only.
pub fn batch(
    program: &ResolvedProgram,
    bindings: &Bindings,
    files: &BTreeMap<String, Vec<u8>>,
    on_drop: OnDrop,
) -> Result<Outputs, Vec<BatchError>> {
    let mut backend = SqliteBackend::open_in_memory().map_err(|e| vec![general(e)])?;
    batch_on(&mut backend, program, bindings, files, on_drop)
}

/// [`batch`] over a given backend, which must be empty.
pub fn batch_on<B: StorageBackend>(
    backend: &mut B,
    program: &ResolvedProgram,
    bindings: &Bindings,
    files: &BTreeMap<String, Vec<u8>>,
    on_drop: OnDrop,
) -> Result<Outputs, Vec<BatchError>> {
    // The loader, not the backend, owns every load error (decision 4).
    let loads = load::load(program, bindings, files)?;

    for schema in &program.schemas {
        backend
            .ensure_store(schema)
            .map_err(|e| vec![about(schema, e)])?;
    }
    for (schema, rows) in loads.tables {
        if !rows.is_empty() {
            backend
                .apply(&schema.shape(), &Delta::appending(rows))
                .map_err(|e| vec![about(schema, e)])?;
        }
    }
    for (store, column, point) in &loads.floors {
        backend
            .advance_floor(store, column, point)
            .map_err(|e| vec![general(e)])?;
    }
    let materialized = materialize_views(backend, program).map_err(|e| vec![general(e)])?;
    if on_drop == OnDrop::Stop && !materialized.dropped.is_empty() {
        return Err(materialized.dropped.iter().map(general).collect());
    }

    let mut outputs = Outputs {
        dropped: materialized.dropped,
        ..Outputs::default()
    };
    for schema in &program.schemas {
        let rows = backend
            .scan(&schema.shape())
            .map_err(|e| vec![about(schema, e)])?;
        let export = Export::new(&schema.columns, rows);
        outputs.stores.insert(schema.store.clone(), export);
    }
    for view in &program.views {
        let rows = backend.scan(&view.shape()).map_err(|e| vec![general(e)])?;
        let export = Export::new(&view.columns, rows);
        outputs.views.insert(view.name.clone(), export);
    }
    Ok(outputs)
}

fn general(e: impl fmt::Display) -> BatchError {
    BatchError {
        store: None,
        message: e.to_string(),
    }
}

fn about(schema: &Schema, e: impl fmt::Display) -> BatchError {
    BatchError {
        store: Some(schema.store.clone()),
        message: format!("{} {}: {e}", schema.kind.keyword(), schema.store),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::decode_jsonl;
    use crate::scalar::format_scalar;
    use crate::value::{Row, Value};

    const PROGRAM: &str = r#"
import si

let half_meter { 0.5 * meter }

unit Dept { code: text }
unit Seat { dept: Dept  row: int }
enum Level ordered { "senior" "junior" }

store depts {
  unit { Dept }
  attr { name: text  floor_area: length[real]? }
}

store seats {
  unit { Seat }
  domain { dept: depts }
  attr { level: Level  occupied: bool  since: date? }
}

registry visits {
  unit { Dept }
  attr* { minutes: int }
}

view busy {
  visits |> map_bags |k, b| (.n = #b)
}
"#;

    const DEPTS: &str =
        "code,name,floor_area [meter]\nmath,Mathematics,120.5\ncs,\"Computing, applied\",\n";
    const SEATS: &str = "dept.code,row,level,occupied,since\n\
                         math,1,senior,true,2026-01-05\ncs,2,junior,false,\n";
    const VISITS: &str = "code,minutes\nmath,30\nmath,30\ncs,5\n";

    fn resolve(src: &str) -> ResolvedProgram {
        let tokens = mensura_syntax::tokenize(src).expect("should lex");
        let program = mensura_syntax::parse(&tokens).expect("should parse");
        mensura_types::resolve(&program).expect("should resolve")
    }

    /// A registry with an intake contract, for the floor.
    const TICKS: &str = "unit Tick { n: int }\n\
        registry ticks { unit { Tick } attr { v: int } lateness { n: 0 } }\n";

    /// The base files, with `changed` replacing or adding to them.
    fn files(changed: &[(&str, &str)]) -> BTreeMap<String, Vec<u8>> {
        [
            ("depts.csv", DEPTS),
            ("seats.csv", SEATS),
            ("visits.csv", VISITS),
            ("ticks.csv", "n,v\n2,0\n1,0\n"),
        ]
        .iter()
        .chain(changed)
        .map(|(name, text)| (name.to_string(), text.as_bytes().to_vec()))
        .collect()
    }

    type Outcome = Result<Outputs, Vec<BatchError>>;

    fn run_on(src: &str, bindings: Option<&str>, changed: &[(&str, &str)]) -> Outcome {
        let program = resolve(src);
        let bindings = match bindings {
            Some(text) => Bindings::from_toml(text).expect("bindings should read"),
            None => Bindings::default_for(&program),
        };
        batch(&program, &bindings, &files(changed), OnDrop::Stop)
    }

    fn run(bindings: Option<&str>, changed: &[(&str, &str)]) -> Outcome {
        run_on(PROGRAM, bindings, changed)
    }

    /// Some error names every needle of the case.
    fn assert_rejected(case: &str, outcome: Outcome, needles: &[&str]) {
        let errors = outcome
            .err()
            .unwrap_or_else(|| panic!("{case}: should be rejected"));
        let named = |e: &BatchError| needles.iter().all(|n| e.message.contains(n));
        let all: Vec<String> = errors.iter().map(BatchError::to_string).collect();
        assert!(errors.iter().any(named), "{case}: {}", all.join("; "));
    }

    fn text(export: &Export) -> String {
        String::from_utf8(export.csv()).expect("an export is UTF-8")
    }

    /// The same bindings as the default ones, written out.
    const EXPLICIT: &str = r#"
[[load]]
store = "seats"
file = "seats.csv"
[[load]]
store = "visits"
file = "visits.csv"
[[load]]
store = "depts"
file = "depts.csv"
"#;

    #[test]
    fn rows_sort_by_value_with_missing_first() {
        let program = resolve(PROGRAM);
        let seats = program.schemas.iter().find(|s| s.store == "seats");
        let columns = &seats.expect("declared").columns;
        let row = |code: &str, n: i64, level: &str, occupied: bool, since: Option<&str>| {
            vec![
                Value::Text(code.into()),
                Value::Int(n),
                Value::Enum(level.into()),
                Value::Bool(occupied),
                since.map_or(Value::Missing, |day| Value::Date(day.into())),
            ]
        };
        let day = Some("2026-01-05");
        // In export order: an `int` by value and not by text, an ordered
        // enum by position (`senior` is declared first), `false` before
        // `true`, and missing before any value.
        let sorted = [
            row("a", 9, "senior", false, None),
            row("a", 9, "senior", false, day),
            row("a", 9, "senior", true, day),
            row("a", 9, "junior", true, day),
            row("a", 10, "senior", true, day),
            row("b", 1, "senior", true, day),
        ];
        let cells = |row: &Row| -> Vec<String> {
            let cell = |v| format_scalar(v).unwrap_or_default();
            row.iter().map(cell).collect()
        };
        let expected: Vec<Vec<String>> = sorted.iter().map(cells).collect();
        let reversed: Vec<Row> = sorted.iter().rev().cloned().collect();
        assert_eq!(Export::new(columns, reversed).rows, expected);
    }

    // Law 1: equal arguments give equal bytes.
    #[test]
    fn a_run_is_deterministic() {
        assert_eq!(run(None, &[]), run(None, &[]));
    }

    // Law 2: loading a file equals ingesting the same rows.
    #[test]
    fn a_load_agrees_with_ingestion() {
        let program = resolve(PROGRAM);
        let mut db = SqliteBackend::open_in_memory().expect("in-memory database");
        for schema in &program.schemas {
            db.ensure_store(schema).expect("create table");
        }
        let jsonl = [
            (
                "depts",
                r#"{"code":"math","name":"Mathematics","floor_area":120.5}
{"code":"cs","name":"Computing, applied","floor_area":null}"#,
            ),
            (
                "seats",
                r#"{"dept.code":"math","row":1,"level":"senior","occupied":true,"since":"2026-01-05"}
{"dept.code":"cs","row":2,"level":"junior","occupied":false,"since":null}"#,
            ),
            (
                "visits",
                r#"{"code":"math","minutes":30}
{"code":"math","minutes":30}
{"code":"cs","minutes":5}"#,
            ),
        ];
        for (store, records) in jsonl {
            let schema = program.schemas.iter().find(|s| s.store == store).unwrap();
            let rows = decode_jsonl(schema, records).expect("should decode");
            db.apply(&schema.shape(), &Delta::appending(rows))
                .expect("should apply");
        }
        materialize_views(&mut db, &program).expect("should materialize");

        let out = run(None, &[]).expect("should run");
        for schema in &program.schemas {
            let rows = db.scan(&schema.shape()).expect("should scan");
            assert_eq!(
                out.stores[&schema.store],
                Export::new(&schema.columns, rows)
            );
        }
        for view in &program.views {
            let rows = db.scan(&view.shape()).expect("should scan");
            assert_eq!(out.views[&view.name], Export::new(&view.columns, rows));
        }
    }

    // Law 3: an export loads back, under the default bindings, as itself.
    #[test]
    fn an_export_round_trips() {
        let first = run(None, &[]).expect("should run");
        let exported: Vec<(String, String)> = first
            .stores
            .iter()
            .map(|(name, export)| (format!("{name}.csv"), text(export)))
            .collect();
        let exported: Vec<(&str, &str)> = exported
            .iter()
            .map(|(name, text)| (name.as_str(), text.as_str()))
            .collect();
        assert_eq!(run(None, &exported), Ok(first));
    }

    #[test]
    fn a_single_row_store_loads_from_its_value_columns() {
        // ADR 0067 decision 8: a keyless store's file holds its value
        // columns, a second row is refused, and a keyless view is written
        // with its value columns only.
        let src = "import bag
            unit Fleet {}
            unit Slot { n: int }
            store settings { unit { Fleet } attr { cap: int } }
            store slots { unit { Slot } attr { v: int } }
            view total {
              slots |> demote n |> assume { complete } |> map_bags |_, b| (.v = bag.sum b.v)
            }
            view capped { slots |> lookup_total settings }";
        let program = resolve(src);
        let bindings = Bindings::default_for(&program);
        let files = |settings: &str| -> BTreeMap<String, Vec<u8>> {
            [("settings.csv", settings), ("slots.csv", "n,v\n1,3\n2,4\n")]
                .iter()
                .map(|(name, text)| (name.to_string(), text.as_bytes().to_vec()))
                .collect()
        };
        let out = batch(&program, &bindings, &files("cap\n5\n"), OnDrop::Stop).expect("runs");
        assert_eq!(text(&out.views["total"]), "v\n7\n");
        assert_eq!(text(&out.stores["settings"]), "cap\n5\n");
        assert_eq!(text(&out.views["capped"]), "n,cap,v\n1,5,3\n2,5,4\n");
        assert_rejected(
            "two rows",
            batch(&program, &bindings, &files("cap\n5\n6\n"), OnDrop::Stop),
            &["record 2", "`settings` has no key"],
        );
    }

    #[test]
    fn a_wall_clock_keys_a_store_in_clock_order() {
        // ADR 0073: a `datetime` cell reads with `T` or a space, is stored
        // canonical, orders by its text, and refuses an offset.
        let src = "import calendar
            unit Shift { line: text  starts: datetime }
            store shifts { unit { Shift } attr { ends: datetime } }
            view late { shifts |> flat_map |k, r| (.h = calendar.hour k.starts) }";
        let program = resolve(src);
        let bindings = Bindings::default_for(&program);
        let files = |shifts: &str| -> BTreeMap<String, Vec<u8>> {
            BTreeMap::from([("shifts.csv".to_string(), shifts.as_bytes().to_vec())])
        };
        let out = batch(
            &program,
            &bindings,
            &files(
                "line,starts,ends\n\
                 a,2026-07-31 22:00:00,2026-08-01T06:00:00\n\
                 a,2026-07-31T06:00:00.5,2026-07-31 14:00:00\n",
            ),
            OnDrop::Stop,
        )
        .expect("runs");
        assert_eq!(
            text(&out.stores["shifts"]),
            "line,starts,ends\n\
             a,2026-07-31T06:00:00.500,2026-07-31T14:00:00.000\n\
             a,2026-07-31T22:00:00.000,2026-08-01T06:00:00.000\n"
        );
        assert_eq!(
            text(&out.views["late"]),
            "line,starts,h\n\
             a,2026-07-31T06:00:00.500,6\n\
             a,2026-07-31T22:00:00.000,22\n"
        );
        assert_rejected(
            "an offset",
            batch(
                &program,
                &bindings,
                &files("line,starts,ends\na,2026-07-31T06:00:00Z,2026-07-31T14:00:00\n"),
                OnDrop::Stop,
            ),
            &["record 1", "read it as an `instant`"],
        );
    }

    #[test]
    fn a_cell_is_read_as_the_file_is_written() {
        let plain = run(None, &[]).expect("should run");
        // A byte order mark, `\r\n` records, padded cells and headers.
        let depts = "\u{feff}code , name, floor_area [meter] \r\n math\u{a0},Mathematics , 120.5\r\n\
                     cs,\"Computing, applied\",\"\"\r\n";
        assert_eq!(run(None, &[("depts.csv", depts)]), Ok(plain.clone()));
        // With `collapse`, an identical repeated row of a one-row-per-key
        // store is one row (ADR 0064).
        let depts = format!("{DEPTS}math,Mathematics,120.5\n");
        let collapsing = format!("{EXPLICIT}collapse = true\n");
        assert!(collapsing.ends_with("store = \"depts\"\nfile = \"depts.csv\"\ncollapse = true\n"));
        assert_eq!(
            run(Some(&collapsing), &[("depts.csv", &depts)]),
            Ok(plain.clone())
        );
        // The written-out default bindings are the default bindings.
        assert_eq!(run(Some(EXPLICIT), &[]), Ok(plain));
    }

    #[test]
    fn a_real_cell_may_start_or_end_with_its_dot() {
        // ADR 0068 decision 1: `.5` and `120.` are `0.5` and `120`.
        let edge = "code,name,floor_area [meter]\nmath,Mathematics,.5\ncs,Computing,120.\n";
        let plain = "code,name,floor_area [meter]\nmath,Mathematics,0.5\ncs,Computing,120\n";
        let expected = run(None, &[("depts.csv", plain)]);
        assert!(expected.is_ok());
        assert_eq!(run(None, &[("depts.csv", edge)]), expected);
        let lone = "code,name,floor_area [meter]\nmath,Mathematics,.\ncs,Computing,\n";
        assert_rejected("a lone dot", run(None, &[("depts.csv", lone)]), &["`.`"]);
    }

    #[test]
    fn a_quantity_is_read_in_its_stated_unit() {
        let plain = run(None, &[]).expect("should run");
        let bound = |unit: &str| {
            format!("{EXPLICIT}[load.columns]\nfloor_area = {{ unit = \"{unit}\" }}\n")
        };
        // A bare header under a binding's unit, here a constant of the
        // program: the cell is taken to the base unit.
        let halves = "code,name,floor_area\nmath,Mathematics,241\ncs,\"Computing, applied\",\n";
        let out = run(Some(&bound("half_meter")), &[("depts.csv", halves)]);
        assert_eq!(out, Ok(plain.clone()));
        // A header that states the base unit agrees with a binding that
        // gives the base unit.
        assert_eq!(run(Some(&bound("meter")), &[]), Ok(plain));
    }

    #[test]
    fn bindings_name_files_and_headers() {
        let plain = run(None, &[]).expect("should run");
        // One wide file feeds two stores, each projecting its columns; a
        // column keeps its own missing spellings, another delimiter, and
        // the record's position as a key.
        let bindings = r#"
[options]
delimiter = ";"

[[load]]
store = "depts"
file = "wide.csv"
[load.columns]
code = "Dept"
name = { header = "Dept name" }
floor_area = { header = "Area", missing = ["NA"], unit = "si.kilometer" }

[[load]]
store = "seats"
file = "wide.csv"
[load.columns]
"dept.code" = "Dept"
row = { index = true }

[[load]]
store = "visits"
file = "visits.csv"
[load.options]
delimiter = ","
"#;
        let wide = "Dept;Dept name;Area;level;occupied;since;ignored\n\
                    math;Mathematics;0.1205;senior;true;2026-01-05;x\n\
                    cs;Computing, applied;NA;junior;false;;y\n";
        assert_eq!(run(Some(bindings), &[("wide.csv", wide)]), Ok(plain));
    }

    #[test]
    fn a_field_reads_the_header_that_normalizes_to_its_name() {
        let plain = run(None, &[]).expect("should run");
        // `Floor Area [meter]` reads as `floor_area [meter]`, and a
        // dotted key component as its parts joined by `_`.
        let depts = "Code,NAME,Floor Area [meter]\nmath,Mathematics,120.5\n\
                     cs,\"Computing, applied\",\n";
        let seats = "Dept Code,Row,level,Occupied?,since\n\
                     math,1,senior,true,2026-01-05\ncs,2,junior,false,\n";
        assert_eq!(
            run(None, &[("depts.csv", depts), ("seats.csv", seats)]),
            Ok(plain.clone())
        );
        // A header spelled exactly so wins over one that only normalizes
        // to the name, and an explicit `header` is never normalized.
        let both = "code,Code,name,floor_area [meter]\nmath,x,Mathematics,120.5\n\
                    cs,y,\"Computing, applied\",\n";
        assert_eq!(run(None, &[("depts.csv", both)]), Ok(plain));
        let explicit = format!("{EXPLICIT}[load.columns]\nname = \"Name\"\n");
        assert_rejected(
            "an explicit header",
            run(Some(&explicit), &[("depts.csv", depts)]),
            &["no header `Name`"],
        );
    }

    /// A store for the header layout of ADR 0070.
    const MACHINES: &str = "unit Machine { id: text }\n\
        store machines { unit { Machine } attr { line: text  output: int } }\n";

    #[test]
    fn the_bindings_say_where_the_header_is() {
        let clean = "id,line,output\nM-01,A,412\nM-02,B,388\n";
        let plain = run_on(MACHINES, None, &[("machines.csv", clean)]).expect("should run");
        let entry = "[[load]]\nstore = \"machines\"\nfile = \"m.csv\"\n";
        let loads = |options: &str, columns: &str, content: &str| {
            let bindings = format!("{entry}[load.options]\n{options}\n[load.columns]\n{columns}\n");
            run_on(MACHINES, Some(&bindings), &[("m.csv", content)])
        };
        // Lines before the header, unparsed (a stray quote, a blank line);
        // a blank row-label column, a repeated `Output`, and trailing blank
        // headers, none of them bound by name.
        let export = "Line export, plant 2\n\
                      Generated 2026-03-01 \"draft\r\n\
                      \n\
                      ,Machine,Line,Output,Shift,Output,,\n\
                      1,M-01,A,412,day,0.98,,\n\
                      2,M-02,B,388,day,0.95,,\n";
        let columns = "id = \"Machine\"\nline = \"Line\"\n\
                       output = { header = \"Output\", position = 4 }\n";
        assert_eq!(loads("skip_lines = 3", columns, export), Ok(plain.clone()));
        // A blank or repeated header that no field reads is ignored.
        let unbound = "id,line,output,note,note,\nM-01,A,412,x,y,\nM-02,B,388,,,\n";
        assert_eq!(
            run_on(MACHINES, None, &[("machines.csv", unbound)]),
            Ok(plain.clone())
        );
        // A blank header that appears once is bound by name, wherever it is.
        let columns = "id = { header = \"\" }\n";
        for content in [
            ",line,output\nM-01,A,412\nM-02,B,388\n",
            "line,output,\nA,412,M-01\nB,388,M-02\n",
        ] {
            assert_eq!(loads("", columns, content), Ok(plain.clone()));
        }
        // No header: every field is bound by its position.
        let dump = "device dump\rM-01,A,412\nM-02,B,388\n";
        let columns = "id = { position = 1 }\nline = { position = 2 }\n\
                       output = { position = 3 }\n";
        assert_eq!(
            loads("skip_lines = 1\nhas_header = false", columns, dump),
            Ok(plain)
        );
    }

    #[test]
    fn a_header_layout_the_file_does_not_have_is_rejected() {
        // (case, options and columns of the one entry, file, needles)
        let table: &[(&str, &str, &str, &[&str])] = &[
            (
                "fewer lines than skipped",
                "[load.options]\nskip_lines = 5\n",
                "a\nb\n",
                &["has 2 lines", "`skip_lines` of 5"],
            ),
            (
                "nothing after the skipped lines",
                "[load.options]\nskip_lines = 2\n",
                "a\nb\n",
                &["no header after its first 2 lines"],
            ),
            (
                "a bound blank header that is not unique",
                "[load.columns]\nline = { header = \"\" }\n",
                "id,,output,\n",
                &[
                    "a blank header",
                    "columns 2, 4",
                    "not unique",
                    "`machines.line`",
                    "`position`",
                ],
            ),
            (
                "a header at a position that differs",
                "[load.columns]\noutput = { position = 2 }\n",
                "id,line,output,output\n",
                &[
                    "column 2",
                    "the header `line`",
                    "`machines.output`",
                    "the header `output`",
                    "moved",
                ],
            ),
            (
                "a position for a unique header",
                "[load.columns]\nline = { position = 2 }\n",
                "id,line,output\n",
                &["the header `line` once", "`machines.line`", "by name"],
            ),
            (
                "a position beyond the header",
                "[load.columns]\noutput = { position = 9 }\n",
                "id,line,output,output\n",
                &["`machines.output`", "column 9", "4 columns"],
            ),
            (
                "a cell in a column a repeated header heads",
                "[load.columns]\noutput = { position = 3 }\n",
                "id,line,output,output\nM-01,A,many,1\n",
                &["record 1", "column 3 (`output`)"],
            ),
            (
                "a line number counts the skipped lines",
                "[load.options]\nskip_lines = 2\n",
                "title\n\nid,line,output\nM-01,A,many\n",
                &["record 1", "line 4", "column `output`"],
            ),
            (
                "no header, a field without a position",
                "[load.options]\nhas_header = false\n\
                 [load.columns]\nid = { position = 1 }\nline = { position = 2 }\n",
                "M-01,A,412\n",
                &["no header", "`machines.output`", "`position`"],
            ),
            (
                "no header, a column with a header",
                "[load.options]\nhas_header = false\n[load.columns]\n\
                 id = { position = 1 }\nline = { position = 2 }\n\
                 output = { header = \"output\", position = 3 }\n",
                "M-01,A,412\n",
                &["no header to match", "the header `output`"],
            ),
            (
                "no header, a position beyond the first record",
                "[load.options]\nhas_header = false\n[load.columns]\n\
                 id = { position = 7 }\nline = { position = 2 }\n\
                 output = { position = 3 }\n",
                "M-01,A,412\n",
                &["`machines.id`", "column 7", "3 columns"],
            ),
            (
                "no header, a record of another width",
                "[load.options]\nhas_header = false\n[load.columns]\n\
                 id = { position = 1 }\nline = { position = 2 }\n\
                 output = { position = 3 }\n",
                "M-01,A,412\nM-02,B\n",
                &["record 2", "2 fields", "the first record has 3"],
            ),
        ];
        for (case, entry, content, needles) in table {
            let bindings = format!("[[load]]\nstore = \"machines\"\nfile = \"m.csv\"\n{entry}");
            let outcome = run_on(MACHINES, Some(&bindings), &[("m.csv", content)]);
            assert_rejected(case, outcome, needles);
        }
    }

    #[test]
    fn a_floor_is_declared_in_the_bindings() {
        let floored = |point: &str| {
            let bindings = format!(
                "[[load]]\nstore = \"ticks\"\nfile = \"ticks.csv\"\n\
                 [[floor]]\nstore = \"ticks\"\ncolumn = \"n\"\npoint = {point}\n"
            );
            run_on(TICKS, Some(&bindings), &[]).expect("should run")
        };
        // Rows arrive in any order: the load is one append.
        let out = floored("5");
        assert_eq!(out.stores["ticks"].rows, [["1", "0"], ["2", "0"]]);
        // A point is written as an integer or as its text.
        assert_eq!(floored("\"5\""), out);
    }

    /// One rejection: the case, the file or program, its text, and what
    /// one error names.
    type Case<'a> = (&'a str, &'a str, &'a str, &'a [&'a str]);

    // The cell grammar is tested in `scalar.rs`: one row here shows that a
    // cell outside it is a load error, and where it says the cell is.
    #[test]
    fn a_file_that_contradicts_the_declarations_is_rejected() {
        // (case, file, content, needles), under the default bindings.
        let table: &[Case] = &[
            (
                "no header",
                "depts.csv",
                "\u{feff}",
                &["depts.csv", "header"],
            ),
            (
                "a field without a header",
                "depts.csv",
                "code,name\nmath,M\n",
                &["depts.csv", "`floor_area [meter]`"],
            ),
            (
                "a quantity whose unit is not stated",
                "depts.csv",
                "code,name,floor_area\nmath,M,\n",
                &["`floor_area`", "unit", "`depts.floor_area`"],
            ),
            (
                "a quantity header in another unit",
                "depts.csv",
                "code,name,floor_area [kilometer]\nmath,M,\n",
                &["no header", "`floor_area [meter]`"],
            ),
            (
                "two headers that both read as a field",
                "depts.csv",
                "code,Name,NAME,floor_area [meter]\nmath,M,M,\n",
                &["`depts.name`", "`Name`, `NAME`", "bind"],
            ),
            (
                "a quantity whose normalized header states no unit",
                "depts.csv",
                "code,name,Floor Area\nmath,M,\n",
                &["`Floor Area`", "unit", "`depts.floor_area`"],
            ),
            (
                "a repeated header",
                "depts.csv",
                "code,name,name,floor_area [meter]\n",
                &["the header `name`", "columns 2, 3", "`position`"],
            ),
            (
                "a short record",
                "depts.csv",
                "code,name,floor_area [meter]\nmath,M\ncs,C,\n",
                &["record 1", "2 fields"],
            ),
            (
                "a missing key field",
                "depts.csv",
                "code,name,floor_area [meter]\n,M,\n",
                &["record 1", "column `code`", "key field"],
            ),
            (
                "a missing total attribute",
                "depts.csv",
                "code,name,floor_area [meter]\nmath,,\ncs,C,\n",
                &["record 1", "column `name`", "not optional"],
            ),
            (
                "a cell outside its type",
                "seats.csv",
                "dept.code,row,level,occupied,since\nmath,one,senior,true,\n",
                &["seats.csv", "record 1", "line 2", "column `row`"],
            ),
            (
                "one key, two rows",
                "depts.csv",
                "code,name,floor_area [meter]\nmath,M,\ncs,C,\nmath,N,\n",
                &["record 3", "`code` = math", "different row"],
            ),
            (
                "one key, the same row twice",
                "depts.csv",
                "code,name,floor_area [meter]\nmath,M,\ncs,C,\nmath,M,\n",
                &[
                    "record 3",
                    "`code` = math",
                    "repeats record 1",
                    "`collapse = true`",
                ],
            ),
            (
                "a dangling reference",
                "seats.csv",
                "dept.code,row,level,occupied,since\nphys,1,senior,true,\n",
                &["record 1", "`dept`", "`depts`", "`dept.code` = phys"],
            ),
        ];
        for (case, file, content, needles) in table {
            assert_rejected(case, run(None, &[(file, content)]), needles);
        }
    }

    #[test]
    fn bindings_that_do_not_fit_the_program_are_rejected() {
        // (case, program, bindings, needles)
        let table: &[Case] = &[
            (
                "collapse on a store that keeps every row",
                PROGRAM,
                "[[load]]\nstore = \"visits\"\nfile = \"visits.csv\"\ncollapse = true\n",
                &["`visits`", "`collapse`"],
            ),
            (
                "a store without an entry",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n",
                &["`seats`", "no `load` entry"],
            ),
            (
                "an undeclared store",
                PROGRAM,
                "[[load]]\nstore = \"rooms\"\nfile = \"depts.csv\"\n",
                &["`rooms`", "does not declare"],
            ),
            (
                "two entries for a store",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [[load]]\nstore = \"depts\"\nfile = \"d.csv\"\n",
                &["`depts`", "more than one"],
            ),
            (
                "a file that was not given",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"absent.csv\"\n",
                &["`depts`", "`absent.csv`"],
            ),
            (
                "an unknown column",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [load.columns]\nnome = \"name\"\n",
                &["`depts`", "no column `nome`"],
            ),
            (
                "an index on a text key",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [load.columns]\ncode = { index = true }\n",
                &["`depts.code`", "`index`", "`int` key"],
            ),
            (
                "a template",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [load.columns]\nname = { template = \"{}\" }\n",
                &["`depts.name`", "`template`", "not supported"],
            ),
            (
                "a floor without a contract",
                PROGRAM,
                "[[floor]]\nstore = \"depts\"\ncolumn = \"code\"\npoint = \"a\"\n",
                &["`depts`", "`lateness`", "`code`"],
            ),
            (
                "a unit on a column that is no quantity",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [load.columns]\nname = { unit = \"meter\" }\n",
                &["`depts.name`", "`unit`", "quantity"],
            ),
            (
                "a unit of another dimension",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [load.columns]\nfloor_area = { unit = \"si.minute\" }\n",
                &["`depts.floor_area`", "`si.minute`", "time", "length"],
            ),
            (
                "a unit the program does not know",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [load.columns]\nfloor_area = { unit = \"furlong\" }\n",
                &["`depts.floor_area`", "`furlong`"],
            ),
            (
                "a unit that is no quantity",
                PROGRAM,
                "[[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [load.columns]\nfloor_area = { unit = \"true\" }\n",
                &["`depts.floor_area`", "`true`", "not a quantity"],
            ),
            (
                "a unit against the header's",
                PROGRAM,
                "[[load]]\nstore = \"seats\"\nfile = \"seats.csv\"\n\
                 [[load]]\nstore = \"visits\"\nfile = \"visits.csv\"\n\
                 [[load]]\nstore = \"depts\"\nfile = \"depts.csv\"\n\
                 [load.columns]\nfloor_area = { unit = \"half_meter\" }\n",
                &["`floor_area [meter]`", "`depts.floor_area`", "disagree"],
            ),
            (
                "a floor outside its column's type",
                TICKS,
                "[[load]]\nstore = \"ticks\"\nfile = \"ticks.csv\"\n\
                 [[floor]]\nstore = \"ticks\"\ncolumn = \"n\"\npoint = \"soon\"\n",
                &["floor", "`ticks.n`"],
            ),
        ];
        for (case, program, bindings, needles) in table {
            assert_rejected(case, run_on(program, Some(bindings), &[]), needles);
        }
    }

    #[test]
    fn every_load_error_is_reported() {
        let depts = "code,name,floor_area [meter]\n,M,\nmath,,x\n";
        let errors = run(None, &[("depts.csv", depts)]).expect_err("three bad cells");
        let of_depts = errors
            .iter()
            .filter(|e| e.store.as_deref() == Some("depts"));
        assert_eq!(of_depts.count(), 3);
        // A reference into a table that did not load is not reported again.
        assert!(errors.iter().all(|e| e.store.as_deref() != Some("seats")));
    }

    #[test]
    fn a_dropped_output_stops_the_run_unless_it_keeps_going() {
        // ADR 0060 decision 3.
        let src = r#"
            unit Item { id: int }
            store items { unit { Item } attr { n: int } }
            view squared { items |> flat_map |_, r| (.sq = r.n * r.n) }
        "#;
        let program = resolve(src);
        let bindings = Bindings::default_for(&program);
        let csv = format!("id,n\n1,3\n2,{}\n", i64::MAX);
        let files = BTreeMap::from([("items.csv".to_string(), csv.into_bytes())]);
        let errors = batch(&program, &bindings, &files, OnDrop::Stop).expect_err("stops");
        assert!(errors[0].message.contains("dropped (id = 2)"), "{errors:?}");
        let outputs = batch(&program, &bindings, &files, OnDrop::KeepGoing).expect("completes");
        assert_eq!(outputs.views["squared"].rows.len(), 1);
        assert_eq!(outputs.dropped.len(), 1);
    }
}
