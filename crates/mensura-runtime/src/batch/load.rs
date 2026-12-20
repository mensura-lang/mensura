//! The loader (ADR 0058 decisions 2 to 5): bindings checked against the
//! program, files read cell by cell, and rows checked against the
//! declarations.  It, not the backend, owns every load error.

use std::collections::{BTreeMap, BTreeSet};

use mensura_types::{ColumnRole, ColumnType, ResolvedProgram, Schema};

use super::export::quantity_header;
use super::{BatchError, Bindings, Load, Source};
use crate::scalar::{format_scalar, parse_scalar};
use crate::value::{Row, Value};

/// What a load produced, ready for a backend.
pub(super) struct Loads<'a> {
    /// Every store's rows, in `domain` order.
    pub(super) tables: Vec<(&'a Schema, Vec<Row>)>,
    /// Each declared floor, as store, column, and stored point.
    pub(super) floors: Vec<(String, String, String)>,
}

/// Load every store of `program` from `files`, or report every error.
pub(super) fn load<'a>(
    program: &'a ResolvedProgram,
    bindings: &Bindings,
    files: &BTreeMap<String, Vec<u8>>,
) -> Result<Loads<'a>, Vec<BatchError>> {
    let mut errors = Vec::new();
    let plan = plan(program, bindings, files, &mut errors);
    let units: BTreeMap<&str, Units> = plan
        .iter()
        .map(|(schema, load)| {
            let units = units(program, schema, load, &mut errors);
            (schema.store.as_str(), units)
        })
        .collect();
    let floors = floors(program, bindings, &mut errors);
    if !errors.is_empty() {
        return Err(errors);
    }

    let mut tables: BTreeMap<&str, Loaded> = BTreeMap::new();
    for (schema, load) in &plan {
        let units = &units[schema.store.as_str()];
        let mut loaded = read_table(schema, load, units, files, &mut errors);
        let before = errors.len();
        collapse(schema, load, &mut loaded, &mut errors);
        check_references(program, schema, load, &loaded, &tables, &mut errors);
        loaded.clean &= errors.len() == before;
        tables.insert(&schema.store, loaded);
    }
    if !errors.is_empty() {
        return Err(errors);
    }
    let tables = plan
        .iter()
        .map(|(schema, _)| {
            let loaded = tables.remove(schema.store.as_str());
            (*schema, loaded.map(|t| t.rows).unwrap_or_default())
        })
        .collect();
    Ok(Loads { tables, floors })
}

