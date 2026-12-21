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
    /// Every top-level declaration, when the program parsed.
    pub declarations: Vec<Declaration>,
    pub program: Option<ResolvedProgram>,
}

/// A top-level declaration: its name, what it declares, and where.
#[derive(Clone, Debug, PartialEq)]
pub struct Declaration {
    pub name: String,
    /// `unit`, `store`, `registry`, `shape`, `enum`, `view`, `partition`,
    /// `import`, or `let`.
    pub kind: &'static str,
    pub span: Span,
}

impl Analysis {
    pub fn ok(&self) -> bool {
        self.diagnostics.is_empty()
    }

    pub fn table(&self, name: &str) -> Option<&TableFacts> {
        self.tables.iter().find(|t| t.name == name)
    }

    pub fn declaration(&self, name: &str) -> Option<&Declaration> {
        self.declarations.iter().find(|d| d.name == name)
    }
}

fn declarations(program: &mensura_syntax::Program) -> Vec<Declaration> {
    use mensura_syntax::Item;
    program
        .items
        .iter()
        .filter_map(|item| {
            let (kind, name) = match item {
                Item::Unit(d) => ("unit", &d.name),
                Item::Store(d) => ("store", &d.name),
                Item::Registry(d) => ("registry", &d.name),
                Item::Shape(d) => ("shape", &d.name),
                Item::Enum(d) => ("enum", &d.name),
                Item::View(d) => ("view", &d.name),
                Item::Partition(d) => ("partition", &d.name),
                Item::Import(d) => ("import", &d.name),
                Item::Let(d) => ("let", &d.name),
                Item::Export(_) => return None,
            };
            Some(Declaration {
                name: name.name.clone(),
                kind,
                span: name.span,
            })
        })
        .collect()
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
        declarations: Vec::new(),
        program: None,
    };
    let tokens = match mensura_syntax::tokenize(src) {
        Ok(tokens) => tokens,
        Err(e) => return failed(e.message, e.span),
    };
    // An operator meeting does not stop the parse: it is reported, with
    // the diagnostics checking finds elsewhere (docs/toolkit/10-diagnostics.md).
    let parse_diagnostics = |errors: &[mensura_syntax::ParseError]| -> Vec<Diagnostic> {
        errors
            .iter()
            .map(|e| Diagnostic {
                message: e.message_in(src),
                span: e.span,
                notes: Vec::new(),
            })
            .collect()
    };
    let (program, parse_errors) = match mensura_syntax::parse_recovering(&tokens) {
        Ok(recovered) => (recovered.parsed.program, recovered.errors),
        Err(errors) => {
            return Analysis {
                diagnostics: parse_diagnostics(&errors),
                tables: Vec::new(),
                declarations: Vec::new(),
                program: None,
            };
        }
    };
    let declarations = declarations(&program);
    let (resolved, tables) = crate::resolve::resolve_with_facts(&program);
    let mut diagnostics = parse_diagnostics(&parse_errors);
    let program = match resolved {
        Ok(program) => Some(program),
        Err(errors) => {
            diagnostics.extend(
                errors
                    .into_iter()
                    .filter(|e| !mensura_syntax::in_meeting(&parse_errors, e.span))
                    .map(|e| Diagnostic {
                        message: e.message,
                        span: e.span,
                        notes: e.notes,
                    }),
            );
            None
        }
    };
    Analysis {
        program: program.filter(|_| diagnostics.is_empty()),
        diagnostics,
        tables,
        declarations,
    }
}

/// What [`inspect`] looks at: a position (a byte offset into the source)
/// or a name: a declaration, `table.column`, or `module.member` of an
/// imported module.
#[derive(Clone, Debug)]
pub enum Target {
    Offset(usize),
    Name(String),
}

/// What [`inspect`] found, as text and as JSON.
#[derive(Clone, Debug)]
pub struct Inspection {
    pub text: String,
    pub data: Value,
}

