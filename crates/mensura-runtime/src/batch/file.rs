//! The bindings file: [`Bindings`] written as TOML (ADR 0058 decision 2).
//!
//! Read strictly: an unknown key is an error, since a misspelled option
//! must not load as its default.

use std::collections::BTreeMap;

use toml::{Table, Value};

use super::{Bindings, ColumnBinding, FloorBinding, Load, Options, Source};

impl Bindings {
    /// Read a bindings file.  Whether it fits a program is checked by
    /// [`super::batch`], which knows the program.
    pub fn from_toml(text: &str) -> Result<Bindings, String> {
        let root: Table = text.parse().map_err(|e: toml::de::Error| e.to_string())?;
        known(&root, "the bindings", &["options", "load", "floor"])?;
        let defaults = match root.get("options") {
            Some(value) => options(value, "`options`", &Options::default())?,
            None => Options::default(),
        };
        let loads = entries(&root, "load")?
            .iter()
            .map(|entry| load(entry, &defaults))
            .collect::<Result<_, _>>()?;
        let floors = entries(&root, "floor")?
            .iter()
            .map(floor)
            .collect::<Result<_, _>>()?;
        Ok(Bindings { loads, floors })
    }
}

/// Reject a key outside `allowed`.
fn known(table: &Table, what: &str, allowed: &[&str]) -> Result<(), String> {
    match table.keys().find(|k| !allowed.contains(&k.as_str())) {
        Some(key) => Err(format!(
            "{what}: unknown key `{key}`; expected one of {}",
            allowed.join(", ")
        )),
        None => Ok(()),
    }
}

/// The tables of an array of tables, `[[name]]`.
fn entries<'a>(root: &'a Table, name: &str) -> Result<Vec<&'a Table>, String> {
    let wrong = || format!("`{name}` is written as `[[{name}]]` entries");
    match root.get(name) {
        None => Ok(Vec::new()),
        Some(Value::Array(items)) => items
            .iter()
            .map(|item| item.as_table().ok_or_else(wrong))
            .collect(),
        Some(_) => Err(wrong()),
    }
}

fn text(table: &Table, key: &str, what: &str) -> Result<String, String> {
    match table.get(key) {
        Some(Value::String(s)) => Ok(s.clone()),
        Some(_) => Err(format!("{what}: `{key}` is a string")),
        None => Err(format!("{what}: `{key}` is required")),
    }
}

fn texts(value: &Value, what: &str) -> Result<Vec<String>, String> {
    let wrong = || format!("{what}: `missing` is a list of strings");
    value
        .as_array()
        .ok_or_else(wrong)?
        .iter()
        .map(|v| v.as_str().map(str::to_string).ok_or_else(wrong))
        .collect()
}

fn options(value: &Value, what: &str, base: &Options) -> Result<Options, String> {
    let table = value
        .as_table()
        .ok_or_else(|| format!("{what} is a table"))?;
    known(
        table,
        what,
        &["delimiter", "missing", "trim", "skip_lines", "has_header"],
    )?;
    let mut options = base.clone();
    if let Some(value) = table.get("delimiter") {
        options.delimiter = match value.as_str().map(str::as_bytes) {
            Some([byte]) => *byte,
            _ => return Err(format!("{what}: `delimiter` is one ASCII character")),
        };
    }
    if let Some(value) = table.get("missing") {
        options.missing = texts(value, what)?;
    }
    if let Some(value) = table.get("trim") {
        options.trim = value
            .as_bool()
            .ok_or_else(|| format!("{what}: `trim` is `true` or `false`"))?;
    }
    if let Some(value) = table.get("skip_lines") {
        options.skip_lines = value
            .as_integer()
            .and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| format!("{what}: `skip_lines` is a whole number of lines"))?;
    }
    if let Some(value) = table.get("has_header") {
        options.has_header = value
            .as_bool()
            .ok_or_else(|| format!("{what}: `has_header` is `true` or `false`"))?;
    }
    Ok(options)
}

fn load(table: &Table, defaults: &Options) -> Result<Load, String> {
    known(
        table,
        "a `load` entry",
        &["store", "file", "options", "collapse", "columns"],
    )?;
    let store = text(table, "store", "a `load` entry")?;
    let what = format!("the `load` entry of `{store}`");
    let file = text(table, "file", &what)?;
    let options = match table.get("options") {
        Some(value) => options(value, &format!("{what}, `options`"), defaults)?,
        None => defaults.clone(),
    };
    let collapse = match table.get("collapse") {
        Some(value) => value
            .as_bool()
            .ok_or_else(|| format!("{what}: `collapse` is `true` or `false`"))?,
        None => false,
    };
    let mut columns = BTreeMap::new();
    if let Some(value) = table.get("columns") {
        let table = value
            .as_table()
            .ok_or_else(|| format!("{what}: `columns` is a table"))?;
        for (name, value) in table {
            let what = format!("{what}, column `{name}`");
            columns.insert(name.clone(), column(name, value, &what)?);
        }
    }
    Ok(Load {
        store,
        file,
        options,
        collapse,
        columns,
    })
}

