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
    /// How the table is complete, origin first; empty when it is not, or
    /// when it was not checked.
    pub complete_by: Vec<Step>,
    /// For a view, the `closed` stage its rows are final by.
    pub final_by: Option<Step>,
    /// For a view, every `assume` in its stages and in the views it reads.
    pub assumes: Vec<Step>,
}

/// What a step of a table's completeness, finality, or assumptions is
/// (`docs/toolkit/09-mcp.md`, "How a table is complete").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum By {
    OneRowPerKey,
    Registry,
    Closed,
    Dense,
    Assume,
    KeyMove,
    /// Any other stage that made the table complete.
    Stage,
}

impl By {
    pub fn name(self) -> &'static str {
        match self {
            By::OneRowPerKey => "one row per key",
            By::Registry => "registry",
            By::Closed => "closed",
            By::Dense => "dense",
            By::Assume => "assume",
            By::KeyMove => "key move",
            By::Stage => "stage",
        }
    }
}

/// What a key move kept completeness over.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Over {
    /// The grid `dense` completed (ADR 0038 decision 4).
    Grid,
    /// An axis `unpivot` made exhaustive (ADR 0020).
    ExhaustiveAxis,
    /// One row per key at the new key (ADR 0035).
    OneRowPerKey,
    /// A fact at a coarser key (ADR 0083).
    CoarserKey,
}

impl Over {
    pub fn name(self) -> &'static str {
        match self {
            Over::Grid => "grid",
            Over::ExhaustiveAxis => "exhaustive axis",
            Over::OneRowPerKey => "one row per key",
            Over::CoarserKey => "coarser key",
        }
    }
}

/// Where a step is: a table read as a whole, or a stage of a view.
#[derive(Clone, Debug, PartialEq)]
pub enum StepAt {
    Table(String),
    Stage { view: String, span: Span },
}

/// One step of how a table came to be complete or final, or one claim.
#[derive(Clone, Debug, PartialEq)]
pub struct Step {
    pub by: By,
    pub over: Option<Over>,
    pub at: StepAt,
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
            complete_by: Vec::new(),
            final_by: None,
            assumes: Vec::new(),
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
            complete_by: Vec::new(),
            final_by: None,
            assumes: Vec::new(),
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
    let (resolved, mut tables) = crate::resolve::resolve_with_facts(&program);
    provenance(src, &mut tables);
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

/// What [`provenance`] finds for one table.
#[derive(Clone, Default)]
struct Provenance {
    complete_by: Vec<Step>,
    final_by: Option<Step>,
    assumes: Vec<Step>,
}

/// Fill each table's completeness steps, finality, and assumptions, read
/// off its stages and the stages of the views it reads
/// (`docs/toolkit/09-mcp.md`, "How a table is complete").
fn provenance(src: &str, tables: &mut [TableFacts]) {
    let mut memo: Vec<Option<Provenance>> = vec![None; tables.len()];
    for i in 0..tables.len() {
        Walk {
            src,
            tables,
            memo: &mut memo,
            visiting: &mut Vec::new(),
        }
        .of(i);
    }
    for (t, p) in tables.iter_mut().zip(memo) {
        let p = p.unwrap_or_default();
        t.complete_by = p.complete_by;
        t.final_by = p.final_by;
        t.assumes = p.assumes;
    }
}

struct Walk<'a> {
    src: &'a str,
    tables: &'a [TableFacts],
    memo: &'a mut Vec<Option<Provenance>>,
    visiting: &'a mut Vec<usize>,
}

/// A mixed `group_by`: a `demote`, then a `promote` (ADR 0084).
const DEMOTE_PROMOTE: &str = "demote then promote";

/// The operation a stage acts as: a `group_by` is reported as written but
/// is the `demote`, the `promote`, or both that it derived (ADR 0084),
/// told apart by the key columns it moved.
fn acts_as<'a>(trace: &Trace, stage: &Stage, op: &'a str) -> &'a str {
    if op != "group_by" {
        return op;
    }
    match key_moves(trace, stage) {
        Some((out, into)) if into.is_empty() && !out.is_empty() => "demote",
        Some((out, into)) if out.is_empty() && !into.is_empty() => "promote",
        Some((out, into)) if !out.is_empty() && !into.is_empty() => DEMOTE_PROMOTE,
        _ => op,
    }
}

