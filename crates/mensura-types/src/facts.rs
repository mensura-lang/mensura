//! The facts layer (`docs/toolkit/09-mcp.md`): what the compiler knows
//! about a program, for `mensura check --json`, `mensura describe`, and the
//! MCP server's tools.
//!
//! [`analyze`] lexes, parses, and resolves a source, and returns its
//! diagnostics and the facts of every table it reached: each store and
//! registry that resolved, and each view, with its stage trace, whether it
//! checked or not.  The facts are rendered here, as text and as JSON, so
//! every surface shows the same thing.

use mensura_syntax::diagnostic::line_col;
use mensura_syntax::{Span, StoreKind, ViewDecl};
use serde_json::{Value, json};

use crate::expr_check::Note;
use crate::model::{ColumnType, Lateness, ResolvedProgram, Schema};
use crate::pipe_check::PipeTy;
use crate::pipe_check::trace::{Fact, Stage, StageKind, Status, Trace, summary, type_name};
use crate::reach::Touched;
use crate::table::{Cardinality, Completeness, Side, SplitId, TableType};

/// The toolchain version every result names.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// A diagnostic of any phase, located by a span.
#[derive(Clone, Debug, PartialEq)]
pub struct Diagnostic {
    pub message: String,
    pub span: Span,
    pub notes: Vec<Note>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableKind {
    Store,
    Registry,
    View,
}

impl TableKind {
    pub fn name(self) -> &'static str {
        match self {
            TableKind::Store => "store",
            TableKind::Registry => "registry",
            TableKind::View => "view",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TableStatus {
    Checked,
    Failed,
    /// Not checked, because a table it reads failed.
    NotChecked,
}

impl TableStatus {
    pub fn name(self) -> &'static str {
        match self {
            TableStatus::Checked => "checked",
            TableStatus::Failed => "failed",
            TableStatus::NotChecked => "not checked",
        }
    }
}

/// What the compiler knows about one table.
#[derive(Clone, Debug, PartialEq)]
pub struct TableFacts {
    pub name: String,
    pub kind: TableKind,
    /// The declaration's name.
    pub span: Span,
    pub status: TableStatus,
    /// The table's type: a store's, or a view's output when its body
    /// checked (even if a demand on the view then failed).
    pub table: Option<TableType>,
    /// A view's stages, when it was checked.
    pub trace: Option<Trace>,
    /// The part, `partition.part`, a view's rows lie in.
    pub part: Option<String>,
    /// A registry's intake contracts.
    pub lateness: Vec<Lateness>,
    /// The partitions in scope for a view: each split, its name, and its
    /// parts, to name the splits its values depend on.
    pub partitions: Vec<(SplitId, String, Vec<String>)>,
}

impl TableFacts {
    pub(crate) fn of_store(schema: &Schema) -> TableFacts {
        TableFacts {
            name: schema.store.clone(),
            kind: match schema.kind {
                StoreKind::Store => TableKind::Store,
                StoreKind::Registry => TableKind::Registry,
            },
            span: schema.span,
            status: TableStatus::Checked,
            table: Some(TableType::from_store(schema)),
            trace: None,
            part: None,
            lateness: schema.lateness.clone(),
            partitions: Vec::new(),
        }
    }

    /// A view's facts: `checked` is `None` when it was not checked at all.
    pub(crate) fn of_view(
        v: &ViewDecl,
        checked: Option<bool>,
        table: Option<TableType>,
        trace: Option<(Trace, Option<String>)>,
    ) -> TableFacts {
        let (trace, part) = match trace {
            Some((t, p)) => (Some(t), p),
            None => (None, None),
        };
        TableFacts {
            name: v.name.name.clone(),
            kind: TableKind::View,
            span: v.name.span,
            status: match checked {
                Some(true) => TableStatus::Checked,
                Some(false) => TableStatus::Failed,
                None => TableStatus::NotChecked,
            },
            table,
            trace,
            part,
            lateness: Vec::new(),
            partitions: Vec::new(),
        }
    }
}

/// Everything [`analyze`] found.
#[derive(Clone, Debug)]
pub struct Analysis {
    pub diagnostics: Vec<Diagnostic>,
    pub tables: Vec<TableFacts>,
    pub program: Option<ResolvedProgram>,
}

impl Analysis {
    pub fn ok(&self) -> bool {
        self.diagnostics.is_empty()
    }