/// A column is bound by a header name, or by a table of its options.
fn column(name: &str, value: &Value, what: &str) -> Result<ColumnBinding, String> {
    let table = match value {
        Value::String(header) => {
            return Ok(ColumnBinding {
                source: Source::Header(header.clone()),
                template: None,
                missing: None,
                unit: None,
            });
        }
        Value::Table(table) => table,
        _ => return Err(format!("{what} is a header name or a table")),
    };
    known(
        table,
        what,
        &["header", "template", "missing", "unit", "index", "position"],
    )?;
    let optional = |key: &str| match table.get(key) {
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(format!("{what}: `{key}` is a string")),
        None => Ok(None),
    };
    let header = optional("header")?;
    let template = optional("template")?;
    let unit = optional("unit")?;
    let missing = match table.get("missing") {
        Some(value) => Some(texts(value, what)?),
        None => None,
    };
    let position = match table.get("position") {
        Some(value) => Some(
            value
                .as_integer()
                .and_then(|n| usize::try_from(n).ok())
                .filter(|&n| n >= 1)
                .ok_or_else(|| format!("{what}: `position` counts columns from 1"))?,
        ),
        None => None,
    };
    let source = match (table.get("index"), position) {
        // A column the header cannot name (ADR 0070 decision 3).
        (None | Some(Value::Boolean(false)), Some(at)) => Source::Position { at, header },
        // With no `header`, the field reads the header of its own name.
        (None | Some(Value::Boolean(false)), None) => {
            Source::Header(header.unwrap_or(name.to_string()))
        }
        (Some(Value::Boolean(true)), _) => {
            if table.len() > 1 {
                return Err(format!("{what}: `index` takes no other option"));
            }
            Source::Index
        }
        (Some(_), _) => return Err(format!("{what}: `index` is `true` or `false`")),
    };
    Ok(ColumnBinding {
        source,
        template,
        missing,
        unit,
    })
}

fn floor(table: &&Table) -> Result<FloorBinding, String> {
    known(table, "a `floor` entry", &["store", "column", "point"])?;
    let store = text(table, "store", "a `floor` entry")?;
    let what = format!("the `floor` entry of `{store}`");
    let point = match table.get("point") {
        Some(Value::String(s)) => s.clone(),
        Some(Value::Integer(n)) => n.to_string(),
        Some(_) => return Err(format!("{what}: `point` is a string or an integer")),
        None => return Err(format!("{what}: `point` is required")),
    };
    Ok(FloorBinding {
        column: text(table, "column", &what)?,
        store,
        point,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    // What a bindings file means is tested with the loader, in `batch.rs`.
    #[test]
    fn a_malformed_bindings_file_is_rejected() {
        const LOAD: &str = "[[load]]\nstore = \"s\"\nfile = \"s.csv\"\n";
        // (case, text, what the error names)
        let table: &[(&str, String, &[&str])] = &[
            ("not TOML", "load = [".into(), &[]),
            ("an unknown section", "[loads]\n".into(), &["`loads`"]),
            (
                "a load without a file",
                "[[load]]\nstore = \"s\"\n".into(),
                &["`s`", "`file`", "required"],
            ),
            (
                "a load without a store",
                "[[load]]\nfile = \"s.csv\"\n".into(),
                &["`store`", "required"],
            ),
            (
                "a load written as a table",
                "[load]\nstore = \"s\"\n".into(),
                &["`[[load]]`"],
            ),
            (
                "an unknown load key",
                format!("{LOAD}header = true\n"),
                &["`load` entry", "unknown key `header`"],
            ),
            (
                "a delimiter of two characters",
                "[options]\ndelimiter = \"ab\"\n".into(),
                &["`delimiter`", "one"],
            ),
            (
                "a missing spelling that is no list",
                "[options]\nmissing = \"NA\"\n".into(),
                &["`missing`", "list"],
            ),
            (
                "a trim that is no boolean",
                "[options]\ntrim = \"no\"\n".into(),
                &["`trim`"],
            ),
            (
                "an unknown option",
                "[options]\nquote = \"'\"\n".into(),
                &["unknown key `quote`"],
            ),
            (
                "an unknown column option",
                format!("{LOAD}[load.columns]\na = {{ format = \"x\" }}\n"),
                &["column `a`", "unknown key `format`"],
            ),
            (
                "an index with another option",
                format!("{LOAD}[load.columns]\na = {{ index = true, header = \"A\" }}\n"),
                &["column `a`", "`index`", "no other option"],
            ),
            (
                "a negative skip",
                "[options]\nskip_lines = -1\n".into(),
                &["`skip_lines`"],
            ),
            (
                "a has_header that is no boolean",
                format!("{LOAD}[load.options]\nhas_header = \"no\"\n"),
                &["`has_header`"],
            ),
            (
                "a position of zero",
                format!("{LOAD}[load.columns]\na = {{ position = 0 }}\n"),
                &["column `a`", "`position`", "from 1"],
            ),
            (
                "an index with a position",
                format!("{LOAD}[load.columns]\na = {{ index = true, position = 2 }}\n"),
                &["column `a`", "`index`", "no other option"],
            ),
            (
                "a floor without a point",
                "[[floor]]\nstore = \"s\"\ncolumn = \"at\"\n".into(),
                &["`s`", "`point`", "required"],
            ),
        ];
        for (case, text, needles) in table {
            let error = Bindings::from_toml(text)
                .err()
                .unwrap_or_else(|| panic!("{case}: should be rejected"));
            for needle in *needles {
                assert!(error.contains(needle), "{case}: {error}");
            }
        }
    }
}
