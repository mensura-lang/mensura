//! The tools, as plain functions: arguments in, a text summary for the
//! model and the same result as JSON out (`docs/toolkit/09-mcp.md`,
//! "Tools").  The protocol layer only maps them.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::mpsc;
use std::time::Duration;

use mensura_runtime::batch::{
    self, Bindings, Decisions, Export, Key, Load, OnDrop, Rows, ScaffoldFile, batch,
};
use mensura_syntax::diagnostic;
use mensura_types::facts::{self, Analysis, TableFacts};
use serde_json::{Value, json};

use crate::docs;

/// A tool's result: text for the model, and the same as structured data.
#[derive(Debug)]
pub struct Output {
    pub text: String,
    pub data: Value,
}

/// A tool's failure to run at all, as opposed to a program that does not
/// check: a missing argument, an unreadable file, an unknown page.
#[derive(Debug)]
pub struct Refusal(pub String);

/// A program, given as a file to read or as its text.
pub struct Program {
    /// How diagnostics name it: the path, or `<source>`.
    pub label: String,
    pub src: String,
}

impl Program {
    /// Exactly one of `path` and `source`.
    pub fn from_args(path: Option<String>, source: Option<String>) -> Result<Program, Refusal> {
        match (path, source) {
            (Some(path), None) => std::fs::read_to_string(&path)
                .map(|src| Program {
                    label: path.clone(),
                    src,
                })
                .map_err(|e| Refusal(format!("cannot read `{path}`: {e}"))),
            (None, Some(src)) => Ok(Program {
                label: "<source>".into(),
                src,
            }),
            _ => Err(Refusal(
                "give the program as exactly one of `path` (a file to read) or `source` \
                 (its text)"
                    .into(),
            )),
        }
    }
}

/// The diagnostics as `mensura check` prints them.
fn rendered(program: &Program, analysis: &Analysis) -> String {
    let path = Path::new(&program.label);
    let mut out = String::new();
    for d in &analysis.diagnostics {
        out.push_str(&diagnostic::render(path, &program.src, &d.message, d.span));
        out.push('\n');
        for n in &d.notes {
            out.push_str(&diagnostic::render_note(
                path,
                &program.src,
                &n.message,
                n.span,
            ));
            out.push('\n');
        }
    }
    out
}

/// `check`: typecheck a program.
pub fn check(program: &Program) -> Output {
    let analysis = facts::analyze(&program.src);
    let text = if analysis.ok() {
        "The program checks.".to_string()
    } else {
        let n = analysis.diagnostics.len();
        let errors = if n == 1 { "error" } else { "errors" };
        format!("{n} {errors}:\n\n{}", rendered(program, &analysis))
    };
    let data = json!({
        "version": facts::VERSION,
        "ok": analysis.ok(),
        "diagnostics": facts::diagnostics_json(&program.src, &analysis.diagnostics),
        "rendered": rendered(program, &analysis),
    });
    Output { text, data }
}

/// `describe`: the facts of every table, or of the named ones, as far as
/// the checker got.
pub fn describe(program: &Program, names: &[String], stages: bool) -> Result<Output, Refusal> {
    let analysis = facts::analyze(&program.src);
    let tables: Vec<&TableFacts> = if names.is_empty() {
        analysis.tables.iter().collect()
    } else {
        names
            .iter()
            .map(|n| {
                analysis.table(n).ok_or_else(|| {
                    let known: Vec<&str> =
                        analysis.tables.iter().map(|t| t.name.as_str()).collect();
                    Refusal(format!(
                        "no table `{n}`; the program's tables are {}",
                        known.join(", ")
                    ))
                })
            })
            .collect::<Result<_, _>>()?
    };
    let mut text = facts::render_text(&program.src, &tables, stages);
    if !analysis.ok() {
        text = format!(
            "The program does not check; its tables as far as the checker got:\n\n{text}\n{}",
            rendered(program, &analysis)
        );
    }
    let data = json!({
        "version": facts::VERSION,
        "ok": analysis.ok(),
        "diagnostics": facts::diagnostics_json(&program.src, &analysis.diagnostics),
        "tables": facts::tables_json(&program.src, &tables, stages),
    });
    Ok(Output { text, data })
}