/// The key columns a stage moved out of the key and into it, in key
/// order, read off its first input and its output.
fn key_moves(trace: &Trace, stage: &Stage) -> Option<(Vec<String>, Vec<String>)> {
    let before = first_table(trace.stages[*stage.inputs.first()?].output.as_ref()?);
    let after = first_table(stage.output.as_ref()?);
    let (was, now) = (before.key_names(), after.key_names());
    let names = |t: &TableType, other: &std::collections::BTreeSet<String>| -> Vec<String> {
        t.content
            .key
            .iter()
            .filter(|c| !other.contains(&c.name))
            .map(|c| c.name.clone())
            .collect()
    };
    Some((names(before, &now), names(after, &was)))
}

/// What a `group_by` stage did as the stages it derived, as
/// `demote a |> promote b`: `None` for any other stage.
fn derived_moves(trace: &Trace, stage: &Stage) -> Option<String> {
    if !matches!(&stage.kind, StageKind::Op(op) if op == "group_by") {
        return None;
    }
    let (out, into) = key_moves(trace, stage)?;
    let moves: Vec<String> = [("demote", out), ("promote", into)]
        .into_iter()
        .filter(|(_, cols)| !cols.is_empty())
        .map(|(op, cols)| format!("{op} {}", cols.join(" ")))
        .collect();
    (!moves.is_empty()).then(|| moves.join(" |> "))
}

fn complete_out(trace: &Trace, i: usize) -> bool {
    trace.stages[i]
        .output
        .as_ref()
        .is_some_and(|o| Fact::Complete.holds_on(o))
}