/// The byte offset of a 1-based line and column (in characters).
pub fn offset_of(src: &str, line: usize, column: usize) -> Option<usize> {
    let start = if line == 1 {
        0
    } else {
        src.match_indices('\n').nth(line.checked_sub(2)?)?.0 + 1
    };
    let text = &src[start..];
    let text = &text[..text.find('\n').unwrap_or(text.len())];
    let col = column.checked_sub(1)?;
    match text.char_indices().nth(col) {
        Some((i, _)) => Some(start + i),
        None if col == text.chars().count() => Some(start + text.len()),
        None => None,
    }
}

/// The innermost operation stage, of any view, whose span holds `offset`,
/// with its view; a source stage only when no operation holds it.
fn stage_at(analysis: &Analysis, offset: usize) -> Option<(&TableFacts, &Trace, &Stage)> {
    let mut best: Option<(&TableFacts, &Trace, &Stage)> = None;
    for f in &analysis.tables {
        let Some(trace) = &f.trace else { continue };
        for stage in &trace.stages {
            if !(stage.span.start <= offset && offset <= stage.span.end) {
                continue;
            }
            let better = match best {
                None => true,
                Some((_, _, b)) => {
                    let op = |s: &Stage| matches!(s.kind, StageKind::Op(_));
                    (op(stage) && !op(b))
                        || (op(stage) == op(b)
                            && stage.span.end - stage.span.start < b.span.end - b.span.start)
                }
            };
            if better {
                best = Some((f, trace, stage));
            }
        }
    }
    best
}

/// Where an identifier stands, by the tokens before it.
enum Place {
    /// Alone: a declaration, a parameter, or a column.
    Bare,
    /// After `name.`: a member of a module, or a field of a record.
    Of(String),
    /// After a `.` that follows a closing bracket: a field of a record.
    Field,
    /// After a `.` that opens a record literal's entry: a label.
    Label,
}

/// The identifier at `offset`, and where it stands.
fn ident_at(src: &str, offset: usize) -> Option<(String, Span, Place)> {
    use mensura_syntax::TokenKind;
    let tokens = mensura_syntax::tokenize(src).ok()?;
    let i = tokens.iter().position(|t| {
        t.span.start <= offset && offset <= t.span.end && matches!(t.kind, TokenKind::Ident(_))
    })?;
    let t = &tokens[i];
    let TokenKind::Ident(name) = &t.kind else {
        return None;
    };
    let kind = |back: usize| i.checked_sub(back).map(|j| &tokens[j].kind);
    let place = match (kind(2), kind(1)) {
        (Some(TokenKind::Ident(of)), Some(TokenKind::Dot)) => Place::Of(of.clone()),
        (Some(TokenKind::RParen | TokenKind::RBracket), Some(TokenKind::Dot)) => Place::Field,
        (_, Some(TokenKind::Dot)) => Place::Label,
        _ => Place::Bare,
    };
    Some((name.clone(), t.span, place))
}

/// `module.member` when `module` is a bundled module the program imports:
/// what the member is, as [`inspect`] says it.
fn module_member(analysis: &Analysis, module: &str, member: &str) -> Option<(String, Value)> {
    if analysis.declaration(module)?.kind != "import" {
        return None;
    }
    let Some(Ok(env)) = crate::modules::bundled(module) else {
        return None;
    };
    let qualified = format!("{module}.{member}");
    let Some(value) = env.values.get(member) else {
        return Some((
            format!("`{qualified}`: {}", env.missing_member(module, member)),
            json!({ "name": qualified, "refers_to": null }),
        ));
    };
    let ty = value.describe();
    let mut text = format!("`{qualified}`: a {ty} of the bundled module `{module}`");
    let mut data = json!({
        "name": qualified,
        "refers_to": "module member",
        "module": module,
        "type": ty,
    });
    if let Some((definition, doc)) = crate::modules::member_source(module, member) {
        if let Some(doc) = &doc {
            text.push_str(&format!("\n  {doc}"));
            data["doc"] = json!(doc);
        }
        for line in definition.lines() {
            text.push_str(&format!("\n  {line}"));
        }
        data["definition"] = json!(definition);
    }
    Some((text, data))
}

