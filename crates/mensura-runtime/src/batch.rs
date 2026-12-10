//! Batch load and export: one run from files to tables (ADR 0058,
//! `docs/toolkit/08-batch-io.md`).
//!
//! [`batch`] is a function of a resolved program, its [`Bindings`], and the
//! bytes of the files they name.  It reads no filesystem, clock, or
//! environment, so a command-line run, an agent harness, and a playground
//! are shells around it.

mod file;

use std::cmp::Ordering;
use std::collections::{BTreeMap, BTreeSet};
use std::fmt;

use mensura_types::{Column, ColumnRole, ColumnType, ResolvedProgram, Schema};

use crate::backend::{Delta, StorageBackend};
use crate::eval::materialize_views;
use crate::scalar::{format_scalar, parse_scalar};
use crate::sqlite::SqliteBackend;
use crate::value::{Row, Value};

/// How one file is read (ADR 0058 decisions 2 and 3).
#[derive(Clone, Debug, PartialEq)]
pub struct Options {
    /// The field delimiter, one byte.
    pub delimiter: u8,
    /// The cell texts read as missing.
    pub missing: Vec<String>,
    /// Whether each cell is trimmed of `White_Space` at both ends first.
    pub trim: bool,
}

impl Default for Options {
    fn default() -> Options {
        Options {
            delimiter: b',',
            missing: vec![String::new()],
            trim: true,
        }
    }
}

/// Where a field's values come from.
#[derive(Clone, Debug, PartialEq)]
pub enum Source {
    /// The column under this header.
    Header(String),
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
}

/// One `load` entry: the file that feeds a store or registry.
#[derive(Clone, Debug, PartialEq)]
pub struct Load {
    pub store: String,
    pub file: String,
    pub options: Options,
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

/// One exported table (ADR 0058 decision 6): its headers and its rows in
/// export order, each cell the canonical text of its value and a missing
/// value the empty text.
#[derive(Clone, Debug, PartialEq)]
pub struct Export {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Export {
    /// Key columns first, rows sorted by every column in order, so equal
    /// tables export to equal bytes.
    fn new(columns: &[Column], mut rows: Vec<Row>) -> Export {
        rows.sort_by(|a, b| {
            columns
                .iter()
                .zip(a.iter().zip(b))
                .map(|(col, (x, y))| compare(&col.ty, x, y))
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        });
        Export {
            headers: columns.iter().map(header).collect(),
            rows: rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|v| format_scalar(v).unwrap_or_default())
                        .collect()
                })
                .collect(),
        }
    }

    /// The table as CSV: UTF-8, `\n` after every record, quotes only where
    /// RFC 4180 requires them.
    pub fn csv(&self) -> Vec<u8> {
        let mut writer = csv::Writer::from_writer(Vec::new());
        let written = std::iter::once(&self.headers)
            .chain(&self.rows)
            .try_for_each(|record| writer.write_record(record));
        written
            .ok()
            .and_then(|()| writer.into_inner().ok())
            .expect("writing to memory does not fail")
    }
}

/// What a batch run produced: every store as loaded and every view.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Outputs {
    pub stores: BTreeMap<String, Export>,
    pub views: BTreeMap<String, Export>,
}

/// A column's header: its name, and for a quantity its base unit in
/// brackets, since the cell holds the base-unit magnitude.
fn header(column: &Column) -> String {
    match &column.ty {
        ColumnType::Quantity(dimension) => {
            format!("{} [{}]", column.name, dimension.base_unit())
        }
        _ => column.name.clone(),
    }
}