impl Walk<'_> {
    /// The provenance of a table by name: none for a name that is not a
    /// table (a partition's part) or one already being walked.
    fn named(&mut self, name: &str) -> Provenance {
        match self.tables.iter().position(|t| t.name == name) {
            Some(j) => self.of(j),
            None => Provenance::default(),
        }
    }

    fn of(&mut self, i: usize) -> Provenance {
        if let Some(p) = &self.memo[i] {
            return p.clone();
        }
        if self.visiting.contains(&i) {
            return Provenance::default();
        }
        self.visiting.push(i);
        let f = &self.tables[i];
        let mut p = Provenance::default();
        if f.status == TableStatus::Checked
            && let Some(t) = &f.table
        {
            match &f.trace {
                None if t.qualifiers.completeness == Completeness::Complete => {
                    let by = match f.kind {
                        TableKind::Registry => By::Registry,
                        _ => By::OneRowPerKey,
                    };
                    p.complete_by.push(Step {
                        by,
                        over: None,
                        at: StepAt::Table(f.name.clone()),
                    });
                }
                None => {}
                Some(trace) => {
                    if t.qualifiers.completeness == Completeness::Complete
                        && let Some(&last) = trace.result.first()
                    {
                        p.complete_by = self.complete(f, trace, last);
                    }
                    if let [last] = trace.result[..] {
                        p.final_by = self.settled(f, trace, last);
                    }
                    p.assumes = self.assumes(f, trace);
                }
            }
        }
        self.visiting.pop();
        self.memo[i] = Some(p.clone());
        p
    }

    /// Walk back from stage `cur`, whose output is complete, to where the
    /// fact last became true, keeping the steps that kept it while
    /// changing what it is about.
    fn complete(&mut self, f: &TableFacts, trace: &Trace, mut cur: usize) -> Vec<Step> {
        let mut steps = Vec::new();
        let at = |stage: &Stage| StepAt::Stage {
            view: f.name.clone(),
            span: stage.span,
        };
        loop {
            let stage = &trace.stages[cur];
            let op = match &stage.kind {
                StageKind::Source(name) => {
                    let from = self.named(name).complete_by;
                    if from.is_empty() {
                        steps.push(Step {
                            by: By::Stage,
                            over: None,
                            at: StepAt::Table(name.clone()),
                        });
                    }
                    steps.extend(from.into_iter().rev());
                    break;
                }
                StageKind::Op(op) => acts_as(trace, stage, op),
            };
            let input_complete =
                !stage.inputs.is_empty() && stage.inputs.iter().all(|&i| complete_out(trace, i));
            let step = |by, over| Step {
                by,
                over,
                at: at(stage),
            };
            if matches!(op, "promote" | "demote" | DEMOTE_PROMOTE) {
                let over = key_move_over(trace, stage, input_complete);
                if input_complete {
                    steps.push(step(By::KeyMove, over));
                    cur = stage.inputs[0];
                    continue;
                }
                if over == Some(Over::CoarserKey) {
                    // The fact at the coarser key was recorded where the
                    // table was last complete: go on from there.
                    steps.push(step(By::KeyMove, over));
                    let mut back = stage.inputs.first().copied();
                    while let Some(b) = back
                        && !complete_out(trace, b)
                    {
                        back = trace.stages[b].inputs.first().copied();
                    }
                    match back {
                        Some(b) => {
                            cur = b;
                            continue;
                        }
                        None => break,
                    }
                }
                steps.push(step(By::OneRowPerKey, None));
                break;
            }
            if input_complete {
                if op == "dense" {
                    steps.push(step(By::Dense, None));
                }
                cur = stage.inputs[0];
                continue;
            }
            let by = match op {
                "assume" => By::Assume,
                "closed" => By::Closed,
                "dense" => By::Dense,
                _ if stage.output.as_ref().is_some_and(|o| {
                    first_table(o).qualifiers.cardinality == Cardinality::Singletons
                }) =>
                {
                    By::OneRowPerKey
                }
                _ => By::Stage,
            };
            steps.push(step(by, None));
            break;
        }
        steps.reverse();
        steps
    }

    /// The `closed` stage the rows of stage `cur` are final by: closed
    /// windows are final (ADR 0037, `closedWindow_stable`), kept by the
    /// stages that compute each row from a settled bag or row of the same
    /// key, and by `dense` (ADR 0038 decision 7, item 3).
    fn settled(&mut self, f: &TableFacts, trace: &Trace, mut cur: usize) -> Option<Step> {
        loop {
            let stage = &trace.stages[cur];
            match &stage.kind {
                StageKind::Source(name) => return self.named(name).final_by,
                StageKind::Op(op) => match (acts_as(trace, stage, op), &stage.inputs[..]) {
                    ("closed", &[input]) if self.appends(trace, input) => {
                        return Some(Step {
                            by: By::Closed,
                            over: None,
                            at: StepAt::Stage {
                                view: f.name.clone(),
                                span: stage.span,
                            },
                        });
                    }
                    (
                        "filter" | "flat_map" | "map_bags" | "promote" | "assume" | "dense",
                        &[input],
                    ) => cur = input,
                    _ => return None,
                },
            }
        }
    }

    /// Whether the rows of stage `cur` only grow as data arrives, each row
    /// unchanged once there: a registry's, or a final view's, kept by the
    /// stages that place or regroup rows without reading another table.
    /// What `closed` needs of its input for its windows to be final.
    fn appends(&mut self, trace: &Trace, mut cur: usize) -> bool {
        loop {
            let stage = &trace.stages[cur];
            match &stage.kind {
                StageKind::Source(name) => {
                    return match self.tables.iter().find(|t| &t.name == name) {
                        Some(t) if t.kind == TableKind::Registry => true,
                        Some(t) if t.kind == TableKind::View => self.named(name).final_by.is_some(),
                        _ => false,
                    };
                }
                StageKind::Op(op) => match (acts_as(trace, stage, op), &stage.inputs[..]) {
                    (
                        "filter" | "flat_map" | "window" | "demote" | "promote" | DEMOTE_PROMOTE
                        | "assume",
                        &[input],
                    ) => cur = input,
                    _ => return false,
                },
            }
        }
    }

    /// Every `assume` in the view's stages, and in the views it reads
    /// through a source or a `lookup`, in that order, each once.
    fn assumes(&mut self, f: &TableFacts, trace: &Trace) -> Vec<Step> {
        let mut out: Vec<Step> = Vec::new();
        for stage in &trace.stages {
            let read = match &stage.kind {
                StageKind::Op(op) if op == "assume" => {
                    out.push(Step {
                        by: By::Assume,
                        over: None,
                        at: StepAt::Stage {
                            view: f.name.clone(),
                            span: stage.span,
                        },
                    });
                    None
                }
                StageKind::Op(op) if op == "lookup" || op == "lookup_total" => {
                    lookup_target(self.src, stage)
                }
                StageKind::Source(name) => Some(name.clone()),
                StageKind::Op(_) => None,
            };
            if let Some(name) = read {
                for s in self.named(&name).assumes {
                    if !out.contains(&s) {
                        out.push(s);
                    }
                }
            }
        }
        out
    }
}

