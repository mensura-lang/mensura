//! Store declarations and their bindings from CSV files
//! (`docs/toolkit/08-batch-io.md`, "Scaffolding a program").
//!
//! Two steps.  [`profile`] reads each file and says what it holds: per
//! column, its type, its empty cells, and whether its values repeat.
//! [`scaffold`] takes, per file, what the data cannot say (the key, rows
//! per key, and completeness), refuses the answers the data refutes, and
//! writes a store: one field per column, named by [`header_name`], typed
//! by the first type whose grammar reads every present cell, optional
//! when a cell is empty.  The loader binds a field to the header that
//! normalizes to its name, so a field needs a binding only when its
//! header cannot name it.  Nothing here reads a filesystem.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use mensura_types::ColumnType;

use super::Options;
use crate::scalar::parse_scalar;

/// The field name a header reads as: lowercase, with every run of
/// characters that are not letters or digits turned into one `_`, and none
/// at either end.  `Happiness Rank` is `happiness_rank`, and a field
/// bound by its own name reads the one header that normalizes to it.
pub fn header_name(header: &str) -> String {
    let mut out = String::new();
    let mut gap = false;
    for c in header.chars().flat_map(char::to_lowercase) {
        if c.is_alphanumeric() {
            if gap && !out.is_empty() {
                out.push('_');
            }
            gap = false;
            out.push(c);
        } else {
            gap = true;
        }
    }
    out
}

/// A program and its bindings, as text, for a set of files.
#[derive(Clone, Debug, PartialEq)]
pub struct Scaffold {
    /// The declarations: a unit and a store per file.
    pub source: String,
    /// The bindings file, TOML: a `load` entry per file.
    pub bindings: String,
    /// Whether the bindings say more than the defaults: a position key, a
    /// header that does not name its field, or a delimiter.  When they do
    /// not, a run by `--data` loads the files as well.
    pub needs_bindings: bool,
}

/// One file to scaffold: the name its `load` entry writes, and its bytes.
pub struct ScaffoldFile<'a> {
    pub file: &'a str,
    pub bytes: &'a [u8],
}

/// What identifies the entity a row is about.
#[derive(Clone, Debug, PartialEq)]
pub enum Key {
    /// These columns, by field name or header.
    Columns(Vec<String>),
    /// The record's position in the file: each record is an entity.
    Position,
}

/// How many rows an entity may have.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rows {
    One,
    Several,
}

/// What a file means, which its data cannot say.
#[derive(Clone, Debug, PartialEq)]
pub struct Decisions {
    pub key: Key,
    pub rows: Rows,
    /// Whether the file lists every entity there is: a `registry`.
    pub complete: bool,
    /// The unit's name; derived from the key when absent.
    pub unit: Option<String>,
}

/// What one file holds, for the decisions.
#[derive(Clone, Debug, PartialEq)]
pub struct Profile {
    pub file: String,
    pub rows: usize,
    pub columns: Vec<ColumnProfile>,
    /// Pairs of fields whose values together never repeat, though each
    /// does alone.
    pub pairs: Vec<(String, String)>,
}

/// What one column holds.
#[derive(Clone, Debug, PartialEq)]
pub struct ColumnProfile {
    pub field: String,
    pub header: String,
    pub ty: &'static str,
    /// The rows where the column is empty.
    pub empty: usize,
    /// The distinct present values.
    pub values: usize,
    /// The most rows one value is on.
    pub most: usize,
}

impl Profile {
    /// The profile as text: a line per column.
    pub fn render(&self) -> String {
        let mut out = format!(
            "`{}`: {} row{}\n",
            self.file,
            self.rows,
            if self.rows == 1 { "" } else { "s" }
        );
        // A field shows its header whenever the two are spelled apart, so
        // the file's own spelling is never lost to the normalization.
        let name = |c: &ColumnProfile| match header_note(&c.header, &c.field) {
            Some(note) => format!("{} ({note})", c.field),
            None => c.field.clone(),
        };
        let width = self
            .columns
            .iter()
            .map(|c| name(c).chars().count())
            .max()
            .unwrap_or(0);
        for c in &self.columns {
            let mut notes = Vec::new();
            if c.empty == self.rows {
                notes.push("empty on every row".to_string());
            } else {
                if c.empty > 0 {
                    notes.push(format!("empty on {} row{}", c.empty, plural(c.empty)));
                }
                if c.most == 1 {
                    notes.push("no value repeats".into());
                } else {
                    notes.push(format!(
                        "{} value{}, up to {} rows each",
                        c.values,
                        plural(c.values),
                        c.most
                    ));
                }
            }
            let _ = writeln!(
                out,
                "  {:width$}  {:8}  {}",
                name(c),
                c.ty,
                notes.join("; ")
            );
        }
        for (a, b) in &self.pairs {
            let _ = writeln!(out, "  `{a}` and `{b}` together: no pair of values repeats");
        }
        out
    }
}