/// `inspect`: the facts at a position (1-based line and column) or of a
/// name (a declaration, `table.column`, or `module.member`).
pub fn inspect(
    program: &Program,
    at: Option<(usize, usize)>,
    name: Option<String>,
) -> Result<Output, Refusal> {
    let analysis = facts::analyze(&program.src);
    let target = match (at, name) {
        (Some((line, column)), None) => {
            facts::Target::Offset(facts::offset_of(&program.src, line, column).ok_or_else(
                || Refusal(format!("the program has no line {line}, column {column}")),
            )?)
        }
        (None, Some(name)) => facts::Target::Name(name),
        _ => {
            return Err(Refusal(
                "give exactly one of a `line` and `column`, or a `name`".into(),
            ));
        }
    };
    let found = facts::inspect(&analysis, &program.src, &target).map_err(Refusal)?;
    let mut data = found.data;
    data["version"] = json!(facts::VERSION);
    data["ok"] = json!(analysis.ok());
    Ok(Output {
        text: found.text,
        data,
    })
}

/// A CSV table given to `run` or `scaffold`: a file to read, or its text.
pub enum Csv {
    Path(String),
    Text(String),
}

impl Csv {
    fn bytes(self, name: &str) -> Result<Vec<u8>, Refusal> {
        match self {
            Csv::Path(path) => std::fs::read(&path)
                .map_err(|e| Refusal(format!("`{name}`: cannot read `{path}`: {e}"))),
            Csv::Text(text) => Ok(text.into_bytes()),
        }
    }
}

/// What `run` is given besides the program.
pub struct RunArgs {
    /// By store or registry name.
    pub tables: BTreeMap<String, Csv>,
    /// A bindings file's text, as `scaffold` writes it; by default every
    /// field reads the header of its name.
    pub bindings: Option<String>,
    /// The views to return; every view by default.
    pub views: Option<Vec<String>>,
    pub max_rows: usize,
    pub timeout: Duration,
}