/// The export order of two values of one column: by value, an ordered
/// enum by position, text by code point, and missing first.
fn compare(ty: &ColumnType, a: &Value, b: &Value) -> Ordering {
    let rank = |v: &Value| match (ty, v) {
        (
            ColumnType::Enum {
                variants,
                ordered: true,
                ..
            },
            Value::Enum(s),
        ) => variants.iter().position(|x| x == s),
        (_, Value::OrderedEnum(e)) => Some(e.rank()),
        _ => None,
    };
    match (a, b) {
        (Value::Missing, Value::Missing) => Ordering::Equal,
        (Value::Missing, _) => Ordering::Less,
        (_, Value::Missing) => Ordering::Greater,
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Real(x), Value::Real(y)) => x.total_cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => match (rank(a), rank(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            // `str` order is code point order.
            _ => format_scalar(a).cmp(&format_scalar(b)),
        },
    }
}

/// Run `program` over `files`: load every store, evaluate every view, and
/// export both.  The result depends on the three arguments only.
pub fn batch(
    program: &ResolvedProgram,
    bindings: &Bindings,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<Outputs, Vec<BatchError>> {
    let mut backend = SqliteBackend::open_in_memory().map_err(|e| vec![general(e)])?;
    batch_on(&mut backend, program, bindings, files)
}

/// [`batch`] over a given backend, which must be empty.
pub fn batch_on<B: StorageBackend>(
    backend: &mut B,
    program: &ResolvedProgram,
    bindings: &Bindings,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<Outputs, Vec<BatchError>> {
    let mut errors = Vec::new();
    let plan = plan(program, bindings, files, &mut errors);
    let floors = floors(program, bindings, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }

    // The loader, not the backend, owns every load error (decision 4).
    let mut tables: BTreeMap<&str, Loaded> = BTreeMap::new();
    for (schema, load) in &plan {
        let mut loaded = read_table(schema, load, files, &mut errors);
        let before = errors.len();
        collapse(schema, load, &mut loaded, &mut errors);
        check_references(program, schema, load, &loaded, &tables, &mut errors);
        loaded.clean &= errors.len() == before;
        tables.insert(&schema.store, loaded);
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    for schema in &program.schemas {
        backend
            .ensure_store(schema)
            .map_err(|e| vec![about(schema, e)])?;
    }
    for (schema, _) in &plan {
        let rows = tables.remove(schema.store.as_str()).map(|t| t.rows);
        let rows = rows.unwrap_or_default();
        if !rows.is_empty() {
            backend
                .apply(&schema.shape(), &Delta::appending(rows))
                .map_err(|e| vec![about(schema, e)])?;
        }
    }
    for (store, column, point) in &floors {
        backend
            .advance_floor(store, column, point)
            .map_err(|e| vec![general(e)])?;
    }
    materialize_views(backend, program).map_err(|e| vec![general(e)])?;

    let mut outputs = Outputs::default();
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

/// Pair every store with its `load` entry, in `domain` order: a referenced
/// store before the one that refers to it.  Everything a binding can get
/// wrong without reading a cell is reported here.
fn plan<'a>(
    program: &'a ResolvedProgram,
    bindings: &'a Bindings,
    files: &BTreeMap<String, Vec<u8>>,
    errors: &mut Vec<BatchError>,
) -> Vec<(&'a Schema, &'a Load)> {
    let declared = || {
        let names: Vec<&str> = program.schemas.iter().map(|s| s.store.as_str()).collect();
        names.join(", ")
    };
    for load in &bindings.loads {
        if !program.schemas.iter().any(|s| s.store == load.store) {
            errors.push(BatchError {
                store: None,
                message: format!(
                    "the bindings load `{}`, which the program does not declare; \
                     it declares {}",
                    load.store,
                    declared()
                ),
            });
        }
    }

    let mut pairs = Vec::new();
    for schema in &program.schemas {
        let fail = |message: String| BatchError {
            store: Some(schema.store.clone()),
            message,
        };
        let mut entries = bindings.loads.iter().filter(|l| l.store == schema.store);
        let Some(load) = entries.next() else {
            errors.push(fail(format!(
                "`{}` has no `load` entry: every store and registry is loaded \
                 from a file",
                schema.store
            )));
            continue;
        };
        if entries.next().is_some() {
            errors.push(fail(format!(
                "`{}` has more than one `load` entry",
                schema.store
            )));
        }
        if !files.contains_key(&load.file) {
            errors.push(fail(format!(
                "`{}` reads `{}`, which was not given",
                schema.store, load.file
            )));
        }
        for (name, binding) in &load.columns {
            let Some(column) = schema.columns.iter().find(|c| &c.name == name) else {
                let known: Vec<&str> = schema.columns.iter().map(|c| c.name.as_str()).collect();
                errors.push(fail(format!(
                    "`{}` has no column `{name}`; its columns are {}",
                    schema.store,
                    known.join(", ")
                )));
                continue;
            };
            if binding.template.is_some() {
                errors.push(fail(format!(
                    "`{}.{name}`: a column `template` is not supported yet",
                    schema.store
                )));
            }
            let indexable = column.role == ColumnRole::Key && column.ty == ColumnType::Int;
            if binding.source == Source::Index && !indexable {
                errors.push(fail(format!(
                    "`{}.{name}`: `index` binds an `int` key field",
                    schema.store
                )));
            }
        }
        pairs.push((schema, load));
    }

    // `domain` order.  The resolver rejects reference cycles between
    // units, and a store that refers to itself needs no ordering.
    let mut ordered: Vec<(&Schema, &Load)> = Vec::new();
    while ordered.len() < pairs.len() {
        let placed = |name: &str| ordered.iter().any(|(s, _)| s.store == name);
        let next = pairs.iter().find(|(schema, _)| {
            !placed(&schema.store)
                && schema.foreign_keys.iter().all(|fk| {
                    fk.store == schema.store
                        || placed(&fk.store)
                        || !pairs.iter().any(|(s, _)| s.store == fk.store)
                })
        });
        match next {
            Some(pair) => ordered.push(*pair),
            None => break,
        }
    }
    for pair in &pairs {
        if !ordered.iter().any(|(s, _)| s.store == pair.0.store) {
            ordered.push(*pair);
        }
    }
    ordered
}

/// Resolve each `floor` entry to the text the backend stores.
fn floors(
    program: &ResolvedProgram,
    bindings: &Bindings,
    errors: &mut Vec<BatchError>,
) -> Vec<(String, String, String)> {
    let mut out = Vec::new();
    for floor in &bindings.floors {
        let mut fail = |message: String| {
            errors.push(BatchError {
                store: Some(floor.store.clone()),
                message,
            })
        };
        let Some(schema) = program.schemas.iter().find(|s| s.store == floor.store) else {
            fail(format!(
                "a floor names `{}`, which the program does not declare",
                floor.store
            ));
            continue;
        };
        let contracted = schema.lateness.iter().any(|l| l.column == floor.column);
        let column = schema.columns.iter().find(|c| c.name == floor.column);
        let Some(column) = column.filter(|_| contracted) else {
            fail(format!(
                "`{}` declares no `lateness` on `{}`, so it has no floor to \
                 declare",
                floor.store, floor.column
            ));
            continue;
        };
        match parse_scalar(&column.ty, &floor.point)
            .as_ref()
            .map(format_scalar)
        {
            Ok(Some(point)) => out.push((floor.store.clone(), floor.column.clone(), point)),
            Ok(None) => {}
            Err(why) => fail(format!(
                "the floor of `{}.{}`: {why}",
                floor.store, floor.column
            )),
        }
    }
    out
}

/// The rows of one store as read, each with where it came from.
#[derive(Default)]
struct Loaded {
    rows: Vec<Row>,
    /// The record number (1-based, the header excluded) and the line of
    /// each row, for diagnostics.
    origin: Vec<(usize, u64)>,
    /// Whether the table loaded without an error.  A reference into a
    /// table that did not is not checked: its errors would only repeat.
    clean: bool,
}

/// Where one cell comes from.
enum From {
    Index,
    Cell(usize),
}

/// Read one store's rows from its file, cell by cell (decision 3).
fn read_table(
    schema: &Schema,
    load: &Load,
    files: &BTreeMap<String, Vec<u8>>,
    errors: &mut Vec<BatchError>,
) -> Loaded {
    let before = errors.len();
    let mut loaded = Loaded::default();
    let mut fail = |message: String| {
        errors.push(BatchError {
            store: Some(schema.store.clone()),
            message,
        })
    };
    let file = &load.file;
    let trim = |s: &str| if load.options.trim { s.trim() } else { s }.to_string();

    // `plan` has already required the file.
    let Some(bytes) = files.get(file) else {
        return loaded;
    };
    let bytes = bytes.strip_prefix(b"\xEF\xBB\xBF").unwrap_or(bytes);
    let Ok(text) = std::str::from_utf8(bytes) else {
        fail(format!("`{file}` is not UTF-8"));
        return loaded;
    };
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(load.options.delimiter)
        .from_reader(text.as_bytes());
    let mut records = reader.records();

    let headers: Vec<String> = match records.next() {
        Some(Ok(record)) => record.iter().map(trim).collect(),
        Some(Err(e)) => {
            fail(format!("`{file}`: {e}"));
            return loaded;
        }
        None => {
            fail(format!("`{file}` is empty: it has no header"));
            return loaded;
        }
    };
    if let Some(repeated) = headers
        .iter()
        .enumerate()
        .find_map(|(i, h)| headers[..i].contains(h).then_some(h))
    {
        fail(format!("`{file}` has the header `{repeated}` twice"));
    }

    // Every field binds to a header that exists, optional attributes
    // included: a misspelled header must not load as a missing column.
    let mut sources = Vec::with_capacity(schema.columns.len());
    for column in &schema.columns {
        let bound = load.columns.get(&column.name).map(|b| &b.source);
        let name = match bound {
            Some(Source::Index) => {
                sources.push(From::Index);
                continue;
            }
            Some(Source::Header(h)) => h.as_str(),
            None => column.name.as_str(),
        };
        let position = headers.iter().position(|h| h == name).or_else(|| {
            // What an export writes for a quantity (decision 6).
            let exported = match &column.ty {
                ColumnType::Quantity(dimension) => {
                    format!("{name} [{}]", dimension.base_unit())
                }
                _ => return None,
            };
            headers.iter().position(|h| *h == exported)
        });
        match position {
            Some(at) => sources.push(From::Cell(at)),
            None => fail(format!(
                "`{file}` has no header `{name}` for `{}.{}`; its headers are {}",
                schema.store,
                column.name,
                headers.join(", ")
            )),
        }
    }
    if sources.len() != schema.columns.len() {
        return loaded;
    }

    for (i, record) in records.enumerate() {
        let n = i + 1;
        let record = match record {
            Ok(record) => record,
            Err(e) => {
                fail(format!("{file}, record {n}: {e}"));
                continue;
            }
        };
        let line = record.position().map_or(0, csv::Position::line);
        let at = format!("{file}, record {n} (line {line})");
        if record.len() != headers.len() {
            fail(format!(
                "{at}: {} fields, but the header has {}",
                record.len(),
                headers.len()
            ));
            continue;
        }
        let mut row = Vec::with_capacity(schema.columns.len());
        for (column, from) in schema.columns.iter().zip(&sources) {
            let at_cell = match from {
                From::Index => {
                    row.push(Value::Int(n as i64));
                    continue;
                }
                From::Cell(at_cell) => *at_cell,
            };
            let cell = trim(&record[at_cell]);
            let header = &headers[at_cell];
            let binding = load.columns.get(&column.name);
            let missing = binding
                .and_then(|b| b.missing.as_ref())
                .unwrap_or(&load.options.missing);
            if missing.contains(&cell) {
                if column.optional {
                    row.push(Value::Missing);
                } else {
                    let why = match column.role {
                        ColumnRole::Key => "is a key field",
                        ColumnRole::Attr => "is not optional",
                    };
                    fail(format!(
                        "{at}, column `{header}`: the cell is missing, but `{}` {why}",
                        column.name
                    ));
                }
                continue;
            }
            match parse_scalar(&column.ty, &cell) {
                Ok(value) => row.push(value),
                Err(why) => fail(format!("{at}, column `{header}`: {why}")),
            }
        }
        if row.len() == schema.columns.len() {
            loaded.rows.push(row);
            loaded.origin.push((n, line));
        }
    }
    loaded.clean = errors.len() == before;
    loaded
}

/// The canonical texts of `row` at `indexes`: a key, as a set member.
fn texts(row: &Row, indexes: &[usize]) -> Vec<String> {
    indexes
        .iter()
        .map(|&i| format_scalar(&row[i]).unwrap_or_default())
        .collect()
}

/// A key as a diagnostic names it: `` `id` = 7, `at` = 2026-01-02 ``.
fn describe<'a>(names: impl Iterator<Item = &'a str>, values: &[String]) -> String {
    let parts: Vec<String> = names
        .zip(values)
        .map(|(name, value)| format!("`{name}` = {value}"))
        .collect();
    parts.join(", ")
}

/// A store with one row per key keeps one of several identical rows, and
/// rejects two rows that differ at one key (decision 4).  This is what
/// lets one wide file feed several stores by projection.
fn collapse(schema: &Schema, load: &Load, loaded: &mut Loaded, errors: &mut Vec<BatchError>) {
    if !schema.shape().keyed {
        return;
    }
    let key: Vec<usize> = (0..schema.columns.len())
        .filter(|&i| schema.columns[i].role == ColumnRole::Key)
        .collect();
    let mut seen: BTreeMap<Vec<String>, usize> = BTreeMap::new();
    let mut rows: Vec<Row> = Vec::new();
    let mut origin = Vec::new();
    for (row, at) in std::mem::take(&mut loaded.rows)
        .into_iter()
        .zip(&loaded.origin)
    {
        let values = texts(&row, &key);
        match seen.get(&values) {
            None => {
                seen.insert(values, rows.len());
                rows.push(row);
                origin.push(*at);
            }
            Some(&first) if rows[first] == row => {}
            Some(&first) => errors.push(BatchError {
                store: Some(schema.store.clone()),
                message: format!(
                    "{}, record {} (line {}): {} already holds a different row \
                     (record {}); `{}` holds one row per key",
                    load.file,
                    at.0,
                    at.1,
                    describe(
                        key.iter().map(|&i| schema.columns[i].name.as_str()),
                        &values
                    ),
                    origin[first].0,
                    schema.store
                ),
            }),
        }
    }
    loaded.rows = rows;
    loaded.origin = origin;
}

/// Every unit reference has a row in its `domain` target (decision 4).
fn check_references(
    program: &ResolvedProgram,
    schema: &Schema,
    load: &Load,
    loaded: &Loaded,
    tables: &BTreeMap<&str, Loaded>,
    errors: &mut Vec<BatchError>,
) {
    for fk in &schema.foreign_keys {
        let (target, parent) = if fk.store == schema.store {
            (schema, loaded)
        } else {
            let target = program.schemas.iter().find(|s| s.store == fk.store);
            match (target, tables.get(fk.store.as_str())) {
                (Some(target), Some(parent)) if parent.clean => (target, parent),
                _ => continue,
            }
        };
        let index = |schema: &Schema, name: &str| {
            schema
                .columns
                .iter()
                .position(|c| c.name == name)
                .expect("a resolved `domain` entry names declared columns")
        };
        let here: Vec<usize> = fk.columns.iter().map(|(c, _)| index(schema, c)).collect();
        let there: Vec<usize> = fk.columns.iter().map(|(_, p)| index(target, p)).collect();
        let held: BTreeSet<Vec<String>> = parent.rows.iter().map(|r| texts(r, &there)).collect();
        for (row, at) in loaded.rows.iter().zip(&loaded.origin) {
            // A missing reference refers to nothing.
            if here.iter().any(|&i| row[i] == Value::Missing) {
                continue;
            }
            let values = texts(row, &here);
            if !held.contains(&values) {
                errors.push(BatchError {
                    store: Some(schema.store.clone()),
                    message: format!(
                        "{}, record {} (line {}): `{}` refers to a {} that `{}` \
                         does not hold ({})",
                        load.file,
                        at.0,
                        at.1,
                        fk.field,
                        fk.unit,
                        fk.store,
                        describe(fk.columns.iter().map(|(c, _)| c.as_str()), &values)
                    ),
                });
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::ingest::decode_jsonl;

    const PROGRAM: &str = r#"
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
        "code,name,floor_area\nmath,Mathematics,120.5\ncs,\"Computing, applied\",\n";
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
        batch(&program, &bindings, &files(changed))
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
store = "depts"
file = "depts.csv"
[[load]]
store = "seats"
file = "seats.csv"
[[load]]
store = "visits"
file = "visits.csv"
"#;

    // The bytes are the format (ADR 0058 decision 6), so this one test
    // reads them; every other test compares tables.
    #[test]
    fn an_export_is_written_as_csv() {
        let out = run(None, &[]).expect("should run");
        // A quantity's header names its base unit, a cell holding the
        // delimiter is quoted, and a missing value is an empty cell.
        assert_eq!(
            text(&out.stores["depts"]),
            "code,name,floor_area [meter]\ncs,\"Computing, applied\",\nmath,Mathematics,120.5\n"
        );
        // A bag keeps a repeated row.
        assert_eq!(out.views["busy"].rows, [["cs", "1"], ["math", "2"]]);
    }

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
    fn a_cell_is_read_as_the_file_is_written() {
        let plain = run(None, &[]).expect("should run");
        // A byte order mark, `\r\n` records, padded cells and headers.
        let depts = "\u{feff}code , name,floor_area\r\n math\u{a0},Mathematics , 120.5\r\n\
                     cs,\"Computing, applied\",\"\"\r\n";
        assert_eq!(run(None, &[("depts.csv", depts)]), Ok(plain.clone()));
        // An identical repeated row of a one-row-per-key store is one row.
        let depts = format!("{DEPTS}math,Mathematics,120.5\n");
        assert_eq!(run(None, &[("depts.csv", &depts)]), Ok(plain.clone()));
        // The written-out default bindings are the default bindings.
        assert_eq!(run(Some(EXPLICIT), &[]), Ok(plain));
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
floor_area = { header = "Area", missing = ["NA"] }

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
                    math;Mathematics;120.5;senior;true;2026-01-05;x\n\
                    cs;Computing, applied;NA;junior;false;;y\n";
        assert_eq!(run(Some(bindings), &[("wide.csv", wide)]), Ok(plain));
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
                &["depts.csv", "`floor_area`"],
            ),
            (
                "a repeated header",
                "depts.csv",
                "code,name,name,floor_area\n",
                &["`name`", "twice"],
            ),
            (
                "a short record",
                "depts.csv",
                "code,name,floor_area\nmath,M\ncs,C,\n",
                &["record 1", "2 fields"],
            ),
            (
                "a missing key field",
                "depts.csv",
                "code,name,floor_area\n,M,\n",
                &["record 1", "column `code`", "key field"],
            ),
            (
                "a missing total attribute",
                "depts.csv",
                "code,name,floor_area\nmath,,\ncs,C,\n",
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
                "code,name,floor_area\nmath,M,\ncs,C,\nmath,N,\n",
                &["record 3", "`code` = math", "different row"],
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
        let depts = "code,name,floor_area\n,M,\nmath,,x\n";
        let errors = run(None, &[("depts.csv", depts)]).expect_err("three bad cells");
        let of_depts = errors
            .iter()
            .filter(|e| e.store.as_deref() == Some("depts"));
        assert_eq!(of_depts.count(), 3);
        // A reference into a table that did not load is not reported again.
        assert!(errors.iter().all(|e| e.store.as_deref() != Some("seats")));
    }
}