/// `header "<header>"` when `field` is not `header` spelled exactly.
fn header_note(header: &str, field: &str) -> Option<String> {
    (header != field).then(|| format!("header {}", quoted(header)))
}

/// `lines`, each with its comment, if any, aligned after the longest.
fn commented(lines: &[(String, Option<String>)]) -> Vec<String> {
    let width = lines
        .iter()
        .filter(|(_, c)| c.is_some())
        .map(|(l, _)| l.chars().count())
        .max()
        .unwrap_or(0);
    lines
        .iter()
        .map(|(line, comment)| match comment {
            Some(c) => format!("{line:width$}  // {c}"),
            None => line.clone(),
        })
        .collect()
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// The types a column is tried at, in order: the first whose grammar reads
/// every present cell is the column's.  `text` reads anything.
const TYPES: [(ColumnType, &str); 6] = [
    (ColumnType::Bool, "bool"),
    (ColumnType::Int, "int"),
    (ColumnType::Real, "real"),
    (ColumnType::Date, "date"),
    (ColumnType::DateTime, "datetime"),
    (ColumnType::Instant, "instant"),
];

/// The most column pairs a profile lists, and the columns it pairs.
const PAIRS: usize = 3;
const PAIRED_COLUMNS: usize = 20;

/// What each of `files` holds, read under `options`.
pub fn profile(files: &[ScaffoldFile<'_>], options: &Options) -> Result<Vec<Profile>, String> {
    files
        .iter()
        .map(|file| {
            let table = read(file, options)?;
            Ok(profile_of(file.file, &table, options))
        })
        .collect()
}

fn profile_of(file: &str, table: &Table, options: &Options) -> Profile {
    let rows = table.records.len();
    let fields = plan_columns(&table.headers);
    let columns: Vec<ColumnProfile> = fields
        .iter()
        .enumerate()
        .map(|(i, column)| {
            let cells = present(table, i, options);
            let mut counts: BTreeMap<&str, usize> = BTreeMap::new();
            for c in &cells {
                *counts.entry(c).or_default() += 1;
            }
            ColumnProfile {
                field: column.field.clone(),
                header: table.headers[i].clone(),
                ty: infer(&cells),
                empty: rows - cells.len(),
                values: counts.len(),
                most: counts.values().copied().max().unwrap_or(0),
            }
        })
        .collect();
    let candidates: Vec<usize> = columns
        .iter()
        .enumerate()
        .filter(|(_, c)| c.empty == 0 && c.most > 1 && c.ty != "real")
        .map(|(i, _)| i)
        .take(PAIRED_COLUMNS)
        .collect();
    let mut pairs = Vec::new();
    'pairs: for (n, &a) in candidates.iter().enumerate() {
        for &b in &candidates[n + 1..] {
            if repeat(table, &[a, b]).is_none() {
                pairs.push((columns[a].field.clone(), columns[b].field.clone()));
                if pairs.len() == PAIRS {
                    break 'pairs;
                }
            }
        }
    }
    Profile {
        file: file.to_string(),
        rows,
        columns,
        pairs,
    }
}

/// Declarations and bindings for `files`, each with what it means, read
/// under `options`.  Every answer the data refutes is refused, with its
/// evidence, and then nothing is written.
pub fn scaffold(
    files: &[(ScaffoldFile<'_>, Decisions)],
    options: &Options,
) -> Result<Scaffold, String> {
    let mut source = String::new();
    let mut bindings = String::new();
    let mut needs_bindings = options.delimiter != Options::default().delimiter;
    let mut refusals = Vec::new();
    let mut stores = BTreeSet::new();
    let mut units = BTreeSet::new();
    for (file, decisions) in files {
        let table = read(file, options)?;
        let store = fresh(
            &mut stores,
            identifier(&header_name(stem(file.file)), "table", "table"),
        );
        let columns = plan_columns(&table.headers);
        let rows = table.records.len();
        let name = file.file;

        // The key's columns, each checked against the data.
        let mut key = Vec::new();
        if let Key::Columns(names) = &decisions.key {
            if names.is_empty() {
                refusals.push(format!("`{name}`: the key names no column"));
            }
            for wanted in names {
                let found = columns.iter().position(|c| c.field == *wanted).or_else(|| {
                    table
                        .headers
                        .iter()
                        .position(|h| h == wanted || header_name(h) == header_name(wanted))
                });
                match found {
                    Some(i) if key.contains(&i) => {}
                    Some(i) => key.push(i),
                    None => refusals.push(format!(
                        "`{name}` has no column `{wanted}`; its columns are {}",
                        columns
                            .iter()
                            .map(|c| format!("`{}`", c.field))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
                }
            }
        }
        for &i in &key {
            let field = &columns[i].field;
            let cells = present(&table, i, options);
            if cells.len() < rows {
                let first = (0..rows)
                    .find(|&r| options.missing.contains(&table.records[r][i]))
                    .map_or(0, |r| r + 1);
                refusals.push(format!(
                    "`{name}`: `{field}` is empty on {} row{} (the first is record {first}), \
                     and a key cannot be missing",
                    rows - cells.len(),
                    plural(rows - cells.len())
                ));
            } else if infer(&cells) == "real" {
                refusals.push(format!(
                    "`{name}`: `{field}` holds real numbers, which cannot be a key"
                ));
            }
        }
        match (&decisions.key, decisions.rows) {
            (Key::Position, Rows::Several) => refusals.push(format!(
                "`{name}`: under a position key each key is one record, so there cannot \
                 be several rows per key"
            )),
            (Key::Columns(_), Rows::One) if !key.is_empty() => {
                if let Some((value, records)) = repeat(&table, &key) {
                    let fields: Vec<String> = key
                        .iter()
                        .map(|&i| format!("`{}`", columns[i].field))
                        .collect();
                    refusals.push(format!(
                        "`{name}`: {} {value} is on records {}, so the key has several rows; \
                         say several rows per key, or add a column to the key",
                        fields.join(" and "),
                        records
                            .iter()
                            .map(ToString::to_string)
                            .collect::<Vec<_>>()
                            .join(" and ")
                    ));
                }
            }
            _ => {}
        }
        if let Some(unit) = &decisions.unit
            && !(mensura_syntax::is_identifier(unit)
                && unit.chars().next().is_some_and(char::is_alphabetic))
        {
            refusals.push(format!("`{unit}` is not a name a unit can have"));
        }
        if !refusals.is_empty() {
            continue;
        }

        // The declaration.
        let unit = fresh(
            &mut units,
            decisions
                .unit
                .clone()
                .unwrap_or_else(|| match &decisions.key {
                    Key::Position => format!("{}Row", pascal(&store)),
                    Key::Columns(_) if key.len() == 1 => {
                        let field = &columns[key[0]].field;
                        pascal(
                            field
                                .strip_suffix("_id")
                                .filter(|s| !s.is_empty())
                                .unwrap_or(field),
                        )
                    }
                    Key::Columns(_) => format!("{}Key", pascal(&store)),
                }),
        );
        let position_key = ["row", "row_number", "record"]
            .into_iter()
            .find(|k| columns.iter().all(|c| c.field != *k))
            .unwrap_or("row_index");
        // The key fields in the order the decision named them.
        // Each line carries its header when the field's name is not it.
        let key_fields: Vec<(String, Option<String>)> = key
            .iter()
            .map(|&i| {
                let ty = infer(&present(&table, i, options));
                let field = &columns[i].field;
                (
                    format!("  {field}: {ty}"),
                    header_note(&table.headers[i], field),
                )
            })
            .collect();
        let mut fields = Vec::new();
        let mut optional = Vec::new();
        for (i, column) in columns.iter().enumerate() {
            if key.contains(&i) {
                continue;
            }
            let cells = present(&table, i, options);
            let ty = infer(&cells);
            let empty = rows - cells.len();
            if empty > 0 {
                optional.push(format!(
                    "`{}` is optional: it is empty on {empty} row{}.",
                    column.field,
                    plural(empty)
                ));
            }
            fields.push((
                format!(
                    "    {}: {ty}{}",
                    column.field,
                    if empty > 0 { "?" } else { "" }
                ),
                header_note(&table.headers[i], &column.field),
            ));
        }
        let keyed = match &decisions.key {
            Key::Position => "keyed by its position in the file: each record is an entity".into(),
            Key::Columns(_) => format!(
                "keyed by {}, {} per key",
                key.iter()
                    .map(|&i| format!("`{}`", columns[i].field))
                    .collect::<Vec<_>>()
                    .join(" and "),
                match decisions.rows {
                    Rows::One => "one row",
                    Rows::Several => "several rows",
                }
            ),
        };
        let _ = writeln!(
            source,
            "// From `{name}`: {rows} row{}, {keyed}.",
            plural(rows)
        );
        if decisions.complete {
            let _ = writeln!(
                source,
                "// A registry: the file is taken to list every {unit} there is, which the \
                 data cannot confirm."
            );
        }
        for line in &optional {
            let _ = writeln!(source, "// {line}");
        }
        match &decisions.key {
            Key::Position => {
                let _ = writeln!(source, "unit {unit} {{\n  {position_key}: int\n}}\n");
            }
            Key::Columns(_) => {
                let _ = writeln!(
                    source,
                    "unit {unit} {{\n{}\n}}\n",
                    commented(&key_fields).join("\n")
                );
            }
        }
        let kind = if decisions.complete {
            "registry"
        } else {
            "store"
        };
        let _ = writeln!(source, "{kind} {store} {{\n  unit {{ {unit} }}");
        let attr = match decisions.rows {
            Rows::One => "attr",
            Rows::Several => "attr*",
        };
        if fields.is_empty() && decisions.rows == Rows::One {
            let _ = writeln!(source, "}}\n");
        } else if fields.is_empty() {
            // Without it, a key repeated in the file would not load.
            let _ = writeln!(source, "  attr* {{}}\n}}\n");
        } else {
            let _ = writeln!(
                source,
                "  {attr} {{\n{}\n  }}\n}}\n",
                commented(&fields).join("\n")
            );
        }

        // The bindings.
        let _ = writeln!(
            bindings,
            "[[load]]\nstore = {}\nfile = {}",
            quoted(&store),
            quoted(name)
        );
        if options.delimiter != Options::default().delimiter {
            let _ = writeln!(
                bindings,
                "\n[load.options]\ndelimiter = {}",
                quoted(&char::from(options.delimiter).to_string())
            );
        }
        let mut entries = Vec::new();
        if decisions.key == Key::Position {
            entries.push(format!("{position_key} = {{ index = true }}"));
        }
        for column in &columns {
            match &column.binding {
                Binding::None => {}
                Binding::Header(h) => entries.push(format!("{} = {}", column.field, quoted(h))),
                Binding::Position(at, h) => entries.push(format!(
                    "{} = {{ header = {}, position = {at} }}",
                    column.field,
                    quoted(h)
                )),
            }
        }
        if !entries.is_empty() {
            needs_bindings = true;
            let _ = writeln!(bindings, "\n[load.columns]\n{}", entries.join("\n"));
        }
        bindings.push('\n');
    }
    if !refusals.is_empty() {
        return Err(refusals.join("\n"));
    }
    Ok(Scaffold {
        source: source.trim_end().to_string() + "\n",
        bindings: bindings.trim_end().to_string() + "\n",
        needs_bindings,
    })
}

/// The present cells of column `i`.
fn present<'t>(table: &'t Table, i: usize, options: &Options) -> Vec<&'t str> {
    table
        .records
        .iter()
        .map(|r| r[i].as_str())
        .filter(|c| !options.missing.iter().any(|m| m == c))
        .collect()
}

/// The first value of `columns` that repeats, as text, and the two
/// records (1-based) it is first on; `None` when no value repeats.
fn repeat(table: &Table, columns: &[usize]) -> Option<(String, [usize; 2])> {
    let mut seen: BTreeMap<Vec<&str>, usize> = BTreeMap::new();
    for (r, record) in table.records.iter().enumerate() {
        let value: Vec<&str> = columns.iter().map(|&i| record[i].as_str()).collect();
        if let Some(&first) = seen.get(&value) {
            let shown = value
                .iter()
                .map(|v| format!("`{v}`"))
                .collect::<Vec<_>>()
                .join(", ");
            let shown = if columns.len() == 1 {
                shown
            } else {
                format!("({shown})")
            };
            return Some((shown, [first + 1, r + 1]));
        }
        seen.insert(value, r);
    }
    None
}

/// A file as read: its header and its records, every cell trimmed as the
/// options say.
struct Table {
    headers: Vec<String>,
    records: Vec<Vec<String>>,
}

fn read(file: &ScaffoldFile<'_>, options: &Options) -> Result<Table, String> {
    let name = file.file;
    let bytes = file
        .bytes
        .strip_prefix(b"\xEF\xBB\xBF")
        .unwrap_or(file.bytes);
    let text = std::str::from_utf8(bytes).map_err(|_| format!("`{name}` is not UTF-8"))?;
    let trim = |s: &str| if options.trim { s.trim() } else { s }.to_string();
    let mut reader = csv::ReaderBuilder::new()
        .has_headers(false)
        .flexible(true)
        .delimiter(options.delimiter)
        .from_reader(text.as_bytes());
    let mut records = reader.records();
    let headers: Vec<String> = match records.next() {
        Some(Ok(record)) => record.iter().map(trim).collect(),
        Some(Err(e)) => return Err(format!("`{name}`: {e}")),
        None => return Err(format!("`{name}` is empty: it has no header")),
    };
    let mut rows = Vec::new();
    for (i, record) in records.enumerate() {
        let record = record.map_err(|e| format!("`{name}`, record {}: {e}", i + 1))?;
        if record.len() != headers.len() {
            return Err(format!(
                "`{name}`, record {}: {} fields, but the header has {}",
                i + 1,
                record.len(),
                headers.len()
            ));
        }
        rows.push(record.iter().map(trim).collect());
    }
    Ok(Table {
        headers,
        records: rows,
    })
}

/// How a scaffolded field finds its column.
enum Binding {
    /// By its own name, exactly or normalized: no entry.
    None,
    /// By a header that appears once.
    Header(String),
    /// By position, under a header that repeats.
    Position(usize, String),
}

struct Column {
    field: String,
    binding: Binding,
}

/// A field per header, named by [`header_name`], with the binding the
/// loader needs to find its column.
fn plan_columns(headers: &[String]) -> Vec<Column> {
    let count = |h: &str| headers.iter().filter(|x| *x == h).count();
    let mut taken = BTreeSet::new();
    let mut columns = Vec::new();
    for (i, header) in headers.iter().enumerate() {
        let at = i + 1;
        let field = fresh(
            &mut taken,
            identifier(&header_name(header), "column", &format!("column_{at}")),
        );
        // The loader binds the field by its own name when exactly one header
        // is the name, or, with none, exactly one normalizes to it.
        let exact = count(&field);
        let normalized = headers.iter().filter(|h| header_name(h) == field).count();
        let found = if exact > 0 {
            exact == 1 && *header == field
        } else {
            normalized == 1 && header_name(header) == field
        };
        let binding = if count(header) > 1 {
            Binding::Position(at, header.clone())
        } else if found {
            Binding::None
        } else {
            Binding::Header(header.clone())
        };
        columns.push(Column { field, binding });
    }
    columns
}

/// The first type whose grammar reads every cell; `text` otherwise.  An
/// integer written with a leading zero (`007`) is read as text: the zero
/// is part of an identifier, which an `int` would drop.
fn infer(cells: &[&str]) -> &'static str {
    if cells.is_empty() {
        return "text";
    }
    let leading_zero = |c: &&str| {
        let digits = c.strip_prefix(['-', '+']).unwrap_or(c);
        digits.len() > 1 && digits.starts_with('0') && digits.bytes().all(|b| b.is_ascii_digit())
    };
    for (ty, name) in &TYPES {
        if *name == "int" && cells.iter().any(leading_zero) {
            return "text";
        }
        if cells.iter().all(|c| parse_scalar(ty, c).is_ok()) {
            return name;
        }
    }
    "text"
}

/// `name` if it is an identifier, else `name` after `prefix` (`2019` is
/// `column_2019`), else `fallback`.
fn identifier(name: &str, prefix: &str, fallback: &str) -> String {
    let prefixed = format!("{prefix}_{name}");
    if mensura_syntax::is_identifier(name) && name.chars().next().is_some_and(char::is_alphabetic) {
        name.to_string()
    } else if !name.is_empty() && mensura_syntax::is_identifier(&prefixed) {
        prefixed
    } else {
        fallback.to_string()
    }
}

/// `name`, or `name_2`, `name_3`, and so on, whichever is not taken yet.
fn fresh(taken: &mut BTreeSet<String>, name: String) -> String {
    let mut candidate = name.clone();
    let mut n = 2;
    while taken.contains(&candidate) {
        candidate = format!("{name}_{n}");
        n += 1;
    }
    taken.insert(candidate.clone());
    candidate
}

/// A file name without its directories and extension.
fn stem(file: &str) -> &str {
    let base = file.rsplit(['/', '\\']).next().unwrap_or(file);
    base.rsplit_once('.').map_or(base, |(stem, _)| stem)
}

/// `machine_id` as `MachineId`.
fn pascal(name: &str) -> String {
    let mut out = String::new();
    for part in name.split('_').filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out
}

/// A TOML basic string.
fn quoted(s: &str) -> String {
    let mut out = String::from("\"");
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", c as u32);
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::batch::{Bindings, OnDrop, batch};

    fn keyed(columns: &[&str], rows: Rows, complete: bool) -> Decisions {
        Decisions {
            key: Key::Columns(columns.iter().map(|c| c.to_string()).collect()),
            rows,
            complete,
            unit: None,
        }
    }

    fn by_position() -> Decisions {
        Decisions {
            key: Key::Position,
            rows: Rows::One,
            complete: false,
            unit: None,
        }
    }

    #[test]
    fn a_header_normalizes_to_a_field_name() {
        for (header, name) in [
            ("Happiness Rank", "happiness_rank"),
            ("happiness_rank", "happiness_rank"),
            ("  GDP (per capita) ", "gdp_per_capita"),
            ("PassengerId", "passengerid"),
            ("Ship-Date", "ship_date"),
            ("Ação", "ação"),
            ("%", ""),
            ("", ""),
        ] {
            assert_eq!(header_name(header), name, "{header:?}");
        }
    }

    fn try_scaffold(
        files: &[(&str, &str, Decisions)],
        options: &Options,
    ) -> Result<Scaffold, String> {
        let inputs: Vec<(ScaffoldFile<'_>, Decisions)> = files
            .iter()
            .map(|(file, text, d)| {
                (
                    ScaffoldFile {
                        file,
                        bytes: text.as_bytes(),
                    },
                    d.clone(),
                )
            })
            .collect();
        scaffold(&inputs, options)
    }

    /// Scaffold `files`, then resolve the program and load the files with
    /// the bindings it wrote: a scaffold is only as good as its run.
    fn scaffold_and_run(files: &[(&str, &str, Decisions)]) -> (Scaffold, super::super::Outputs) {
        scaffold_and_run_with(files, &Options::default())
    }

    fn scaffold_and_run_with(
        files: &[(&str, &str, Decisions)],
        options: &Options,
    ) -> (Scaffold, super::super::Outputs) {
        let scaffold = try_scaffold(files, options).expect("scaffolds");
        let tokens = mensura_syntax::tokenize(&scaffold.source).expect("should lex");
        let ast =
            mensura_syntax::parse(&tokens).unwrap_or_else(|e| panic!("{e:?}\n{}", scaffold.source));
        let program =
            mensura_types::resolve(&ast).unwrap_or_else(|e| panic!("{e:?}\n{}", scaffold.source));
        let bindings = Bindings::from_toml(&scaffold.bindings)
            .unwrap_or_else(|e| panic!("{e}\n{}", scaffold.bindings));
        let bytes = files
            .iter()
            .map(|(file, text, _)| (file.to_string(), text.as_bytes().to_vec()))
            .collect();
        let outputs = batch(&program, &bindings, &bytes, OnDrop::Stop)
            .unwrap_or_else(|e| panic!("{e:?}\n{}\n{}", scaffold.source, scaffold.bindings));
        (scaffold, outputs)
    }

    const HAPPINESS: &str = "Country,Happiness Rank,Score,Member,Since,Zip,Note,Count\n\
                             Norway,1,7.5,true,2015-01-01,0123,,3\n\
                             Denmark,2,7.4,false,2016-02-01,4567,calm,\n";

    const READINGS: &str = "Machine ID,taken_at,temp\n\
                            m1,2026-03-01T10:00:00Z,20.5\n\
                            m2,2026-03-01T10:00:00Z,\n\
                            m1,2026-03-01T11:00:00Z,21.0\n";

    #[test]
    fn a_scaffold_declares_and_loads_its_files() {
        let (scaffold, outputs) = scaffold_and_run(&[
            (
                "data/World Happiness.csv",
                HAPPINESS,
                keyed(&["country"], Rows::One, true),
            ),
            (
                "orders.csv",
                "id,placed\n1,2026-03-01T10:00:00Z\n",
                by_position(),
            ),
        ]);
        for needle in [
            "registry world_happiness",
            "unit Country {\n  country: text  // header \"Country\"\n}",
            "  attr {\n    happiness_rank: int",
            "score: real",
            "member: bool",
            "since: date",
            "zip: text",
            "note: text?",
            "count: int?",
            "`note` is optional: it is empty on 1 row.",
            "taken to list every Country there is",
            "store orders",
            "unit OrdersRow {\n  row: int\n}",
            "placed: instant",
            "keyed by its position in the file",
        ] {
            assert!(
                scaffold.source.contains(needle),
                "{needle}\n{}",
                scaffold.source
            );
        }
        // Every header normalizes to its field, so only the row key binds.
        assert!(
            !scaffold.bindings.contains("happiness_rank"),
            "{}",
            scaffold.bindings
        );
        assert_eq!(outputs.stores["world_happiness"].rows.len(), 2);
        assert_eq!(outputs.stores["orders"].rows.len(), 1);
    }

    #[test]
    fn several_rows_per_key_and_a_compound_key_load() {
        let (bag, outputs) = scaffold_and_run(&[(
            "readings.csv",
            READINGS,
            keyed(&["Machine ID"], Rows::Several, false),
        )]);
        for needle in [
            "unit Machine {\n  machine_id: text  // header \"Machine ID\"\n}",
            "store readings",
            "attr* {",
            "several rows per key",
        ] {
            assert!(bag.source.contains(needle), "{needle}\n{}", bag.source);
        }
        assert_eq!(outputs.stores["readings"].rows.len(), 3);
        // The key's fields come in the order the decision named them.
        let (pair, _) = scaffold_and_run(&[(
            "readings.csv",
            READINGS,
            keyed(&["taken_at", "machine_id"], Rows::One, false),
        )]);
        assert!(
            pair.source
                .contains("unit ReadingsKey {\n  taken_at: instant\n  machine_id: text  //"),
            "{}",
            pair.source
        );
        // `Machine ID` normalizes to its field: the defaults load the file.
        assert!(!pair.needs_bindings, "{}", pair.bindings);
        let (position, _) = scaffold_and_run(&[("readings.csv", READINGS, by_position())]);
        assert!(position.needs_bindings, "{}", position.bindings);
        let (plain, _) =
            scaffold_and_run(&[("a.csv", "x,y\n1,2\n", keyed(&["x"], Rows::One, false))]);
        assert!(!plain.needs_bindings, "{}", plain.bindings);
    }

    // docs/toolkit/08-batch-io.md, "The decisions": every answer the data
    // refutes is refused with its evidence.
    #[test]
    fn answers_the_data_refutes_are_refused() {
        let unit = |name: &str| Decisions {
            unit: Some(name.into()),
            ..keyed(&["taken_at"], Rows::Several, false)
        };
        for (decisions, needle) in [
            (
                keyed(&["machine_id"], Rows::One, false),
                "`machine_id` `m1` is on records 1 and 3, so the key has several rows",
            ),
            (keyed(&["machine_id", "taken_at"], Rows::One, false), ""),
            (
                keyed(&["temp"], Rows::Several, false),
                "`temp` is empty on 1 row (the first is record 2)",
            ),
            (
                keyed(&["nope"], Rows::One, false),
                "has no column `nope`; its columns are",
            ),
            (keyed(&[], Rows::One, false), "the key names no column"),
            (
                Decisions {
                    rows: Rows::Several,
                    ..by_position()
                },
                "each key is one record",
            ),
            (unit("2x"), "`2x` is not a name a unit can have"),
        ] {
            let result = try_scaffold(
                &[("readings.csv", READINGS, decisions)],
                &Options::default(),
            );
            if needle.is_empty() {
                assert!(result.is_ok(), "{result:?}");
                continue;
            }
            let why = result.expect_err(needle);
            assert!(why.contains(needle), "`{needle}` not in: {why}");
        }
        let reals = "x,y\n1.5,a\n2.5,b\n";
        let why = try_scaffold(
            &[("r.csv", reals, keyed(&["x"], Rows::One, false))],
            &Options::default(),
        )
        .expect_err("a real key");
        assert!(why.contains("real numbers, which cannot be a key"), "{why}");
    }

    #[test]
    fn a_profile_says_what_repeats() {
        let profiles = profile(
            &[ScaffoldFile {
                file: "readings.csv",
                bytes: READINGS.as_bytes(),
            }],
            &Options::default(),
        )
        .expect("profiles");
        let text = profiles[0].render();
        for needle in [
            "`readings.csv`: 3 rows",
            "machine_id (header \"Machine ID\")  text",
            "2 values, up to 2 rows each",
            "empty on 1 row; no value repeats",
            "`machine_id` and `taken_at` together: no pair of values repeats",
        ] {
            assert!(text.contains(needle), "{needle}\n{text}");
        }
    }

    #[test]
    fn a_header_the_name_cannot_carry_is_bound() {
        // A repeated header binds by position, a blank or numeric one by
        // header, and two headers that normalize alike each by header.
        let (scaffold, outputs) = scaffold_and_run(&[(
            "wide.csv",
            "row,Output,Output,,2019,a b,A_B\n1,2,3,4,5,6,7\n",
            by_position(),
        )]);
        for needle in [
            "output = { header = \"Output\", position = 2 }",
            "output_2 = { header = \"Output\", position = 3 }",
            "column_4 = \"\"",
            "column_2019 = \"2019\"",
            "a_b = \"a b\"",
            "a_b_2 = \"A_B\"",
            "row_number = { index = true }",
        ] {
            assert!(
                scaffold.bindings.contains(needle),
                "{needle}\n{}",
                scaffold.bindings
            );
        }
        assert_eq!(outputs.stores["wide"].rows.len(), 1);
    }

    // docs/toolkit/08-batch-io.md, "The profile" and "The declaration": a
    // field spelled apart from its header shows the header, in the
    // profile and on its declaration line; one spelled alike does not.
    #[test]
    fn a_field_spelled_apart_from_its_header_shows_it() {
        let csv = "id,urlToImage,Author Name,,2019,Output,Output\n1,a,x,p,1,2,3\n";
        let profiles = profile(
            &[ScaffoldFile {
                file: "articles.csv",
                bytes: csv.as_bytes(),
            }],
            &Options::default(),
        )
        .expect("profiles");
        let text = profiles[0].render();
        let (scaffold, _) =
            scaffold_and_run(&[("articles.csv", csv, keyed(&["id"], Rows::One, false))]);
        for (field, header) in [
            ("urltoimage", Some("urlToImage")),
            ("author_name", Some("Author Name")),
            ("column_4", Some("")),
            ("column_2019", Some("2019")),
            ("output_2", Some("Output")),
            ("id", None),
        ] {
            let note = header.map(|h| format!("header \"{h}\""));
            let row = text
                .lines()
                .find(|l| l.trim_start().starts_with(&format!("{field} ")))
                .unwrap_or_else(|| panic!("{field}\n{text}"));
            let line = scaffold
                .source
                .lines()
                .find(|l| l.trim_start().starts_with(&format!("{field}:")))
                .unwrap_or_else(|| panic!("{field}\n{}", scaffold.source));
            match note {
                Some(note) => {
                    assert!(row.contains(&format!("({note})")), "{row}");
                    assert!(line.ends_with(&format!("// {note}")), "{line}");
                }
                None => {
                    assert!(!row.contains("header"), "{row}");
                    assert!(!line.contains("//"), "{line}");
                }
            }
        }
    }

    #[test]
    fn a_file_read_with_another_delimiter_is_bound_with_it() {
        // A `,` inside a cell is a decimal comma here, not a delimiter: the
        // column is text, and the bindings say how the file was read.
        for delimiter in *b";\t" {
            let d = char::from(delimiter);
            let file = format!("site{d}price{d}level\nA{d}1,5{d}3\nB{d}2,0{d}4\n");
            let options = Options {
                delimiter,
                ..Options::default()
            };
            let (scaffold, outputs) = scaffold_and_run_with(
                &[("prices.csv", &file, keyed(&["site"], Rows::One, false))],
                &options,
            );
            assert!(scaffold.bindings.contains("[load.options]\ndelimiter = "));
            assert!(scaffold.needs_bindings);
            for needle in ["price: text", "level: int"] {
                assert!(
                    scaffold.source.contains(needle),
                    "{needle}\n{}",
                    scaffold.source
                );
            }
            assert_eq!(outputs.stores["prices"].rows.len(), 2);
        }
    }
}
