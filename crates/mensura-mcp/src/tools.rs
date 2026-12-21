//! The tools, as plain functions: arguments in, a text summary for the
//! model and the same result as JSON out (`docs/toolkit/09-mcp.md`,
//! "Tools").  The protocol layer only maps them.

use std::path::Path;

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
/// name (`table` or `table.column`).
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