/// What a key move kept completeness over, read off its input and output.
fn key_move_over(trace: &Trace, stage: &Stage, input_complete: bool) -> Option<Over> {
    let input = trace.stages[*stage.inputs.first()?].output.as_ref()?;
    let (input, output) = (first_table(input), first_table(stage.output.as_ref()?));
    let kept = output.key_names();
    let dropped: Vec<String> = input
        .key_names()
        .into_iter()
        .filter(|c| !kept.contains(c))
        .collect();
    let q = &input.qualifiers;
    if output.qualifiers.cardinality == Cardinality::Singletons {
        Some(Over::OneRowPerKey)
    } else if input_complete
        && !dropped.is_empty()
        && dropped.iter().any(|c| q.rectangles.contains(c))
    {
        Some(Over::Grid)
    } else if input_complete
        && !dropped.is_empty()
        && dropped.iter().all(|c| q.exhaustive.contains(c))
    {
        Some(Over::ExhaustiveAxis)
    } else if !input_complete || !dropped.is_empty() {
        Some(Over::CoarserKey)
    } else {
        None
    }
}

/// The table a `lookup` stage reads, the first name after the operation.
fn lookup_target(src: &str, stage: &Stage) -> Option<String> {
    use mensura_syntax::TokenKind;
    let text = src.get(stage.span.start..stage.span.end)?;
    let tokens = mensura_syntax::tokenize(text).ok()?;
    match tokens.get(1).map(|t| &t.kind) {
        Some(TokenKind::Ident(name)) => Some(name.clone()),
        _ => None,
    }
}

/// A step in words, `in view` named when it is not `table`'s own.
fn step_text(src: &str, table: &str, s: &Step) -> String {
    let stage = match &s.at {
        StepAt::Table(name) => {
            return match (s.by, name == table) {
                (By::Registry, true) => "by mechanism: a registry at its own key".into(),
                (By::Registry, false) => {
                    format!("by mechanism: the registry `{name}` at its own key")
                }
                (By::OneRowPerKey, true) => "one row per key".into(),
                (By::OneRowPerKey, false) => format!("one row per key in `{name}`"),
                _ => format!("from `{name}`"),
            };
        }
        StepAt::Stage { view, span } => {
            let (line, col) = line_col(src, span.start);
            let whose = if view == table {
                String::new()
            } else {
                format!(" in view `{view}`")
            };
            format!("`{}` at {line}:{col}{whose}", span_text(src, *span))
        }
    };
    match (s.by, s.over) {
        (By::Assume, _) => format!("assumed by {stage}"),
        (By::Closed, _) => format!("by {stage}"),
        (By::Dense, _) => format!("the grid completed by {stage}"),
        (By::OneRowPerKey, _) => format!("one row per key after {stage}"),
        (By::KeyMove, Some(Over::Grid)) => format!("kept over the completed grid by {stage}"),
        (By::KeyMove, Some(Over::ExhaustiveAxis)) => {
            format!("kept over an exhaustive axis by {stage}")
        }
        (By::KeyMove, Some(Over::OneRowPerKey)) => {
            format!("kept by {stage}, one row per key")
        }
        (By::KeyMove, Some(Over::CoarserKey)) => {
            format!("carried from a coarser key by {stage}")
        }
        (By::KeyMove, None) => format!("kept by {stage}"),
        _ => format!("established by {stage}"),
    }
}

/// How a table is complete, in words: `None` when it is not.
fn complete_text(src: &str, f: &TableFacts) -> Option<String> {
    let steps: Vec<String> = f
        .complete_by
        .iter()
        .map(|s| step_text(src, &f.name, s))
        .collect();
    (!steps.is_empty()).then(|| steps.join(", then "))
}

fn step_json(src: &str, s: &Step) -> Value {
    let mut v = json!({ "by": s.by.name() });
    if let Some(over) = s.over {
        v["over"] = json!(over.name());
    }
    match &s.at {
        StepAt::Table(name) => {
            v["table"] = json!(name);
            v
        }
        StepAt::Stage { view, span } => {
            v["view"] = json!(view);
            v["text"] = json!(span_text(src, *span));
            with_position(src, *span, v)
        }
    }
}

/// A stage's source text on one line, shortened.
fn stage_text(src: &str, stage: &Stage) -> String {
    span_text(src, stage.span)
}