/// `run`: the program over small tables, in memory.  Its views come back
/// as CSV text, cut at `max_rows` each.
pub fn run(program: &Program, args: RunArgs) -> Result<Output, Refusal> {
    let analysis = facts::analyze(&program.src);
    let Some(resolved) = analysis.program.clone() else {
        return Ok(Output {
            text: format!(
                "The program does not check, so it was not run:\n\n{}",
                rendered(program, &analysis)
            ),
            data: json!({
                "version": facts::VERSION,
                "ok": false,
                "diagnostics": facts::diagnostics_json(&program.src, &analysis.diagnostics),
            }),
        });
    };
    let stores: Vec<&str> = resolved.schemas.iter().map(|s| s.store.as_str()).collect();
    let views: Vec<&str> = resolved.views.iter().map(|v| v.name.as_str()).collect();
    for name in args.tables.keys() {
        if !stores.contains(&name.as_str()) {
            return Err(Refusal(format!(
                "`tables` names `{name}`, which is not a store or registry; the program's are {}",
                stores.join(", ")
            )));
        }
    }
    let wanted: Vec<String> = match args.views {
        Some(wanted) => {
            if let Some(v) = wanted.iter().find(|v| !views.contains(&v.as_str())) {
                return Err(Refusal(format!(
                    "no view `{v}`; the program's views are {}",
                    views.join(", ")
                )));
            }
            wanted
        }
        None => views.iter().map(|v| v.to_string()).collect(),
    };

    // Every store reads the rows given for it, under the file name its
    // load entry is rebound to, as `mensura run --bind` rebinds one.
    let mut bindings = match &args.bindings {
        Some(text) => Bindings::from_toml(text).map_err(|e| Refusal(format!("`bindings`: {e}")))?,
        None => Bindings::default_for(&resolved),
    };
    for store in args.tables.keys() {
        if !bindings.loads.iter().any(|l| &l.store == store) {
            bindings.loads.push(Load {
                store: store.clone(),
                file: String::new(),
                options: Default::default(),
                collapse: false,
                columns: BTreeMap::new(),
            });
        }
    }
    let missing: Vec<&str> = bindings
        .loads
        .iter()
        .map(|l| l.store.as_str())
        .filter(|s| !args.tables.contains_key(*s))
        .collect();
    if !missing.is_empty() {
        return Err(Refusal(format!(
            "`tables` gives no rows for {}; give each a CSV with a header row, which may have \
             no other rows",
            missing
                .iter()
                .map(|s| format!("`{s}`"))
                .collect::<Vec<_>>()
                .join(", ")
        )));
    }
    for load in &mut bindings.loads {
        load.file = format!("{}.csv", load.store);
    }
    let mut files = BTreeMap::new();
    for (store, csv) in args.tables {
        files.insert(format!("{store}.csv"), csv.bytes(&store)?);
    }

    // `batch` cannot be interrupted: past the time limit, stop waiting and
    // let the worker finish on its own.
    let (tx, rx) = mpsc::channel();
    std::thread::spawn(move || {
        let _ = tx.send(batch(&resolved, &bindings, &files, OnDrop::KeepGoing));
    });
    let outputs = match rx.recv_timeout(args.timeout) {
        Ok(Ok(outputs)) => outputs,
        Ok(Err(errors)) => {
            let text = errors
                .iter()
                .map(|e| match &e.store {
                    Some(s) => format!("- `{s}`: {}", e.message),
                    None => format!("- {}", e.message),
                })
                .collect::<Vec<_>>()
                .join("\n");
            return Ok(Output {
                text: format!("The run stopped before evaluating any view:\n{text}"),
                data: json!({
                    "version": facts::VERSION,
                    "ok": false,
                    "errors": errors
                        .iter()
                        .map(|e| json!({ "table": e.store, "message": e.message }))
                        .collect::<Vec<_>>(),
                }),
            });
        }
        Err(_) => {
            return Err(Refusal(format!(
                "the run took longer than {} s and was abandoned; give it fewer rows",
                args.timeout.as_secs()
            )));
        }
    };

    let mut text = Vec::new();
    let mut data = serde_json::Map::new();
    for name in &wanted {
        let Some(export) = outputs.views.get(name) else {
            continue;
        };
        let n = export.rows.len();
        let cut = n > args.max_rows;
        let shown = Export {
            headers: export.headers.clone(),
            rows: export.rows[..n.min(args.max_rows)].to_vec(),
        };
        let csv = String::from_utf8_lossy(&shown.csv()).into_owned();
        let rows = if n == 1 { "row" } else { "rows" };
        let head = if cut {
            format!("view `{name}`, {n} {rows}, the first {}:", args.max_rows)
        } else {
            format!("view `{name}`, {n} {rows}:")
        };
        text.push(format!("{head}\n{csv}"));
        data.insert(
            name.clone(),
            json!({ "rows": n, "truncated": cut, "csv": csv }),
        );
    }
    if !outputs.dropped.is_empty() {
        let lines: Vec<String> = outputs.dropped.iter().map(|d| format!("- {d}")).collect();
        text.push(format!(
            "Outputs left out, as a value could not be computed:\n{}",
            lines.join("\n")
        ));
    }
    Ok(Output {
        text: text.join("\n"),
        data: json!({
            "version": facts::VERSION,
            "ok": true,
            "views": data,
            "dropped": outputs
                .dropped
                .iter()
                .map(|d| json!({
                    "view": d.view,
                    "key": d.key.as_ref().map(|k| k.iter().map(|(c, v)| (c.clone(), json!(v))).collect::<serde_json::Map<_, _>>()),
                    "reason": d.reason,
                }))
                .collect::<Vec<_>>(),
        }),
    })
}

/// One table given to `scaffold`: its rows, and what it means, which its
/// data cannot say.
pub struct ScaffoldTable {
    pub csv: Csv,
    pub key: Option<Vec<String>>,
    pub by_position: bool,
    pub rows: Option<Rows>,
    pub complete: Option<bool>,
    pub unit: Option<String>,
}

impl ScaffoldTable {
    fn decided(&self) -> bool {
        self.key.is_some()
            || self.by_position
            || self.rows.is_some()
            || self.complete.is_some()
            || self.unit.is_some()
    }
}

const DECISIONS: &str = "\
A file cannot say what it means.  Call `scaffold` again with, for each \
table: `key`, the columns that identify the entity a row is about (or \
`by_position: true` when each record is an entity, as in a log); `rows`, \
\"one\" or \"several\" rows per key; and `complete`, true when the file \
lists every entity there is.  The key is the columns that identify what a \
row is about, all of them and only them.  A position key makes every row a \
new entity, so a duplicated or conflicting row is never caught; a key \
missing a column rejects rows that are fine; a key with a column that does \
not identify splits a conflict into two entities, so it is never caught \
either.";