/// Pair every store with its `load` entry, in `domain` order: a referenced
/// store before the one that refers to it.  Everything a binding can get
/// wrong without reading a cell is reported here.
fn plan<'a, 'b>(
    program: &'a ResolvedProgram,
    bindings: &'b Bindings,
    files: &BTreeMap<String, Vec<u8>>,
    errors: &mut Vec<BatchError>,
) -> Vec<(&'a Schema, &'b Load)> {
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
        if load.collapse && !schema.shape().keyed {
            errors.push(fail(format!(
                "`{}` keeps every row, so `collapse` has nothing to collapse",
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

/// The factor that takes a cell of each unit-bound column to its base
/// unit, by column name.
type Units = BTreeMap<String, f64>;

/// Evaluate each column's `unit` in the program's scope and check it
/// against the column's dimension (decision 2).
fn units(
    program: &ResolvedProgram,
    schema: &Schema,
    load: &Load,
    errors: &mut Vec<BatchError>,
) -> Units {
    let mut units = Units::new();
    for (name, binding) in &load.columns {
        let Some(unit) = &binding.unit else {
            continue;
        };
        // `plan` has already reported an unknown column.
        let Some(column) = schema.columns.iter().find(|c| &c.name == name) else {
            continue;
        };
        let at = format!("`{}.{name}`", schema.store);
        let checked = match &column.ty {
            ColumnType::Quantity(dimension) => match program.scope.quantity(unit) {
                Ok((_, dim)) if dim != *dimension => Err(format!(
                    "{at}: the unit `{unit}` is a {dim}, but the column is a {dimension}"
                )),
                Ok((factor, _)) if !(factor.is_finite() && factor > 0.0) => Err(format!(
                    "{at}: the unit `{unit}` is not a positive quantity"
                )),
                Ok((factor, _)) => Ok(factor),
                Err(why) => Err(format!("{at}: the unit `{unit}`: {why}")),
            },
            _ => Err(format!(
                "{at}: `unit` applies to a quantity, and the column is not one"
            )),
        };
        match checked {
            Ok(factor) => {
                units.insert(name.clone(), factor);
            }
            Err(message) => errors.push(BatchError {
                store: Some(schema.store.clone()),
                message,
            }),
        }
    }
    units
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
    units: &Units,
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
    // The lines before the table are discarded unparsed (ADR 0070).
    let skipped = load.options.skip_lines;
    let start = match skip_lines(text, skipped) {
        Ok(start) => start,
        Err(lines) => {
            fail(format!(
                "`{file}` has {lines} line{}, fewer than its `skip_lines` of {skipped}",
                plural(lines)
            ));
            return loaded;
        }
    };
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(load.options.delimiter)
        .from_reader(&text.as_bytes()[start..]);
    let mut records = reader.records().peekable();

    let headers: Option<Vec<String>> = if load.options.has_header {
        match records.next() {
            Some(Ok(record)) => Some(record.iter().map(trim).collect()),
            Some(Err(e)) => {
                fail(format!("`{file}`: {e}"));
                return loaded;
            }
            None if skipped > 0 => {
                fail(format!(
                    "`{file}` has no header after its first {skipped} line{}",
                    plural(skipped)
                ));
                return loaded;
            }
            None => {
                fail(format!("`{file}` is empty: it has no header"));
                return loaded;
            }
        }
    } else {
        None
    };
    // Every record is as wide as the header, or with none as the first.
    let width = match &headers {
        Some(headers) => Some(headers.len()),
        None => records
            .peek()
            .and_then(|r| r.as_ref().ok())
            .map(csv::StringRecord::len),
    };
    let beyond = |at: usize, field: &str| {
        format!(
            "{field} is bound to column {at}, but `{file}` has {} column{}",
            width.unwrap_or(0),
            plural(width.unwrap_or(0))
        )
    };

    // Every field binds to a header that exists, optional attributes
    // included: a misspelled header must not load as a missing column.
    let mut sources = Vec::with_capacity(schema.columns.len());
    for column in &schema.columns {
        let field = format!("`{}.{}`", schema.store, column.name);
        let bound = load.columns.get(&column.name).map(|b| &b.source);
        let (name, position) = match bound {
            Some(Source::Index) => {
                sources.push(From::Index);
                continue;
            }
            Some(Source::Header(h)) => (h.as_str(), None),
            Some(Source::Position { at, header }) => {
                (header.as_deref().unwrap_or(&column.name), Some(*at))
            }
            None => (column.name.as_str(), None),
        };
        // A file with no header is read by position only (ADR 0070
        // decision 3).
        let Some(headers) = &headers else {
            match bound {
                Some(Source::Position { at, header: None }) => match width {
                    Some(w) if *at > w => fail(beyond(*at, &field)),
                    _ => sources.push(From::Cell(at - 1)),
                },
                Some(Source::Position {
                    header: Some(h), ..
                }) => fail(format!(
                    "`{file}` has no header to match {} for {field}; give it \
                     its `position` alone",
                    shown(h)
                )),
                _ => fail(format!(
                    "`{file}` has no header, so {field} is bound by a `position`"
                )),
            }
            continue;
        };
        if let Some(at) = position
            && at > headers.len()
        {
            fail(beyond(at, &field));
            continue;
        }
        // A field bound by its own name whose header is spelled otherwise
        // (`Happiness Rank` for `happiness_rank`) reads the one header that
        // normalizes to its name.
        let normalized;
        let name = if position.is_none() && name == column.name {
            match normalized_header(headers, name, &column.ty) {
                Ok(Some(found)) => {
                    normalized = found;
                    normalized.as_str()
                }
                Ok(None) => name,
                Err(candidates) => {
                    fail(format!(
                        "`{file}` has no header `{name}` for {field}, and {} all \
                         read as it; bind the one it is in the bindings",
                        candidates
                            .iter()
                            .map(|h| format!("`{h}`"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                    continue;
                }
            }
        } else {
            name
        };
        // By name, any column with the header; by position, that column.
        let present = |text: &str| match position {
            Some(at) => headers[at - 1] == text,
            None => headers.iter().any(|h| h == text),
        };
        // What an export writes for a quantity (decision 6): the header
        // that states the base unit.
        let stated = quantity_header(name, &column.ty);
        let bare = present(name);
        let with_unit = stated.as_deref().is_some_and(present);
        // A quantity's unit is never assumed (decision 2): the binding
        // gives it, or the header states the base unit, and the two never
        // disagree.
        let chosen: Option<&str> = match (&stated, units.get(&column.name), bare, with_unit) {
            (None, _, true, _) | (Some(_), Some(_), true, _) => Some(name),
            (None, _, false, _) => None,
            (Some(stated), None, _, true) => Some(stated),
            (Some(stated), Some(factor), false, true) if *factor == 1.0 => Some(stated),
            (Some(stated), Some(_), false, true) => {
                fail(format!(
                    "`{file}`: the header `{stated}` and the `unit` of {field} disagree"
                ));
                continue;
            }
            (Some(stated), None, true, false) => {
                fail(format!(
                    "`{file}`: the header `{name}` does not state the unit of {field}; \
                     write it as `{stated}`, or give the column a `unit` in the bindings"
                ));
                continue;
            }
            (Some(_), _, false, false) => None,
        };
        let Some(text) = chosen else {
            let expected = stated
                .as_deref()
                .filter(|_| !units.contains_key(&column.name))
                .unwrap_or(name);
            match position {
                None => fail(format!(
                    "`{file}` has no header `{expected}` for {field}; its headers are {}",
                    headers.join(", ")
                )),
                Some(at) => fail(format!(
                    "column {at} of `{file}` has {}, but {field} expects {}; \
                     the columns may have moved",
                    shown(&headers[at - 1]),
                    shown(expected)
                )),
            }
            continue;
        };
        // A repeated header names no column (ADR 0070 decision 2), and a
        // header that appears once, blank or not, is bound by name.
        let at: Vec<usize> = (1..=headers.len())
            .filter(|&i| headers[i - 1] == text)
            .collect();
        match position {
            None if at.len() == 1 => sources.push(From::Cell(at[0] - 1)),
            None => fail(format!(
                "`{file}` has {} at columns {}, which is not unique, so it cannot \
                 name the column of {field}; bind it with a `position`",
                shown(text),
                at.iter()
                    .map(usize::to_string)
                    .collect::<Vec<_>>()
                    .join(", ")
            )),
            // A unique blank header may still be bound by position.
            Some(_) if !text.is_empty() && at.len() == 1 => fail(format!(
                "`{file}` has the header `{text}` once, so bind {field} by name, \
                 without a `position`"
            )),
            Some(at) => sources.push(From::Cell(at - 1)),
        }
    }
    if sources.len() != schema.columns.len() {
        return loaded;
    }
    // How a diagnostic names the column of a cell.
    let column_of = |at: usize| match &headers {
        Some(h) if !h[at].is_empty() && h.iter().filter(|x| **x == h[at]).count() == 1 => {
            format!("column `{}`", h[at])
        }
        Some(h) if !h[at].is_empty() => format!("column {} (`{}`)", at + 1, h[at]),
        _ => format!("column {}", at + 1),
    };

    for (i, record) in records.enumerate() {
        let n = i + 1;
        let record = match record {
            Ok(record) => record,
            Err(e) => {
                fail(format!("{file}, record {n}: {e}"));
                continue;
            }
        };
        // Lines count from the top of the file, skipped lines included.
        let line = record.position().map_or(0, csv::Position::line) + skipped as u64;
        let at = format!("{file}, record {n} (line {line})");
        if let Some(width) = width
            && record.len() != width
        {
            let against = if headers.is_some() {
                "the header"
            } else {
                "the first record"
            };
            fail(format!(
                "{at}: {} fields, but {against} has {width}",
                record.len()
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
            let header = column_of(at_cell);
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
                        "{at}, {header}: the cell is missing, but `{}` {why}",
                        column.name
                    ));
                }
                continue;
            }
            let value = parse_scalar(&column.ty, &cell).and_then(|value| {
                // A cell written in the column's unit, taken to the base unit.
                match (value, units.get(&column.name)) {
                    (Value::Real(x), Some(factor)) if (x * factor).is_finite() => {
                        Ok(Value::Real(x * factor))
                    }
                    (Value::Real(_), Some(_)) => Err(format!(
                        "`{cell}` is too large for a `real` in its base unit"
                    )),
                    (value, _) => Ok(value),
                }
            });
            match value {
                Ok(value) => row.push(value),
                Err(why) => fail(format!("{at}, {header}: {why}")),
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

/// The byte offset just past the first `n` lines of `text`, a line ending
/// at `\r\n`, `\n`, or a lone `\r`, and a last line without an end
/// counting too.  With fewer lines, how many there are.
fn skip_lines(text: &str, n: usize) -> Result<usize, usize> {
    let bytes = text.as_bytes();
    let mut at = 0;
    for lines in 0..n {
        if at >= bytes.len() {
            return Err(lines);
        }
        match bytes[at..].iter().position(|&b| b == b'\n' || b == b'\r') {
            Some(end) => {
                at += end + 1;
                if bytes[at - 1] == b'\r' && bytes.get(at) == Some(&b'\n') {
                    at += 1;
                }
            }
            None => at = bytes.len(),
        }
    }
    Ok(at)
}

/// The name a field bound by its own name reads when no header is spelled
/// exactly so: the one header that normalizes to it, by
/// [`super::header_name`].  For a quantity the header may also state the
/// base unit (`Floor Area [meter]`), and the name is then the header
/// without it.  `Ok(None)` when a header is spelled exactly so, or none
/// normalizes to it; the headers that do, when more than one does.
fn normalized_header(
    headers: &[String],
    name: &str,
    ty: &ColumnType,
) -> Result<Option<String>, Vec<String>> {
    let stated = quantity_header(name, ty);
    if headers
        .iter()
        .any(|h| h == name || stated.as_deref() == Some(h.as_str()))
    {
        return Ok(None);
    }
    let bare = super::header_name(name);
    let with_unit = stated.as_deref().map(super::header_name);
    let mut found: Vec<(&String, String)> = Vec::new();
    for header in headers {
        let key = super::header_name(header);
        let read_as = if key == bare {
            header.clone()
        } else if with_unit.as_deref() == Some(key.as_str()) {
            // The name is the header before its bracketed unit, which must
            // be the base unit exactly, as an export writes it.
            match header.rsplit_once('[') {
                Some((before, _))
                    if quantity_header(before.trim_end(), ty).as_ref() == Some(header) =>
                {
                    before.trim_end().to_string()
                }
                _ => continue,
            }
        } else {
            continue;
        };
        if !found.iter().any(|(h, _)| *h == header) {
            found.push((header, read_as));
        }
    }
    match found.len() {
        0 => Ok(None),
        1 => Ok(Some(found.remove(0).1)),
        _ => Err(found.into_iter().map(|(h, _)| h.clone()).collect()),
    }
}

/// A header as a diagnostic shows it: a blank one is said to be blank.
fn shown(header: &str) -> String {
    if header.is_empty() {
        "a blank header".to_string()
    } else {
        format!("the header `{header}`")
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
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

/// A store with one row per key rejects a repeated key (ADR 0064).  With
/// `collapse`, it keeps one of several identical rows and still rejects
/// two that differ: this is what lets one wide file feed several stores
/// by projection.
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
            Some(&first) if load.collapse && rows[first] == row => {}
            Some(&first) => {
                let key = describe(
                    key.iter().map(|&i| schema.columns[i].name.as_str()),
                    &values,
                );
                let (earlier, store) = (origin[first].0, &schema.store);
                let what = if key.is_empty() {
                    // A keyless store holds one row (ADR 0067 decision 8).
                    let same = if rows[first] == row {
                        format!("repeats record {earlier}")
                    } else {
                        format!("is a second row after record {earlier}")
                    };
                    format!("{same}; `{store}` has no key, so it holds one row")
                } else if rows[first] == row {
                    format!(
                        "{key} repeats record {earlier}; `{store}` holds one row \
                         per key (set `collapse = true` on its `load` entry if \
                         the file repeats rows on purpose)"
                    )
                } else {
                    format!(
                        "{key} already holds a different row (record {earlier}); \
                         `{store}` holds one row per key"
                    )
                };
                errors.push(BatchError {
                    store: Some(store.clone()),
                    message: format!("{}, record {} (line {}): {what}", load.file, at.0, at.1),
                });
            }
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