fn column_of<'a>(t: &'a TableType, name: &str) -> Option<&'a crate::table::Column> {
    t.content
        .key
        .iter()
        .chain(&t.content.columns)
        .find(|c| c.name == name)
}

/// A column as `a column of <whose>: <type>[, may be missing]`, `whose`
/// naming the table.
fn column_text(t: &TableType, c: &crate::table::Column, whose: &str) -> String {
    let key = t.content.key.iter().any(|k| k.name == c.name);
    let role = if key { "a key column" } else { "a column" };
    let missing = if t.qualifiers.totality.is_optional(&c.name) {
        ", may be missing"
    } else {
        ""
    };
    format!("{role} of {whose}: {}{missing}", type_name(&c.domain))
}

fn first_table(p: &PipeTy) -> &TableType {
    match p {
        PipeTy::Table(t) | PipeTy::Pair(t, _) => t,
    }
}

/// What the checker knows at a position or about a name: the stage of a
/// pipeline there, with the table it receives and the table it gives, and
/// what the name there refers to: a declaration, with its facts when it is
/// a table, or a column of the table its stage receives.
pub fn inspect(analysis: &Analysis, src: &str, target: &Target) -> Result<Inspection, String> {
    let pos = |span: Span| {
        let (l, c) = line_col(src, span.start);
        format!("{l}:{c}")
    };
    let declared = |name: &str| -> Option<(String, Value)> {
        let d = analysis.declaration(name)?;
        let article = if matches!(d.kind, "import" | "enum") {
            "an"
        } else {
            "a"
        };
        let mut text = format!("`{name}`: {article} {} declared at {}", d.kind, pos(d.span));
        let mut data = with_position(src, d.span, json!({ "name": name, "refers_to": d.kind }));
        if let Some(f) = analysis.table(name) {
            text.push('\n');
            text.push_str(&render_text(src, &[f], false));
            data["table"] = tables_json(src, &[f], false)[0].clone();
        }
        Some((text, data))
    };
    match target {
        Target::Name(name) => {
            if let Some((module, member)) = name.split_once('.')
                && let Some((text, data)) = module_member(analysis, module, member)
            {
                return Ok(Inspection { text, data });
            }
            if let Some((table, column)) = name.split_once('.')
                && let Some(t) = analysis.table(table).and_then(|f| f.table.as_ref())
            {
                let c = column_of(t, column)
                    .ok_or_else(|| format!("`{table}` has no column `{column}`"))?;
                return Ok(Inspection {
                    text: format!("`{name}`: {}", column_text(t, c, &format!("`{table}`"))),
                    data: json!({
                        "name": name,
                        "refers_to": "column",
                        "type": type_name(&c.domain),
                        "key": t.content.key.iter().any(|k| k.name == c.name),
                        "optional": t.qualifiers.totality.is_optional(&c.name),
                    }),
                });
            }
            let (text, data) = declared(name).ok_or_else(|| {
                let known: Vec<&str> = analysis
                    .declarations
                    .iter()
                    .map(|d| d.name.as_str())
                    .collect();
                format!(
                    "no declaration `{name}`; the program declares {}",
                    known.join(", ")
                )
            })?;
            Ok(Inspection { text, data })
        }
        Target::Offset(offset) => {
            let mut text = Vec::new();
            let mut data = json!({});
            let stage = stage_at(analysis, *offset);
            let ident = ident_at(src, *offset);
            if let Some((name, span, place)) = &ident {
                let input = stage.and_then(|(_, trace, s)| {
                    let i = *s.inputs.first()?;
                    trace.stages[i].output.as_ref().map(first_table)
                });
                let output = stage.and_then(|(_, _, s)| s.output.as_ref().map(first_table));
                let as_column = |t: Option<&TableType>, whose: &str| {
                    let t = t?;
                    let c = column_of(t, name)?;
                    Some((
                        format!(
                            "`{name}`: {}",
                            column_text(t, c, &format!("the table {whose}"))
                        ),
                        json!({
                            "name": name,
                            "refers_to": "column",
                            "type": type_name(&c.domain),
                            "optional": t.qualifiers.totality.is_optional(&c.name),
                        }),
                    ))
                };
                let field = || {
                    as_column(input, "this stage receives")
                        .or_else(|| as_column(output, "this stage gives"))
                        .or_else(|| {
                            input.map(|_| {
                                (
                                    format!(
                                        "`{name}`: no column of the table this stage \
                                         receives has this name"
                                    ),
                                    json!({ "name": name, "refers_to": null }),
                                )
                            })
                        })
                };
                let found = match place {
                    Place::Of(of) => module_member(analysis, of, name).or_else(field),
                    Place::Field => field(),
                    // A label names a column the stage makes, which the
                    // table it receives need not have.
                    Place::Label => as_column(output, "this stage gives")
                        .or_else(|| as_column(input, "this stage receives")),
                    Place::Bare => {
                        declared(name).or_else(|| as_column(input, "this stage receives"))
                    }
                };
                if let Some((t, mut d)) = found {
                    text.push(t);
                    if let Value::Object(pos) = position(src, *span) {
                        d["at"] = Value::Object(pos);
                    }
                    data["name"] = d;
                }
            }
            if let Some((f, trace, s)) = stage {
                let kind = match &s.kind {
                    StageKind::Source(_) => "source",
                    StageKind::Op(_) => "stage",
                };
                let status = match &s.status {
                    Status::Checked => String::new(),
                    Status::Unmet(facts) => format!(
                        " (lacks {})",
                        facts
                            .iter()
                            .map(|f| f.name())
                            .collect::<Vec<_>>()
                            .join(" and ")
                    ),
                    Status::Failed => " (failed)".into(),
                    Status::NotChecked => " (not checked)".into(),
                };
                text.push(format!(
                    "{kind} `{}` at {} in view `{}`{status}",
                    stage_text(src, s),
                    pos(s.span),
                    f.name
                ));
                let input = s
                    .inputs
                    .first()
                    .and_then(|&i| trace.stages[i].output.as_ref());
                if let Some(input) = input {
                    text.push(format!("  receives  {}", pipe_summary(input)));
                }
                match &s.output {
                    Some(out) => text.push(format!("  gives     {}", pipe_summary(out))),
                    None => text.push("  gives     unknown".into()),
                }
                data["view"] = json!(f.name);
                data["stage"] = stage_json(src, s);
                data["stage"]["input"] = input.map(pipe_json).unwrap_or(Value::Null);
            }
            if text.is_empty() {
                return Err("nothing the checker knows is at this position: \
                            point at a name or inside a stage of a view"
                    .into());
            }
            Ok(Inspection {
                text: text.join("\n"),
                data,
            })
        }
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

/// One short line per operation stage of every view, at the end of the
/// stage: what it did to the table.  An editor shows these beside the
/// pipeline (`docs/toolkit/09-mcp.md`, "Partway types").
pub fn stage_hints(analysis: &Analysis) -> Vec<(usize, String)> {
    let mut hints = Vec::new();
    for f in &analysis.tables {
        let Some(trace) = &f.trace else { continue };
        for stage in &trace.stages {
            if matches!(stage.kind, StageKind::Op(_)) {
                let effect = stage_effect(trace, stage);
                const MAX: usize = 72;
                let label = if effect.chars().count() > MAX {
                    format!("{}...", effect.chars().take(MAX - 3).collect::<String>())
                } else {
                    effect
                };
                hints.push((stage.span.end, label));
            }
        }
    }
    hints.sort_by_key(|(at, _)| *at);
    hints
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

/// Whether the bound of `l` is in milliseconds: its column is an `instant`.
fn lateness_in_ms(table: Option<&TableType>, l: &Lateness) -> bool {
    table.is_some_and(|t| {
        t.content
            .key
            .iter()
            .chain(&t.content.columns)
            .any(|c| c.name == l.column && c.domain == ColumnType::Instant)
    })
}

/// A duration of `ms` milliseconds in the largest of d, h, min, s, and ms
/// that divides it exactly.
fn duration_text(ms: i64) -> String {
    const UNITS: [(i64, &str); 4] = [
        (86_400_000, "d"),
        (3_600_000, "h"),
        (60_000, "min"),
        (1_000, "s"),
    ];
    UNITS
        .iter()
        .find(|(size, _)| ms != 0 && ms % size == 0)
        .map_or_else(
            || format!("{ms} ms"),
            |(size, name)| format!("{} {name}", ms / size),
        )
}

fn lateness_text(table: Option<&TableType>, l: &Lateness) -> String {
    let bound = if lateness_in_ms(table, l) {
        duration_text(l.bound)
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
                            .map(|l| {
                                let mut c = json!({
                                    "column": l.column,
                                    "bound": l.bound,
                                    "per": l.grain,
                                });
                                if lateness_in_ms(f.table.as_ref(), l) {
                                    c["unit"] = json!("ms");
                                }
                                c
                            })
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
        // A view's key keeps its source's order, through a view read by
        // another; its attributes come by name.
        let cells = "unit Cell { zone: text  bay: int }\n\
                     store cells { unit { Cell }  attr { load: real  amps: real } }\n\
                     view kept { cells }\nview again { kept }";
        for (body, needle) in [
            (
                cells,
                "view kept\n  key       zone: text, bay: int\n  columns   amps: real, load: real",
            ),
            (cells, "view again\n  key       zone: text, bay: int"),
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

    /// An operator meeting is reported first, checking goes on past it, and
    /// nothing is reported inside the expression the parser grouped.
    #[test]
    fn checking_goes_on_past_an_operator_meeting() {
        let src = "unit P { id: text }\n\
                   store ps { unit { P }  attr { x: int  y: real?  f: bool? } }\n\
                   view a { ps |> filter |_, r| r.x > 1 and r.x < 5 or r.x == 0 }\n\
                   view b { ps |> filter |_, r| r.y !! 0.0 > 1.0 }\n\
                   view c { ps |> flat_map |_, r| (.z = r.x + \"s\") }\n\
                   view d { ps |> filter |_, r| r.f ?? r.x > 1 }\n";
        let analysis = analyze(src);
        assert!(!analysis.ok() && analysis.program.is_none());
        let messages: Vec<&str> = analysis
            .diagnostics
            .iter()
            .map(|d| d.message.as_str())
            .collect();
        assert_eq!(messages.len(), 4, "{messages:?}");
        for (message, needle) in messages.iter().zip([
            "`r.x > 1 and (r.x < 5 or r.x == 0)`",
            "`(r.y !! 0.0) > 1.0`",
            "`r.f ?? (r.x > 1)`",
            "expects a number",
        ]) {
            assert!(message.contains(needle), "{message}");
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

    // A lateness bound on an `instant` reads in the largest unit that
    // divides it; the JSON keeps milliseconds and names the unit.
    #[test]
    fn a_lateness_bound_reads_in_a_whole_unit() {
        let registry = |bound: &str| {
            format!(
                "import si\n\
                 unit Reading {{ machine_id: text  taken_at: instant }}\n\
                 registry r {{ unit {{ Reading }}  attr {{ x: real }}  \
                 lateness {{ taken_at: {bound} }} }}\n"
            )
        };
        for (bound, needle) in [
            ("1.0 * si.hour", "at most 1 h late"),
            ("90.0 * si.minute", "at most 90 min late"),
            ("48.0 * si.hour", "at most 2 d late"),
            ("1.5 * si.second", "at most 1500 ms late"),
            ("0.0 * si.second", "at most 0 ms late"),
        ] {
            let src = registry(bound);
            let analysis = analyze(&src);
            let text = render_text(&src, &analysis.tables.iter().collect::<Vec<_>>(), false);
            assert!(text.contains(needle), "`{needle}` not in:\n{text}");
        }
        let src = registry("1.0 * si.hour");
        let analysis = analyze(&src);
        let tables = tables_json(&src, &analysis.tables.iter().collect::<Vec<_>>(), false);
        assert_eq!(tables[0]["lateness"][0]["bound"], 3_600_000);
        assert_eq!(tables[0]["lateness"][0]["unit"], "ms");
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

    // docs/toolkit/09-mcp.md, `inspect`: at a position, the stage there
    // with what it receives and gives, and what the name there is; or the
    // facts of a name.
    #[test]
    fn inspect_says_what_is_at_a_position_or_a_name() {
        let src = format!(
            "{READINGS}view v {{ readings |> demote taken_at\n\
             |> map_bags |_, b| (.n = #b)\n\
             |> flat_map |_, r| (.m = r.nope + r.n) }}"
        );
        let analysis = analyze(&src);
        let at = |line, col| Target::Offset(offset_of(&src, line, col).expect("in the source"));
        for (target, needle) in [
            (
                at(4, 4),
                "stage `map_bags |_, b| (.n = #b)` at 4:4 in view `v` (lacks completeness)",
            ),
            (at(4, 4), "receives  key (machine_id: text), columns ("),
            (
                at(4, 4),
                "gives     key (machine_id: text), columns (n: int), one row per key",
            ),
            (
                at(5, 30),
                "`nope`: no column of the table this stage receives",
            ),
            (
                at(5, 37),
                "`n`: a column of the table this stage receives: int",
            ),
            (at(5, 4), "(failed)"),
            (at(5, 4), "gives     unknown"),
            (at(3, 12), "`readings`: a store declared at 2:7"),
            (at(3, 12), "source `readings` at 3:10 in view `v`"),
            (
                Target::Name("readings.temperature".into()),
                "a column of `readings`: real, may be missing",
            ),
            (
                Target::Name("readings.machine_id".into()),
                "a key column of `readings`: text",
            ),
            (Target::Name("Reading".into()), "a unit declared at 1:6"),
        ] {
            let text = inspect(&analysis, &src, &target).expect("found").text;
            assert!(text.contains(needle), "`{needle}` not in:\n{text}");
        }
        for (target, needle) in [
            (Target::Name("nope".into()), "no declaration `nope`"),
            (Target::Name("readings.nope".into()), "has no column `nope`"),
        ] {
            let why = inspect(&analysis, &src, &target).expect_err("not found");
            assert!(why.contains(needle), "`{needle}` not in: {why}");
        }
    }

    // docs/toolkit/09-mcp.md, `inspect`: a member of an imported module is
    // that member, not a column; a label is a column the stage gives.
    #[test]
    fn inspect_tells_a_module_member_and_a_label_from_a_column() {
        let src = format!(
            "{READINGS}import series\n\
             view v {{ readings |> demote taken_at\n\
             |> map_bags |_, b| (.prev = series.lag (|r| r.status) (|r| r.taken_at) b) }}"
        );
        let analysis = analyze(&src);
        assert!(analysis.ok(), "{:?}", analysis.diagnostics);
        let at = |line, col| Target::Offset(offset_of(&src, line, col).expect("in the source"));
        for (target, needle) in [
            (
                at(5, 37),
                "`series.lag`: a function of the bundled module `series`",
            ),
            (at(5, 37), "The previous row's value."),
            (at(5, 37), "export let lag {"),
            (at(5, 30), "`series`: an import declared at 3:8"),
            (
                at(5, 23),
                "`prev`: a column of the table this stage gives: text",
            ),
            (
                at(5, 49),
                "`status`: a column of the table this stage receives",
            ),
            (
                Target::Name("series.lead".into()),
                "`series.lead`: a function of the bundled module `series`",
            ),
            (
                Target::Name("series.nope".into()),
                "module `series` has no member `nope`",
            ),
        ] {
            let text = inspect(&analysis, &src, &target).expect("found").text;
            assert!(text.contains(needle), "`{needle}` not in:\n{text}");
        }
    }
}