    pub fn table(&self, name: &str) -> Option<&TableFacts> {
        self.tables.iter().find(|t| t.name == name)
    }
}

/// Lex, parse, and resolve `src`, keeping every diagnostic and the facts
/// of every table reached.
pub fn analyze(src: &str) -> Analysis {
    let failed = |message: String, span: Span| Analysis {
        diagnostics: vec![Diagnostic {
            message,
            span,
            notes: Vec::new(),
        }],
        tables: Vec::new(),
        program: None,
    };
    let tokens = match mensura_syntax::tokenize(src) {
        Ok(tokens) => tokens,
        Err(e) => return failed(e.message, e.span),
    };
    let program = match mensura_syntax::parse(&tokens) {
        Ok(program) => program,
        Err(e) => return failed(e.message, e.span),
    };
    let (resolved, tables) = crate::resolve::resolve_with_facts(&program);
    match resolved {
        Ok(program) => Analysis {
            diagnostics: Vec::new(),
            tables,
            program: Some(program),
        },
        Err(errors) => Analysis {
            diagnostics: errors
                .into_iter()
                .map(|e| Diagnostic {
                    message: e.message,
                    span: e.span,
                    notes: e.notes,
                })
                .collect(),
            tables,
            program: None,
        },
    }
}

/// How a table is complete, read off its stages: `None` when it is not.
pub fn complete_by(facts: &TableFacts, src: &str) -> Option<String> {
    let table = facts.table.as_ref()?;
    if table.qualifiers.cardinality == Cardinality::Singletons {
        return Some("one row per key".into());
    }
    if table.qualifiers.completeness != Completeness::Complete {
        return None;
    }
    let Some(trace) = &facts.trace else {
        return Some("a registry, at its own key".into());
    };
    let mut cur = *trace.result.first()?;
    loop {
        let stage = &trace.stages[cur];
        if stage.inputs.is_empty() {
            let StageKind::Source(name) = &stage.kind else {
                return None;
            };
            let source = stage.output.as_ref()?;
            return Some(match source {
                PipeTy::Table(t) if t.qualifiers.cardinality == Cardinality::Singletons => {
                    format!("from `{name}`, which has one row per key")
                }
                _ => format!("from `{name}`, which is complete at its key"),
            });
        }
        let lacking = stage.inputs.iter().copied().find(|&i| {
            trace.stages[i]
                .output
                .as_ref()
                .is_some_and(|o| !Fact::Complete.holds_on(o))
        });
        match lacking {
            Some(_) => {
                let (line, col) = line_col(src, stage.span.start);
                let how = match &stage.kind {
                    StageKind::Op(op) if op == "assume" => "claimed by",
                    _ => "established by",
                };
                return Some(format!(
                    "{how} `{}` at {line}:{col}",
                    stage_text(src, stage)
                ));
            }
            None => cur = stage.inputs[0],
        }
    }
}

/// A stage's source text on one line, shortened.
fn stage_text(src: &str, stage: &Stage) -> String {
    let text = src.get(stage.span.start..stage.span.end).unwrap_or("");
    let text = text.split_whitespace().collect::<Vec<_>>().join(" ");
    const MAX: usize = 48;
    if text.chars().count() > MAX {
        let cut: String = text.chars().take(MAX - 3).collect();
        format!("{cut}...")
    } else {
        text
    }
}

/// What changed from `before` to `after`, in the words of [`summary`]:
/// the key, the columns added, dropped, or retyped, and the rows.
fn changes(before: &TableType, after: &TableType) -> String {
    let mut parts = Vec::new();
    let col = |t: &TableType, c: &crate::table::Column| {
        let opt = if t.qualifiers.totality.is_optional(&c.name) {
            "?"
        } else {
            ""
        };
        format!("{}: {}{opt}", c.name, type_name(&c.domain))
    };
    let names =
        |cols: &[crate::table::Column]| cols.iter().map(|c| c.name.clone()).collect::<Vec<_>>();
    if names(&before.content.key) != names(&after.content.key) {
        let key = after
            .content
            .key
            .iter()
            .map(|c| col(after, c))
            .collect::<Vec<_>>();
        parts.push(if key.is_empty() {
            "no key".to_string()
        } else {
            format!("key ({})", key.join(", "))
        });
    }
    let all = |t: &TableType| {
        t.content
            .key
            .iter()
            .chain(&t.content.columns)
            .map(|c| (c.name.clone(), col(t, c)))
            .collect::<std::collections::BTreeMap<_, _>>()
    };
    let (was, now) = (all(before), all(after));
    for (name, shown) in &now {
        match was.get(name) {
            None => parts.push(format!("+{shown}")),
            Some(old) if old != shown => parts.push(shown.clone()),
            _ => {}
        }
    }
    for name in was.keys().filter(|n| !now.contains_key(*n)) {
        parts.push(format!("-{name}"));
    }
    let rows = |t: &TableType| (t.qualifiers.cardinality, t.qualifiers.completeness);
    if rows(before) != rows(after) {
        parts.push(rows_text(after).to_string());
    }
    if parts.is_empty() {
        "no change".into()
    } else {
        parts.join(", ")
    }
}

fn rows_text(t: &TableType) -> &'static str {
    match (t.qualifiers.cardinality, t.qualifiers.completeness) {
        (Cardinality::Singletons, _) => "one row per key",
        (Cardinality::Bag, Completeness::Complete) => "a bag per key, complete",
        (Cardinality::Bag, Completeness::Incomplete) => "a bag per key, not complete",
    }
}

fn pipe_summary(p: &PipeTy) -> String {
    match p {
        PipeTy::Table(t) => summary(t),
        PipeTy::Pair(a, b) => format!("a pair: {}; and {}", summary(a), summary(b)),
    }
}

/// What a stage did, from its first input's type to its output's.
fn stage_effect(trace: &Trace, stage: &Stage) -> String {
    let out = match (&stage.status, &stage.output) {
        (Status::Failed, _) => return "failed".into(),
        (Status::NotChecked, _) => return "not checked".into(),
        (_, None) => return "unknown".into(),
        (_, Some(out)) => out,
    };
    let before = stage
        .inputs
        .first()
        .and_then(|&i| trace.stages[i].output.as_ref());
    let effect = match (before, out) {
        (Some(PipeTy::Table(b)), PipeTy::Table(a)) if stage.inputs.len() == 1 => changes(b, a),
        _ => pipe_summary(out),
    };
    match &stage.status {
        Status::Unmet(facts) => format!(
            "lacks {}; as if it held: {effect}",
            facts
                .iter()
                .map(|f| f.name())
                .collect::<Vec<_>>()
                .join(" and ")
        ),
        _ => effect,
    }
}

fn lateness_text(table: Option<&TableType>, l: &Lateness) -> String {
    let instant = table.is_some_and(|t| {
        t.content
            .key
            .iter()
            .chain(&t.content.columns)
            .any(|c| c.name == l.column && c.domain == ColumnType::Instant)
    });
    let bound = if instant {
        format!("{} ms", l.bound)
    } else {
        l.bound.to_string()
    };
    if l.grain.is_empty() {
        format!("`{}` at most {bound} late", l.column)
    } else {
        format!(
            "`{}` at most {bound} late, per {}",
            l.column,
            l.grain.join(", ")
        )
    }
}

/// A split a table depends on: a partition by name and the parts it
/// touches, or a `split` stage by position and the sides.
fn split_text(f: &TableFacts, src: &str, id: SplitId, touched: Touched) -> String {
    if let Some((_, name, parts)) = f.partitions.iter().find(|(p, ..)| *p == id) {
        let part = |i: usize| format!("`{}`", parts[i]);
        let which = match touched {
            Touched::Left => part(0),
            Touched::Right => part(1),
            Touched::Both => format!("{} and {}", part(0), part(1)),
        };
        return format!("partition `{name}`, the rows of {which}");
    }
    let (line, col) = line_col(src, id.0 as usize);
    let sides = match touched {
        Touched::Left => "its left side",
        Touched::Right => "its right side",
        Touched::Both => "both sides",
    };
    format!("the split at {line}:{col}, {sides}")
}

/// A split's partition name, when it is one.
fn partition_name(f: &TableFacts, id: SplitId) -> Option<&str> {
    f.partitions
        .iter()
        .find(|(p, ..)| *p == id)
        .map(|(_, name, _)| name.as_str())
}

/// The facts of `tables` as text, one block per table, with each view's
/// stages when `stages` is set.
pub fn render_text(src: &str, tables: &[&TableFacts], stages: bool) -> String {
    let mut out = String::new();
    for (i, f) in tables.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let status = match f.status {
            TableStatus::Checked => String::new(),
            s => format!(" ({})", s.name()),
        };
        out.push_str(&format!("{} {}{status}\n", f.kind.name(), f.name));
        let mut line = |label: &str, text: String| {
            out.push_str(&format!("  {label:<9} {text}\n"));
        };
        if let Some(t) = &f.table {
            let cols = |cols: &[crate::table::Column], opt: bool| {
                if cols.is_empty() {
                    return "none".to_string();
                }
                cols.iter()
                    .map(|c| {
                        let q = if opt && t.qualifiers.totality.is_optional(&c.name) {
                            "?"
                        } else {
                            ""
                        };
                        format!("{}: {}{q}", c.name, type_name(&c.domain))
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            line("key", cols(&t.content.key, false));
            line("columns", cols(&t.content.columns, true));
            line("rows", rows_text(t).into());
            if f.status == TableStatus::Checked {
                line(
                    "complete",
                    complete_by(f, src).map_or("no".into(), |how| format!("yes, {how}")),
                );
            }
            for l in &f.lateness {
                line("lateness", lateness_text(Some(t), l));
            }
            if f.kind == TableKind::View {
                let reach = &t.qualifiers.reach;
                if !reach.roots.is_empty() {
                    line(
                        "reads",
                        reach.roots.iter().cloned().collect::<Vec<_>>().join(", "),
                    );
                }
                for (id, s) in &reach.splits {
                    line("depends", split_text(f, src, *id, s.touched));
                }
            }
        }
        if let Some(part) = &f.part {
            line("part", part.clone());
        }
        if stages && let Some(trace) = &f.trace {
            out.push_str("  stages\n");
            for stage in &trace.stages {
                let (l, c) = line_col(src, stage.span.start);
                out.push_str(&format!(
                    "    {:<7} {}\n      {}\n",
                    format!("{l}:{c}"),
                    stage_text(src, stage),
                    stage_effect(trace, stage)
                ));
            }
        }
    }
    out
}

/// A span as 1-based line and column positions.
fn position(src: &str, span: Span) -> Value {
    let (line, column) = line_col(src, span.start);
    let (end_line, end_column) = line_col(src, span.end);
    json!({
        "line": line,
        "column": column,
        "end_line": end_line,
        "end_column": end_column,
    })
}

fn with_position(src: &str, span: Span, mut value: Value) -> Value {
    if let (Value::Object(map), Value::Object(pos)) = (&mut value, position(src, span)) {
        map.extend(pos);
    }
    value
}

/// The diagnostics as JSON: each with its message, its position, and its
/// notes.
pub fn diagnostics_json(src: &str, diagnostics: &[Diagnostic]) -> Value {
    Value::Array(
        diagnostics
            .iter()
            .map(|d| {
                let notes: Vec<Value> = d
                    .notes
                    .iter()
                    .map(|n| with_position(src, n.span, json!({ "message": n.message })))
                    .collect();
                with_position(src, d.span, json!({ "message": d.message, "notes": notes }))
            })
            .collect(),
    )
}

/// A table type as JSON.
pub fn table_json(t: &TableType) -> Value {
    let col = |c: &crate::table::Column, optional: bool| {
        let mut v = json!({ "name": c.name, "type": type_name(&c.domain) });
        if optional {
            v["optional"] = json!(t.qualifiers.totality.is_optional(&c.name));
        }
        v
    };
    json!({
        "key": t.content.key.iter().map(|c| col(c, false)).collect::<Vec<_>>(),
        "columns": t.content.columns.iter().map(|c| col(c, true)).collect::<Vec<_>>(),
        "rows": match t.qualifiers.cardinality {
            Cardinality::Singletons => "one per key",
            Cardinality::Bag => "bag",
        },
        "complete": t.qualifiers.completeness == Completeness::Complete,
    })
}

fn pipe_json(p: &PipeTy) -> Value {
    match p {
        PipeTy::Table(t) => table_json(t),
        PipeTy::Pair(a, b) => json!({ "pair": [table_json(a), table_json(b)] }),
    }
}

fn stage_json(src: &str, stage: &Stage) -> Value {
    let (kind, name) = match &stage.kind {
        StageKind::Source(n) => ("source", n),
        StageKind::Op(n) => ("operation", n),
    };
    let (status, missing): (&str, Vec<&str>) = match &stage.status {
        Status::Checked => ("checked", Vec::new()),
        Status::Unmet(facts) => ("lacks facts", facts.iter().map(|f| f.name()).collect()),
        Status::Failed => ("failed", Vec::new()),
        Status::NotChecked => ("not checked", Vec::new()),
    };
    with_position(
        src,
        stage.span,
        json!({
            kind: name,
            "text": stage_text(src, stage),
            "status": status,
            "lacks": missing,
            "inputs": stage.inputs,
            "output": stage.output.as_ref().map(pipe_json),
        }),
    )
}

/// The facts of `tables` as JSON, each view with its stages when `stages`
/// is set.
pub fn tables_json(src: &str, tables: &[&TableFacts], stages: bool) -> Value {
    Value::Array(
        tables
            .iter()
            .map(|f| {
                let mut v = json!({
                    "name": f.name,
                    "kind": f.kind.name(),
                    "status": f.status.name(),
                    "type": f.table.as_ref().map(table_json),
                });
                if f.status == TableStatus::Checked {
                    v["complete_by"] = json!(complete_by(f, src));
                }
                if !f.lateness.is_empty() {
                    v["lateness"] = Value::Array(
                        f.lateness
                            .iter()
                            .map(
                                |l| json!({ "column": l.column, "bound": l.bound, "per": l.grain }),
                            )
                            .collect(),
                    );
                }
                if let (TableKind::View, Some(t)) = (f.kind, &f.table) {
                    let reach = &t.qualifiers.reach;
                    v["reads"] = json!(reach.roots);
                    v["splits"] = Value::Array(
                        reach
                            .splits
                            .iter()
                            .map(|(id, s)| {
                                let (line, column) = line_col(src, id.0 as usize);
                                let side = |side| match side {
                                    Side::Left => "left",
                                    Side::Right => "right",
                                };
                                json!({
                                    "line": line,
                                    "column": column,
                                    "touches": match s.touched {
                                        Touched::Left => "left",
                                        Touched::Right => "right",
                                        Touched::Both => "both",
                                    },
                                    "rows_on": s.supported.map(side),
                                    "partition": partition_name(f, *id),
                                })
                            })
                            .collect(),
                    );
                }
                if let Some(part) = &f.part {
                    v["part"] = json!(part);
                }
                if stages && let Some(trace) = &f.trace {
                    v["stages"] =
                        Value::Array(trace.stages.iter().map(|s| stage_json(src, s)).collect());
                }
                with_position(src, f.span, v)
            })
            .collect(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const READINGS: &str = "unit Reading { machine_id: text  taken_at: instant }\n\
         store readings { unit { Reading }  attr { status: text  temperature: real? } }\n";

    fn described(body: &str) -> String {
        let src = format!("{READINGS}{body}");
        let analysis = analyze(&src);
        let tables: Vec<&TableFacts> = analysis.tables.iter().collect();
        render_text(&src, &tables, true)
    }

    // docs/toolkit/09-mcp.md, "The facts layer" and "Partway types".
    #[test]
    fn the_facts_say_what_each_table_is() {
        let counts = "view counts { readings |> demote taken_at \
                      |> assume { complete } |> map_bags |_, b| (.n = #b) }";
        let claimed = "view claimed { readings |> demote taken_at \
                       |> assume { complete } |> flat_map |_, r| (.t = r.temperature) }";
        let broken = "view broken { readings |> demote taken_at \
                      |> map_bags |_, b| (.n = #b) |> flat_map |_, r| (.m = r.nope) \
                      |> demote machine_id }";
        let reader = "view reader { broken }";
        for (body, needle) in [
            ("", "store readings"),
            ("", "key       machine_id: text, taken_at: instant"),
            ("", "columns   status: text, temperature: real?"),
            ("", "complete  yes, one row per key"),
            (counts, "view counts"),
            (counts, "columns   n: int"),
            (counts, "reads     readings"),
            (claimed, "rows      a bag per key, complete"),
            (
                claimed,
                "complete  yes, claimed by `assume { complete }` at 3:",
            ),
            // Each stage says what it changed.
            (
                counts,
                "demote taken_at\n      key (machine_id: text), a bag per key, not complete",
            ),
            (counts, "+n: int"),
            // A view that fails keeps its stages up to the failure.
            (broken, "view broken (failed)"),
            (broken, "lacks completeness; as if it held: +n: int"),
            (broken, "flat_map |_, r| (.m = r.nope)\n      failed"),
            (broken, "demote machine_id\n      not checked"),
            (&format!("{broken}\n{reader}"), "view reader (not checked)"),
        ] {
            let text = described(body);
            assert!(text.contains(needle), "`{needle}` not in:\n{text}");
        }
    }

    #[test]
    fn a_registry_is_complete_at_its_own_key() {
        let src = "unit Machine { id: text }\n\
                   registry vibrations { unit { Machine }  attr* { amplitude: real } }\n";
        let analysis = analyze(src);
        let text = render_text(src, &analysis.tables.iter().collect::<Vec<_>>(), false);
        assert!(
            text.contains("complete  yes, a registry, at its own key"),
            "{text}"
        );
    }

    #[test]
    fn the_json_carries_positions_and_stages() {
        let src = format!(
            "{READINGS}view v {{ readings |> demote taken_at |> map_bags |_, b| (.n = #b) }}"
        );
        let analysis = analyze(&src);
        assert!(!analysis.ok());
        let diags = diagnostics_json(&src, &analysis.diagnostics);
        assert_eq!(diags[0]["line"], 3);
        assert_eq!(diags[0]["notes"][0]["line"], 3);
        let view: Vec<&TableFacts> = analysis.table("v").into_iter().collect();
        let tables = tables_json(&src, &view, true);
        assert_eq!(tables[0]["status"], "failed");
        assert_eq!(tables[0]["stages"][2]["operation"], "map_bags");
        assert_eq!(tables[0]["stages"][2]["lacks"][0], "completeness");
        assert_eq!(tables[0]["stages"][2]["output"]["rows"], "one per key");
    }
}