/// `scaffold`: without the decisions, what each table holds; with them,
/// its store declaration and the bindings that load it.
pub fn scaffold(tables: BTreeMap<String, ScaffoldTable>) -> Result<Output, Refusal> {
    if tables.is_empty() {
        return Err(Refusal("give at least one table in `tables`".into()));
    }
    let decided = tables.values().any(ScaffoldTable::decided);
    let mut contents = Vec::new();
    let mut decisions = Vec::new();
    let mut missing = Vec::new();
    for (file, table) in tables {
        if decided {
            let key = match (table.key, table.by_position) {
                (Some(_), true) => {
                    return Err(Refusal(format!(
                        "`{file}`: give `key` or `by_position`, not both"
                    )));
                }
                (Some(columns), false) => Some(Key::Columns(columns)),
                (None, true) => Some(Key::Position),
                (None, false) => None,
            };
            match (key, table.rows, table.complete) {
                (Some(key), Some(rows), Some(complete)) => decisions.push(Decisions {
                    key,
                    rows,
                    complete,
                    unit: table.unit,
                }),
                (key, rows, complete) => {
                    let lacks: Vec<&str> = [
                        key.is_none().then_some("`key` or `by_position`"),
                        rows.is_none().then_some("`rows`"),
                        complete.is_none().then_some("`complete`"),
                    ]
                    .into_iter()
                    .flatten()
                    .collect();
                    missing.push(format!("`{file}` lacks {}", lacks.join(", ")));
                }
            }
        }
        let bytes = table.csv.bytes(&file)?;
        contents.push((file, bytes));
    }
    if !missing.is_empty() {
        return Err(Refusal(format!(
            "every table needs its decisions: {}",
            missing.join("; ")
        )));
    }
    let files: Vec<ScaffoldFile<'_>> = contents
        .iter()
        .map(|(file, bytes)| ScaffoldFile { file, bytes })
        .collect();
    if !decided {
        let profiles = batch::profile(&files, &Default::default()).map_err(Refusal)?;
        let text = profiles
            .iter()
            .map(|p| p.render())
            .collect::<Vec<_>>()
            .join("\n");
        return Ok(Output {
            text: format!("{text}\n{DECISIONS}"),
            data: json!({
                "decided": false,
                "profiles": profiles.iter().map(|p| json!({
                    "file": p.file,
                    "rows": p.rows,
                    "columns": p.columns.iter().map(|c| json!({
                        "field": c.field,
                        "header": c.header,
                        "type": c.ty,
                        "empty": c.empty,
                        "values": c.values,
                        "most_rows_per_value": c.most,
                    })).collect::<Vec<_>>(),
                    "unique_pairs": p.pairs,
                })).collect::<Vec<_>>(),
            }),
        });
    }
    let decided: Vec<(ScaffoldFile<'_>, Decisions)> = files.into_iter().zip(decisions).collect();
    let out = batch::scaffold(&decided, &Default::default()).map_err(Refusal)?;
    let bindings = if out.needs_bindings {
        format!(
            "\nThe bindings, for `run`'s `bindings` argument:\n\n{}",
            out.bindings
        )
    } else {
        "\nNo bindings are needed: `run` reads each field from the column whose \
         header names it."
            .to_string()
    };
    Ok(Output {
        text: format!("{}{bindings}", out.source),
        data: json!({
            "decided": true,
            "source": out.source,
            "bindings": out.needs_bindings.then_some(out.bindings),
        }),
    })
}

/// `docs_search`: the sections that match a query.
pub fn docs_search(query: &str) -> Output {
    let hits = docs::search(query, 10);
    let text = if hits.is_empty() {
        format!("No section of the book matches `{query}`.")
    } else {
        hits.iter()
            .map(|h| {
                let lines: String = h
                    .lines
                    .iter()
                    .map(|l| format!("\n    {}", l.trim()))
                    .collect();
                format!(
                    "{} #{} ({}: {}){lines}",
                    h.path, h.anchor, h.title, h.heading
                )
            })
            .collect::<Vec<_>>()
            .join("\n")
    };
    let data = json!({
        "version": facts::VERSION,
        "hits": hits.iter().map(|h| json!({
            "path": h.path,
            "title": h.title,
            "section": h.heading,
            "anchor": h.anchor,
            "lines": h.lines,
        })).collect::<Vec<_>>(),
    });
    Output { text, data }
}

/// `docs_read`: a page, or one section of it.
pub fn docs_read(path: &str, section: Option<&str>) -> Result<Output, Refusal> {
    let text = docs::read(path, section).ok_or_else(|| match docs::page(path) {
        None => Refusal(format!(
            "no page `{path}`; `{}` lists every form of the language, with links to its pages",
            docs::REFERENCE
        )),
        Some(page) => {
            let anchors: Vec<String> = docs::sections(page).into_iter().map(|s| s.anchor).collect();
            Refusal(format!(
                "`{path}` has no section `{}`; its sections are {}",
                section.unwrap_or_default(),
                anchors.join(", ")
            ))
        }
    })?;
    Ok(Output {
        text: text.to_string(),
        data: json!({ "version": facts::VERSION, "path": path, "text": text }),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source(src: &str) -> Program {
        Program::from_args(None, Some(src.into())).expect("a source")
    }

    const PROGRAM: &str = "unit M { id: int }\n\
                           store s { unit { M } attr* { x: real } }\n\
                           view v { s |> map_bags |_, b| (.n = #b) }\n";

    #[test]
    fn check_reports_diagnostics_with_positions() {
        let out = check(&source(PROGRAM));
        assert_eq!(out.data["ok"], false);
        assert_eq!(out.data["diagnostics"][0]["line"], 3);
        assert!(out.text.contains("needs completeness"), "{}", out.text);
        assert!(out.text.contains("receives this table"), "{}", out.text);
        let fixed = PROGRAM.replace("s |>", "s |> assume { complete } |>");
        assert_eq!(check(&source(&fixed)).data["ok"], true);
    }

    #[test]
    fn describe_reports_a_failing_view_as_far_as_it_got() {
        let out = describe(&source(PROGRAM), &["v".into()], true).expect("a table");
        assert!(out.text.contains("view v (failed)"), "{}", out.text);
        assert!(out.text.contains("lacks completeness"), "{}", out.text);
        assert_eq!(out.data["tables"][0]["stages"][1]["operation"], "map_bags");
        let refused = describe(&source(PROGRAM), &["w".into()], false).expect_err("no `w`");
        assert!(
            refused.0.contains("`s`") || refused.0.contains("s, v"),
            "{}",
            refused.0
        );
    }

    #[test]
    fn a_path_and_a_source_give_the_same_result() {
        let path = std::env::temp_dir().join(format!("mcp-tools-{}.mensura", std::process::id()));
        std::fs::write(&path, PROGRAM).expect("writable");
        let by_path = Program::from_args(Some(path.display().to_string()), None).expect("readable");
        let _ = std::fs::remove_file(&path);
        assert_eq!(
            check(&by_path).data["diagnostics"],
            check(&source(PROGRAM)).data["diagnostics"]
        );
        assert!(Program::from_args(None, None).is_err());
        assert!(Program::from_args(Some("a".into()), Some("b".into())).is_err());
    }

    fn run_args(tables: &[(&str, &str)], max_rows: usize) -> RunArgs {
        RunArgs {
            tables: tables
                .iter()
                .map(|(n, csv)| (n.to_string(), Csv::Text(csv.to_string())))
                .collect(),
            bindings: None,
            views: None,
            max_rows,
            timeout: Duration::from_secs(10),
        }
    }

    const COUNTS: &str = "unit M { id: int }\n\
                          store s { unit { M } attr* { x: real } }\n\
                          view v { s |> assume { complete } |> map_bags |_, b| (.n = #b) }\n";

    #[test]
    fn run_returns_each_view_cut_at_max_rows() {
        let out = run(
            &source(COUNTS),
            run_args(&[("s", "id,x\n1,2.0\n1,3.0\n2,4.0\n")], 1),
        )
        .expect("a run");
        assert_eq!(out.data["ok"], true);
        assert_eq!(out.data["views"]["v"]["rows"], 2);
        assert_eq!(out.data["views"]["v"]["truncated"], true);
        assert!(
            out.data["views"]["v"]["csv"] == "id,n\n1,2\n",
            "{}",
            out.text
        );
    }

    #[test]
    fn run_reports_what_stops_it() {
        // A load error names the table, the record, and the column.
        let out = run(&source(COUNTS), run_args(&[("s", "id,x\n1,abc\n")], 100)).expect("a run");
        assert_eq!(out.data["ok"], false);
        assert_eq!(out.data["errors"][0]["table"], "s");
        assert!(out.text.contains("column `x`"), "{}", out.text);
        // A program that does not check is not run.
        let out = run(&source(PROGRAM), run_args(&[("s", "id,x\n")], 100)).expect("a reply");
        assert_eq!(out.data["ok"], false);
        assert!(
            out.data["diagnostics"]
                .as_array()
                .is_some_and(|d| !d.is_empty())
        );
        // Tables it cannot bind are refused.
        for (tables, needle) in [
            (vec![], "no rows for `s`"),
            (
                vec![("s", "id,x\n"), ("t", "a\n")],
                "`t`, which is not a store",
            ),
        ] {
            let Err(Refusal(why)) = run(&source(COUNTS), run_args(&tables, 100)) else {
                panic!("{needle}: refused")
            };
            assert!(why.contains(needle), "`{needle}` not in: {why}");
        }
    }

    #[test]
    fn scaffold_asks_then_declares_what_run_loads() {
        let csv = "Machine ID,temp\nm1,20.5\nm2,\nm1,21.0\n";
        let table = |key: Option<&str>, rows: Option<Rows>, complete: Option<bool>| {
            [(
                "machines.csv".to_string(),
                ScaffoldTable {
                    csv: Csv::Text(csv.into()),
                    key: key.map(|k| vec![k.to_string()]),
                    by_position: false,
                    rows,
                    complete,
                    unit: None,
                },
            )]
            .into()
        };
        // The first call says what the file holds, and asks.
        let out = scaffold(table(None, None, None)).expect("a profile");
        assert_eq!(out.data["decided"], false);
        assert!(
            out.text.contains("2 values, up to 2 rows each"),
            "{}",
            out.text
        );
        assert!(out.text.contains("Call `scaffold` again"), "{}", out.text);
        // Half the decisions are refused, and so is a claim the data refutes.
        let Err(Refusal(why)) = scaffold(table(Some("machine_id"), None, None)) else {
            panic!("half decided")
        };
        assert!(why.contains("lacks `rows`, `complete`"), "{why}");
        let Err(Refusal(why)) = scaffold(table(Some("machine_id"), Some(Rows::One), Some(false)))
        else {
            panic!("a repeated key")
        };
        assert!(why.contains("`m1` is on records 1 and 3"), "{why}");
        // The second call declares a store that `run` loads with no bindings.
        let out = scaffold(table(Some("machine_id"), Some(Rows::Several), Some(false)))
            .expect("a declaration");
        assert_eq!(out.data["bindings"], Value::Null, "{}", out.text);
        let src = format!(
            "{}\nview all {{ machines }}\n",
            out.data["source"].as_str().expect("source")
        );
        let out = run(&source(&src), run_args(&[("machines", csv)], 100)).expect("a run");
        assert_eq!(out.data["views"]["all"]["rows"], 3, "{}", out.text);
    }

    #[test]
    fn inspect_takes_a_diagnostics_position() {
        let program = source(PROGRAM);
        let line = check(&program).data["diagnostics"][0]["line"]
            .as_u64()
            .expect("a line");
        let out = inspect(&program, Some((line as usize, 16)), None).expect("a stage");
        assert!(out.text.contains("lacks completeness"), "{}", out.text);
        assert_eq!(out.data["stage"]["operation"], "map_bags");
        assert!(inspect(&program, None, Some("s".into())).is_ok());
        assert!(inspect(&program, None, None).is_err());
        assert!(inspect(&program, Some((99, 1)), None).is_err());
    }

    #[test]
    fn the_docs_are_read_and_searched() {
        assert!(docs_read("reference/syntax", None).is_ok());
        let refused =
            docs_read("transforming/statistics.md", Some("nope")).expect_err("no section");
        assert!(refused.0.contains("its sections are"), "{}", refused.0);
        assert!(docs_search("assume complete").text.contains(".md #"));
    }
}