/// Source text on one line, shortened.
fn span_text(src: &str, span: Span) -> String {
    let text = src.get(span.start..span.end).unwrap_or("");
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
    let effect = match derived_moves(trace, stage) {
        Some(moves) => format!("as `{moves}`: {effect}"),
        None => effect,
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
                    complete_text(src, f).map_or("no".into(), |how| format!("yes, {how}")),
                );
                if f.kind == TableKind::View {
                    line(
                        "final",
                        f.final_by.as_ref().map_or("no".into(), |s| {
                            format!("yes, {}", step_text(src, &f.name, s))
                        }),
                    );
                    for s in &f.assumes {
                        let (stage, whose) = match &s.at {
                            StepAt::Stage { view, span } => (
                                *span,
                                if *view == f.name {
                                    String::new()
                                } else {
                                    format!(" in view `{view}`")
                                },
                            ),
                            StepAt::Table(_) => continue,
                        };
                        line(
                            "assumes",
                            format!("`{}` at {}{whose}", span_text(src, stage), {
                                let (l, c) = line_col(src, stage.start);
                                format!("{l}:{c}")
                            }),
                        );
                    }
                }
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
                    v["complete_by"] =
                        Value::Array(f.complete_by.iter().map(|s| step_json(src, s)).collect());
                    if f.kind == TableKind::View {
                        v["final"] = json!(f.final_by.is_some());
                        v["final_by"] = f
                            .final_by
                            .as_ref()
                            .map_or(Value::Null, |s| step_json(src, s));
                        v["assumes"] =
                            Value::Array(f.assumes.iter().map(|s| step_json(src, s)).collect());
                    }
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
            // `group_by` does not reorder: the kept key columns keep their
            // source order whatever order the target lists them in, and
            // promoted columns follow in the order written (ADR 0084).
            (
                "unit Slot { zone: text  bay: int  row: int }\n\
                 store slots { unit { Slot }  attr { tag: text  code: int } }\n\
                 view coarse { slots |> group_by bay zone }",
                "view coarse\n  key       zone: text, bay: int\n",
            ),
            (
                "unit Slot { zone: text  bay: int }\n\
                 store slots { unit { Slot }  attr { tag: text  code: int } }\n\
                 view finer { slots |> group_by bay zone tag code }",
                "view finer\n  key       zone: text, bay: int, tag: text, code: int\n",
            ),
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
                "complete  yes, assumed by `assume { complete }` at 3:",
            ),
            (claimed, "assumes   `assume { complete }` at 3:"),
            (claimed, "final     no"),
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
            text.contains("complete  yes, by mechanism: a registry at its own key"),
            "{text}"
        );
    }

    // docs/toolkit/09-mcp.md, "How a table is complete": each origin as
    // itself, the steps that kept it, whether the rows are final, and what
    // a view assumes, through the views it reads.
    #[test]
    fn completeness_names_its_origin_and_finality() {
        let src = "import bag\nimport si\n\
             unit Machine { machine_id: text }\n\
             store machines { unit { Machine }  attr { activated: instant } }\n\
             unit Reading { machine_id: text  taken_at: instant }\n\
             registry readings { unit { Reading }  attr { temperature: real }  \
             lateness { taken_at: 10.0 * si.minute } }\n\
             view peaks { readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute)\n\
             |> demote taken_at |> closed |> map_bags |k, b| (.n = #b) }\n\
             view grid { peaks |> dense w machines activated }\n\
             view quiet { grid |> filter |_, r| r.n == 0 }\n\
             view per_machine { grid |> demote w |> map_bags |k, b| (.s = bag.sum b.n) }\n\
             view claimed { readings |> demote taken_at |> assume { complete } \
             |> map_bags |k, b| (.n = #b) }\n\
             view reader { machines |> lookup claimed |k, r| (.machine_id = k.machine_id) }\n\
             view moved { readings |> demote taken_at |> promote taken_at }\n\
             view rate { readings |> demote taken_at |> flat_map |_, r| (.t = r.temperature) }\n\
             view coarse { readings |> demote taken_at |> assume { complete } \
             |> promote taken_at |> filter |_, r| r.temperature > 0.0 |> demote taken_at }\n";
        let analysis = analyze(src);
        assert!(analysis.ok(), "{:?}", analysis.diagnostics);
        let text = render_text(src, &analysis.tables.iter().collect::<Vec<_>>(), false);
        let table = |name: &str| {
            let start = text.find(&format!(" {name}\n")).expect("described");
            let end = text[start..].find("\n\n").map_or(text.len(), |e| start + e);
            text[start..end].to_string()
        };
        for (name, needle) in [
            ("machines", "complete  yes, one row per key"),
            (
                "readings",
                "complete  yes, by mechanism: a registry at its own key",
            ),
            ("peaks", "complete  yes, by `closed` at 8:23"),
            ("peaks", "final     yes, by `closed` at 8:23"),
            (
                "grid",
                "complete  yes, by `closed` at 8:23 in view `peaks`, \
                 then the grid completed by `dense w machines activated` at 9:22",
            ),
            ("grid", "final     yes, by `closed` at 8:23 in view `peaks`"),
            (
                "quiet",
                "final     yes, by `closed` at 8:23 in view `peaks`",
            ),
            (
                "per_machine",
                "then kept over the completed grid by `demote w` at 11:28",
            ),
            ("per_machine", "final     no"),
            (
                "claimed",
                "complete  yes, assumed by `assume { complete }` at 12:47",
            ),
            ("claimed", "assumes   `assume { complete }` at 12:47"),
            ("reader", "complete  yes, one row per key in `machines`"),
            (
                "reader",
                "assumes   `assume { complete }` at 12:47 in view `claimed`",
            ),
            (
                "moved",
                "complete  yes, one row per key after `promote taken_at` at 14:45",
            ),
            (
                "coarse",
                "complete  yes, assumed by `assume { complete }` at 16:46, \
                 then kept by `promote taken_at` at 16:69, one row per key, \
                 then carried from a coarser key by `demote taken_at` at 16:126",
            ),
            ("rate", "complete  no"),
            ("rate", "final     no"),
        ] {
            let text = table(name);
            assert!(text.contains(needle), "`{needle}` not in:\n{text}");
        }
        let tables = tables_json(src, &analysis.tables.iter().collect::<Vec<_>>(), false);
        let json = |name: &str| {
            tables
                .as_array()
                .and_then(|t| t.iter().find(|t| t["name"] == name))
                .cloned()
                .expect("described")
        };
        let grid = json("grid");
        assert_eq!(grid["complete_by"][0]["by"], "closed");
        assert_eq!(grid["complete_by"][0]["view"], "peaks");
        assert_eq!(grid["complete_by"][1]["by"], "dense");
        assert_eq!(grid["final"], true);
        assert_eq!(grid["final_by"]["line"], 8);
        let reader = json("reader");
        assert_eq!(reader["assumes"][0]["by"], "assume");
        assert_eq!(reader["assumes"][0]["line"], 12);
        assert_eq!(json("per_machine")["complete_by"][2]["over"], "grid");
        assert_eq!(json("rate")["complete_by"], json!([]));
        assert_eq!(json("rate")["final"], false);
    }

    // A mixed `group_by` is its `demote`, then its `promote` (ADR 0084):
    // its stage says so, and its facts are those of the two stages, even
    // where the key keeps its length.
    #[test]
    fn a_mixed_group_by_reads_as_its_two_moves() {
        let src = "import si\n\
             unit Reading { machine_id: text  taken_at: instant }\n\
             registry readings { unit { Reading }  attr { status: text  temperature: real }  \
             lateness { taken_at: 10.0 * si.minute } }\n\
             view mixed { readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
             |> group_by machine_id w status |> closed |> map_bags |k, b| (.n = #b) }\n\
             view explicit { readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
             |> demote taken_at |> promote status |> closed |> map_bags |k, b| (.n = #b) }\n";
        let analysis = analyze(src);
        assert!(analysis.ok(), "{:?}", analysis.diagnostics);
        let tables = tables_json(src, &analysis.tables.iter().collect::<Vec<_>>(), false);
        let json = |name: &str| {
            tables
                .as_array()
                .and_then(|t| t.iter().find(|t| t["name"] == name))
                .cloned()
                .expect("described")
        };
        let (mixed, explicit) = (json("mixed"), json("explicit"));
        for field in ["final", "complete"] {
            assert_eq!(mixed[field], explicit[field], "{field}");
        }
        assert_eq!(mixed["final"], true);
        let text = render_text(src, &analysis.tables.iter().collect::<Vec<_>>(), true);
        assert!(
            text.contains("as `demote taken_at |> promote status`"),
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
