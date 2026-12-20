//! Store declarations and their bindings from CSV files
//! (`docs/toolkit/08-batch-io.md`, "Scaffolding a program").
//!
//! [`scaffold`] reads each file's header and cells and writes a store for
//! it: one field per column, named by [`header_name`], typed by the first
//! type whose grammar reads every present cell, optional when a cell is
//! missing, and keyed by the record's position.  The loader binds a field
//! to the header that normalizes to its name, so a field needs a binding
//! only when its header cannot name it.  Nothing here reads a filesystem.

use std::collections::BTreeSet;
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
}

/// One file to scaffold: the name its `load` entry writes, and its bytes.
pub struct ScaffoldFile<'a> {
    pub file: &'a str,
    pub bytes: &'a [u8],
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

/// Declarations and bindings for `files`, read under `options`.
pub fn scaffold(files: &[ScaffoldFile<'_>], options: &Options) -> Result<Scaffold, String> {
    let mut source = String::new();
    let mut bindings = String::new();
    // The files were read with this delimiter, so the run must be too.
    if options.delimiter != Options::default().delimiter {
        let _ = writeln!(
            bindings,
            "[options]\ndelimiter = {}\n",
            quoted(&char::from(options.delimiter).to_string())
        );
    }
    let mut stores = BTreeSet::new();
    for file in files {
        let table = read(file, options)?;
        let store = fresh(
            &mut stores,
            identifier(&header_name(stem(file.file)), "table", "table"),
        );
        let unit = unit_name(&store);
        let columns = plan_columns(&table.headers);
        let key = ["row", "row_number", "record"]
            .into_iter()
            .find(|k| columns.iter().all(|c| c.field != *k))
            .unwrap_or("row_index");

        let rows = table.records.len();
        let _ = writeln!(
            source,
            "// From `{}`: {rows} row{}.  Each row is an entity, keyed by its \
             position in the file.",
            file.file,
            if rows == 1 { "" } else { "s" }
        );
        let mut distinct = Vec::new();
        let mut fields = Vec::new();
        for (i, column) in columns.iter().enumerate() {
            let cells: Vec<&str> = table
                .records
                .iter()
                .map(|r| r[i].as_str())
                .filter(|c| !options.missing.iter().any(|m| m == c))
                .collect();
            let optional = cells.len() < rows;
            let ty = infer(&cells);
            // A `real` cannot be a key, and a `bool` holds at most two.
            if !optional && !matches!(ty, "real" | "bool") && rows > 1 && unique(&cells) {
                distinct.push(column.field.as_str());
            }
            fields.push(format!(
                "    {}: {ty}{}",
                column.field,
                if optional { "?" } else { "" }
            ));
        }
        if !distinct.is_empty() {
            let _ = writeln!(
                source,
                "// A value on every row and none repeated, so one may be the \
                 key instead: {}.",
                distinct.join(", ")
            );
        }
        let _ = writeln!(source, "unit {unit} {{\n  {key}: int\n}}\n");
        let _ = writeln!(source, "store {store} {{\n  unit {{ {unit} }}");
        if fields.is_empty() {
            let _ = writeln!(source, "}}\n");
        } else {
            let _ = writeln!(source, "  attr {{\n{}\n  }}\n}}\n", fields.join("\n"));
        }

        let _ = writeln!(
            bindings,
            "[[load]]\nstore = {}\nfile = {}\n\n[load.columns]\n{key} = {{ index = true }}",
            quoted(&store),
            quoted(file.file)
        );
        for column in &columns {
            match &column.binding {
                Binding::None => {}
                Binding::Header(h) => {
                    let _ = writeln!(bindings, "{} = {}", column.field, quoted(h));
                }
                Binding::Position(at, h) => {
                    let _ = writeln!(
                        bindings,
                        "{} = {{ header = {}, position = {at} }}",
                        column.field,
                        quoted(h)
                    );
                }
            }
        }
        bindings.push('\n');
    }
    Ok(Scaffold {
        source: source.trim_end().to_string() + "\n",
        bindings: bindings.trim_end().to_string() + "\n",
    })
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

fn unique(cells: &[&str]) -> bool {
    let mut seen = BTreeSet::new();
    cells.iter().all(|c| seen.insert(*c))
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

/// The unit of a store's rows: `passengers` gives `PassengersRow`.
fn unit_name(store: &str) -> String {
    let mut out = String::new();
    for part in store.split('_').filter(|p| !p.is_empty()) {
        let mut chars = part.chars();
        if let Some(first) = chars.next() {
            out.extend(first.to_uppercase());
            out.push_str(chars.as_str());
        }
    }
    out.push_str("Row");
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

    /// Scaffold `files`, then resolve the program and load the files with
    /// the bindings it wrote: a scaffold is only as good as its run.
    fn scaffold_and_run(files: &[(&str, &str)]) -> (Scaffold, super::super::Outputs) {
        scaffold_and_run_with(files, &Options::default())
    }

    fn scaffold_and_run_with(
        files: &[(&str, &str)],
        options: &Options,
    ) -> (Scaffold, super::super::Outputs) {
        let inputs: Vec<ScaffoldFile<'_>> = files
            .iter()
            .map(|(file, text)| ScaffoldFile {
                file,
                bytes: text.as_bytes(),
            })
            .collect();
        let scaffold = scaffold(&inputs, options).expect("scaffolds");
        let tokens = mensura_syntax::tokenize(&scaffold.source).expect("should lex");
        let ast =
            mensura_syntax::parse(&tokens).unwrap_or_else(|e| panic!("{e:?}\n{}", scaffold.source));
        let program =
            mensura_types::resolve(&ast).unwrap_or_else(|e| panic!("{e:?}\n{}", scaffold.source));
        let bindings = Bindings::from_toml(&scaffold.bindings)
            .unwrap_or_else(|e| panic!("{e}\n{}", scaffold.bindings));
        let bytes = files
            .iter()
            .map(|(file, text)| (file.to_string(), text.as_bytes().to_vec()))
            .collect();
        let outputs = batch(&program, &bindings, &bytes, OnDrop::Stop)
            .unwrap_or_else(|e| panic!("{e:?}\n{}\n{}", scaffold.source, scaffold.bindings));
        (scaffold, outputs)
    }

    #[test]
    fn a_scaffold_declares_and_loads_its_files() {
        let (scaffold, outputs) = scaffold_and_run(&[
            (
                "data/World Happiness.csv",
                "Country,Happiness Rank,Score,Member,Since,Zip,Note,Count\n\
                 Norway,1,7.5,true,2015-01-01,0123,,3\n\
                 Denmark,2,7.4,false,2016-02-01,4567,calm,\n",
            ),
            ("orders.csv", "id,placed\n1,2026-03-01T10:00:00Z\n"),
        ]);
        for needle in [
            "store world_happiness",
            "unit WorldHappinessRow",
            "happiness_rank: int",
            "score: real",
            "member: bool",
            "since: date",
            "zip: text",
            "note: text?",
            "count: int?",
            "placed: instant",
            "one may be the key instead: country, happiness_rank",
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
    fn a_header_the_name_cannot_carry_is_bound() {
        // A repeated header binds by position, a blank or numeric one by
        // header, and two headers that normalize alike each by header.
        let (scaffold, outputs) = scaffold_and_run(&[(
            "wide.csv",
            "row,Output,Output,,2019,a b,A_B\n1,2,3,4,5,6,7\n",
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

    #[test]
    fn a_file_read_with_another_delimiter_is_bound_with_it() {
        // A `,` inside a cell is a decimal comma here, not a delimiter: the
        // column is text, and the bindings say how the file was read.
        for delimiter in [b';', b'\t'] {
            let d = char::from(delimiter);
            let file = format!("site{d}price{d}level\nA{d}1,5{d}3\nB{d}2,0{d}4\n");
            let options = Options {
                delimiter,
                ..Options::default()
            };
            let (scaffold, outputs) = scaffold_and_run_with(&[("prices.csv", &file)], &options);
            assert!(scaffold.bindings.starts_with("[options]\ndelimiter = "));
            for needle in ["price: text", "level: int"] {
                assert!(
                    scaffold.source.contains(needle),
                    "{needle}\n{}",
                    scaffold.source
                );
            }
            assert_eq!(outputs.stores["prices"].rows.len(), 2);
        }
        let (plain, _) = scaffold_and_run(&[("a.csv", "x\n1\n")]);
        assert!(!plain.bindings.contains("[options]"), "{}", plain.bindings);
    }
}
