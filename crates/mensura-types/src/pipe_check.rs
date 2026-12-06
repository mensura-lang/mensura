//! Pipeline (table-expression) type checking: the Tier A operations over
//! `TableType` (`docs/language/09-typing-reference.md` sections 6 and 10).
//!
//! This layer sits above [`crate::expr_check`]: it types a table-valued
//! expression against a set of named [`Sources`], dispatching each `|>` stage to
//! an operation handler that transforms the input [`TableType`]. Each operation's
//! key-first lambda body (`|k|` / `|k, r|` / `|k, b|`, ADR 0015) is typed by
//! `expr_check` against a key/row/group context derived from the input table.
//! Like `resolve` and `expr_check`, it collects all diagnostics rather than
//! failing fast.

use std::collections::{BTreeMap, BTreeSet};

use mensura_syntax::{BinOp, Block, Expr, ExprKind, PartitionDecl, RecordItem, Span, Stmt};

use crate::expr_check::{
    Context, Optionality, Ty, TypeError, combiner_has_identity, domain_name, field_reduction,
    type_expr,
};
use crate::model::ColumnType;
use crate::reach::{Reach, Shape, SplitReach, key_reads, single_projection};
use crate::record::{Clash, Elaborated, elaborate, spread_path};
use crate::suggest::suffix;
use crate::table::{
    Arranged, Cardinality, Column, Completeness, Content, Exhaustive, Functional, Lineage,
    Qualifiers, Rectangles, Reductions, Side, SplitId, TableType, Totality, WindowFact, Windows,
};

/// The type of a table-valued (pipeline) expression.
///
/// The pair variant is twice a table by definition, and the size difference
/// clippy flags buys nothing here: one of these exists per pipeline stage
/// while that stage is being checked, never many at once and never inside a
/// collection, so boxing would add indirection and no measurable win.
#[derive(Clone, Debug, PartialEq)]
#[allow(clippy::large_enum_variant)]
pub enum PipeTy {
    Table(TableType),
    /// A pair of tables: produced by `split`, consumed by `union` (section 6.5).
    Pair(TableType, TableType),
}

/// The named source tables in scope (a store presented to a pipeline,
/// `10-views.md`, "Sources resolve by name"), together with the ambient
/// value environment every expression site sees (the intrinsic base units,
/// top-level consts, and imported modules; `12-modules-and-imports.md`).
#[derive(Clone, Debug, Default)]
pub struct Sources {
    bound: BTreeMap<String, PipeTy>,
    ambient: crate::expr_check::Ambient,
    /// The evaluated top-level consts and the imported module
    /// environments, for the one kind of operation argument that is a
    /// compile-time *value* rather than a selector: `window`'s extents
    /// (ADR 0037 decision 3).
    ///
    /// The ambient above carries only *types*, so `si.minute` reaches an
    /// expression site as `time[real]` with its magnitude erased.  An
    /// extent has to be the magnitude, so the values travel separately.
    consts: BTreeMap<String, crate::consts::ConstValue>,
    modules: BTreeMap<String, &'static crate::modules::ModuleEnv>,
    /// The checked partitions, by name, for `require` (ADR 0050).  Their
    /// parts are bound in `bound` as `name.part`.
    partitions: BTreeMap<String, PartitionInfo>,
}

/// What `require` needs to know of a checked partition (ADR 0050): its
/// identity as a split, its parts in order (the first is the split's left
/// side), and its flow.
#[derive(Clone, Debug)]
pub struct PartitionInfo {
    pub id: SplitId,
    pub parts: Vec<String>,
    /// `(from, to)`: rows of part `from` may reach tables of part `to`.
    pub flow: BTreeSet<(String, String)>,
    /// The roots of the source.
    pub roots: BTreeSet<String>,
}

impl PartitionInfo {
    fn side_of(&self, part: &str) -> Option<Side> {
        match self.parts.iter().position(|p| p == part) {
            Some(0) => Some(Side::Left),
            Some(1) => Some(Side::Right),
            _ => None,
        }
    }

    fn part_at(&self, side: Side) -> &str {
        match side {
            Side::Left => &self.parts[0],
            Side::Right => &self.parts[1],
        }
    }

    fn flows(&self, from: &str, to: &str) -> bool {
        from == to || self.flow.contains(&(from.to_string(), to.to_string()))
    }
}

/// The table a pipeline position names: a source `name`, or a part
/// `partition.part` (ADR 0050), spelled with the dot.  `None` for any
/// other expression.
pub fn table_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Name(name) => Some(name.clone()),
        ExprKind::Member(inner, part) => match &inner.kind {
            ExprKind::Name(partition) => Some(format!("{partition}.{}", part.name)),
            _ => None,
        },
        _ => None,
    }
}

impl Sources {
    pub fn new() -> Self {
        Sources::default()
    }

    /// Add a store source, presented as a single table.
    pub fn with(mut self, name: &str, table: TableType) -> Self {
        self.bound.insert(name.to_string(), PipeTy::Table(table));
        self
    }

    /// Set the ambient value environment expression sites resolve against.
    pub fn with_ambient(mut self, ambient: crate::expr_check::Ambient) -> Self {
        self.ambient = ambient;
        self
    }

    /// Set the compile-time values an extent argument evaluates against
    /// (ADR 0037 decision 3, ADR 0030's const machinery).
    pub fn with_consts(
        mut self,
        consts: BTreeMap<String, crate::consts::ConstValue>,
        modules: BTreeMap<String, &'static crate::modules::ModuleEnv>,
    ) -> Self {
        self.consts = consts;
        self.modules = modules;
        self
    }

    /// Bind a name to any pipeline value (used by a view body's `let`, which may
    /// hold a `split` pair as well as a table).
    fn bind(&mut self, name: &str, pipe: PipeTy) {
        self.bound.insert(name.to_string(), pipe);
    }

    fn get(&self, name: &str) -> Option<&PipeTy> {
        self.bound.get(name)
    }

    /// Whether `name` is a source table, so a partition may divide it.
    pub fn table(&self, name: &str) -> Option<&TableType> {
        match self.bound.get(name) {
            Some(PipeTy::Table(t)) => Some(t),
            _ => None,
        }
    }

    /// Bind a checked partition: each part as the source `name.part`.
    pub fn with_partition(
        mut self,
        name: &str,
        info: PartitionInfo,
        parts: Vec<(String, TableType)>,
    ) -> Self {
        for (part, table) in parts {
            self.bound
                .insert(format!("{name}.{part}"), PipeTy::Table(table));
        }
        self.partitions.insert(name.to_string(), info);
        self
    }

    /// The diagnostic for a name that is not a bound source.
    fn unknown(&self, name: &str) -> String {
        if self.partitions.contains_key(name) {
            return format!(
                "`{name}` is a partition, not a table; read one of its parts, as `{name}.{}`",
                self.partitions[name].parts[0]
            );
        }
        if let Some((partition, part)) = name.split_once('.')
            && let Some(info) = self.partitions.get(partition)
        {
            let parts = info
                .parts
                .iter()
                .map(|p| format!("`{p}`"))
                .collect::<Vec<_>>()
                .join(", ");
            return format!("partition `{partition}` has no part `{part}`; its parts are {parts}");
        }
        let hint = suffix(name, self.bound.keys().cloned().collect::<Vec<_>>());
        format!("unknown source `{name}`{hint}")
    }
}

fn te(message: impl Into<String>, span: Span) -> TypeError {
    TypeError {
        message: message.into(),
        span,
    }
}

fn error(message: impl Into<String>, span: Span) -> Vec<TypeError> {
    vec![te(message, span)]
}

/// Type a pipeline expression, collecting all diagnostics.
pub fn type_pipeline(sources: &Sources, expr: &Expr) -> Result<PipeTy, Vec<TypeError>> {
    match &expr.kind {
        ExprKind::Name(name) => match sources.get(name) {
            Some(pipe) => Ok(pipe.clone()),
            None if sources.ambient.contains_key(name) => Err(error(
                format!("`{name}` is a constant, not a table"),
                expr.span,
            )),
            None => Err(error(sources.unknown(name), expr.span)),
        },
        // A part of a partition, `by_patient.train` (ADR 0050).
        ExprKind::Member(..) if table_name(expr).is_some() => {
            let name = table_name(expr).unwrap_or_default();
            match sources.get(&name) {
                Some(pipe) => Ok(pipe.clone()),
                None => Err(error(sources.unknown(&name), expr.span)),
            }
        }
        ExprKind::Tuple(items) if items.len() == 2 => {
            let a =
                type_pipeline(sources, &items[0]).and_then(|p| expect_table(p, items[0].span))?;
            let b =
                type_pipeline(sources, &items[1]).and_then(|p| expect_table(p, items[1].span))?;
            Ok(PipeTy::Pair(a, b))
        }
        ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
            let input = type_pipeline(sources, lhs)?;
            apply_application(sources, rhs, Some(input))
        }
        ExprKind::App(..) => apply_application(sources, expr, None),
        _ => Err(error("not a pipeline expression", expr.span)),
    }
}

/// Reset each output table's gradings to match its own scalar cardinality
/// (ADR 0024): the conservative rule for every operation without a
/// mechanized transport witness; see [`dispatch_op`].
fn sync_functional(output: PipeTy) -> PipeTy {
    match output {
        PipeTy::Table(mut t) => {
            t.sync_functional();
            PipeTy::Table(t)
        }
        PipeTy::Pair(mut a, mut b) => {
            a.sync_functional();
            b.sync_functional();
            PipeTy::Pair(a, b)
        }
    }
}

fn expect_table(pipe: PipeTy, span: Span) -> Result<TableType, Vec<TypeError>> {
    match pipe {
        PipeTy::Table(table) => Ok(table),
        PipeTy::Pair(..) => Err(error("expected a single table, found a pair", span)),
    }
}

/// Apply a pipeline operation to its input, whether the input arrived from the
/// left of a `|>` (`piped` is `Some`) or as the operation's trailing argument in
/// a bare application `op args data` (`piped` is `None`).  Both spellings
/// converge here, so a stage is checked identically either way (ADR 0018,
/// `docs/toolkit/01-application-checking.md`).
fn apply_application(
    sources: &Sources,
    op_expr: &Expr,
    piped: Option<PipeTy>,
) -> Result<PipeTy, Vec<TypeError>> {
    let (head, mut args) = flatten_app(op_expr);
    let ExprKind::Name(op) = &head.kind else {
        return Err(error("expected a pipeline operation", op_expr.span));
    };
    let input = match piped {
        Some(input) => input,
        None => {
            // Bare application: the piped input is the trailing argument.
            // Peeling it is sound only for a saturated stage; an unsaturated
            // form is partial application (ADR 0018, open question 2), not yet
            // supported.
            let Some(last) = args.pop() else {
                return Err(error("a pipeline operation needs an input", head.span));
            };
            type_pipeline(sources, last)?
        }
    };
    dispatch_op(sources, op, &args, input, head.span)
}

/// Dispatch a resolved pipeline operation to its handler.  Shared by the pipe
/// and bare-application forms via [`apply_application`].
fn dispatch_op(
    sources: &Sources,
    op: &str,
    args: &[&Expr],
    input: PipeTy,
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    // Reach is computed centrally (ADR 0048): every handler carries its
    // input's, and the rules below replace it, so one place holds them all.
    let before = match &input {
        PipeTy::Table(t) => (t.qualifiers.reach.clone(), None),
        PipeTy::Pair(a, b) => (a.qualifiers.reach.clone(), Some(b.qualifiers.reach.clone())),
    };
    let result = match op {
        "promote" => op_promote(input, args, span),
        "demote" => op_demote(input, args, span),
        "flat_map" => op_flat_map(sources, input, args, span),
        "map_bags" => op_map_bags(sources, input, args, span),
        "split" => op_split(sources, input, args, span),
        "union" => op_union(input, args, span),
        "lookup" => op_join(sources, input, args, span, JoinKind::Left),
        "lookup_total" => op_join(sources, input, args, span, JoinKind::Inner),
        "unpivot" => op_unpivot(input, args, span),
        "pivot" => op_pivot(input, args, span),
        "assume" => op_assume(input, args, span),
        "require" => op_require(sources, input, args, span),
        "completeness_check" => op_completeness_check(sources, input, args, span),
        "window" => op_window(sources, input, args, span),
        "closed" => op_closed(input, args, span),
        "last" => op_last(input, args, span),
        "dense" => op_dense(sources, input, args, span),
        other => {
            // TODO(ADR-0025): `map` is a deliberately vacant name. Give it a
            // pointed diagnostic ("no `map` in Mensura: `flat_map` receives a
            // row, `map_bags` receives the bag") instead of the generic
            // edit-distance suggestion below.
            const OPS: [&str; 17] = [
                "require",
                "promote",
                "demote",
                "flat_map",
                "map_bags",
                "split",
                "union",
                "lookup",
                "lookup_total",
                "unpivot",
                "pivot",
                "assume",
                "completeness_check",
                "window",
                "closed",
                "last",
                "dense",
            ];
            let hint = suffix(other, OPS.iter().map(|s| s.to_string()));
            Err(error(
                format!("unsupported operation `{other}`{hint}"),
                span,
            ))
        }
    }?;
    let result = propagate_reach(sources, op, args, before, result, span);
    // Gradings are transformed only where a witness backs the transform
    // (ADR 0024): the key moves derive cardinality from them, the
    // content-identity stages carry them, and `window` extends each of
    // them by its fresh key column, witnessed by `Mensura.window_functional`
    // (ADR 0037 decision 2).  Every other operation resets them to match
    // its own output cardinality, the conservative rule until the per-op
    // transport table is mechanized.
    let result = match op {
        "promote" | "demote" | "assume" | "require" | "completeness_check" | "window"
        | "closed" => result,
        // `dense` adds rows at fresh keys of the key it already has, so
        // every grading it was handed still holds (ADR 0038 decision 4's
        // fact is about the window column, and the gradings are what let
        // the subsequent `demote` re-derive its cardinality).
        "dense" => result,
        _ => sync_functional(result),
    };
    // The two grid facts of ADR 0038 each have one producer and one
    // consumer, one stage apart, so they are cleared centrally rather than
    // at each site: `map_bags` records which columns a single combiner
    // produced, `dense` reads them and records the completed grid, and
    // `demote` consumes that grid and clears it itself.  The
    // content-identity stages carry both, having changed nothing either
    // fact speaks about.
    Ok(match op {
        "map_bags" | "assume" | "require" | "completeness_check" | "dense" | "demote" => result,
        _ => clear_grid_facts(result),
    })
}

/// The identity of a `split` site: its stage's source position, which
/// lineage and reach share.
fn split_id(span: Span) -> SplitId {
    SplitId(span.start as u32)
}

fn key_columns(table: &TableType) -> Vec<String> {
    table.content.key.iter().map(|c| c.name.clone()).collect()
}

/// Replace the output's reach by the rule of ADR 0048 for `op`, from the
/// reach of its input (`before`, two for a pair) and of the table it names,
/// for `lookup`, `lookup_total`, and `dense`.  The handler has already
/// checked the stage, so a lookup that fails here cannot happen; the
/// fallbacks keep the function total rather than assert it.
fn propagate_reach(
    sources: &Sources,
    op: &str,
    args: &[&Expr],
    before: (Reach, Option<Reach>),
    output: PipeTy,
    span: Span,
) -> PipeTy {
    let (input, second) = before;
    let named = |arg: Option<&&Expr>| {
        arg.and_then(|a| table_name(a))
            .and_then(|name| sources.table(&name).map(|t| t.qualifiers.reach.clone()))
    };
    match output {
        PipeTy::Pair(mut a, mut b) => {
            // `assume { confined }` set its sides itself; `split` is the
            // only other stage that yields a pair.
            if op == "split" {
                let reads = match args {
                    [arg] => match &arg.kind {
                        ExprKind::Lambda { params, body, .. } if params.len() == 1 => {
                            key_reads(&params[0].name, body, &key_columns(&a))
                        }
                        _ => BTreeSet::new(),
                    },
                    _ => BTreeSet::new(),
                };
                let (left, right) = input.split(split_id(span), reads);
                a.qualifiers.reach = left;
                b.qualifiers.reach = right;
                a.qualifiers.reach.mark_widened(span);
                b.qualifiers.reach.mark_widened(span);
            }
            PipeTy::Pair(a, b)
        }
        PipeTy::Table(mut t) => {
            let shape = Shape {
                key: t.key_names(),
                columns: t
                    .content
                    .key
                    .iter()
                    .chain(&t.content.columns)
                    .map(|c| c.name.clone())
                    .collect(),
            };
            t.qualifiers.reach = match op {
                "union" => Reach::union(&input, second.as_ref().unwrap_or(&input), &shape),
                "lookup" | "lookup_total" => {
                    let right = named(args.first()).unwrap_or_default();
                    // Aligned only for a one-label record `(.g = k.f)`
                    // (ADR 0051 decision 5); wider keys stay unaligned.
                    let projected = match args.get(1).map(|a| &a.kind) {
                        Some(ExprKind::Lambda { params, body, .. }) if params.len() == 2 => {
                            match &body.kind {
                                ExprKind::Record(items) => match items.as_slice() {
                                    [RecordItem::Field(f)] => single_projection(
                                        &params[0].name,
                                        &f.value,
                                        &key_columns(&t),
                                    ),
                                    _ => None,
                                },
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    Reach::lookup(&input, &right, projected.as_deref(), &shape)
                }
                "dense" => {
                    let population = named(args.get(1)).unwrap_or_default();
                    // The handler matched the population's key to these
                    // fields positionally (`population_matches`).
                    let window = match args.first().map(|a| &a.kind) {
                        Some(ExprKind::Name(w)) => w.as_str(),
                        _ => "",
                    };
                    let pop_key = args
                        .get(1)
                        .and_then(|a| table_name(a))
                        .and_then(|name| sources.table(&name).map(key_columns))
                        .unwrap_or_default();
                    let residual: Vec<(String, String)> = key_columns(&t)
                        .into_iter()
                        .filter(|c| c != window)
                        .zip(pop_key)
                        .collect();
                    Reach::dense(&input, &population, &residual, &shape)
                }
                // `require` checks facts and passes its input through.
                "require" => input,
                _ => input.unary(op, &shape),
            };
            t.qualifiers.reach.mark_widened(span);
            PipeTy::Table(t)
        }
    }
}

/// Drop the completed-grid and single-fold facts (ADR 0038), the
/// conservative rule for every operation between their producer and their
/// consumer; see [`dispatch_op`].
fn clear_grid_facts(output: PipeTy) -> PipeTy {
    fn clear(table: &mut TableType) {
        table.qualifiers.rectangles.clear();
        table.qualifiers.reductions.clear();
    }
    match output {
        PipeTy::Table(mut t) => {
            clear(&mut t);
            PipeTy::Table(t)
        }
        PipeTy::Pair(mut a, mut b) => {
            clear(&mut a);
            clear(&mut b);
            PipeTy::Pair(a, b)
        }
    }
}

#[derive(Clone, Copy)]
enum JoinKind {
    Left,
    Inner,
}

/// `lookup` / `lookup_total right |k, r| (.f = ...)` (section 6.4, Tier A): join a fixed
/// right table by a key over the left row. Adds the right table's non-key
/// columns; `lookup` makes them optional, `lookup_total` keeps their totality.
/// A `singletons` right table preserves cardinality and the left's
/// completeness; a `bag` right table multiplies rows in, so the result is a
/// `bag`, whole only where both sides' fibers are. Lineage is preserved. `lookup`
/// never drops a row, so it carries `exhaustive` (`lookup_exhaustive`);
/// `lookup_total` can drop unmatched rows out of a fiber, destroying it
/// (ADR 0020 section 2).
fn op_join(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
    kind: JoinKind,
) -> Result<PipeTy, Vec<TypeError>> {
    let left = expect_table(input, span)?;
    let [right_arg, key_arg] = args else {
        return Err(error("a join expects a right table and a key lambda", span));
    };
    let Some(right_name) = table_name(right_arg) else {
        return Err(error(
            "a join's right side must be a source name",
            right_arg.span,
        ));
    };
    let right_name = &right_name;
    let right = match sources.get(right_name) {
        Some(PipeTy::Table(t)) => t,
        Some(PipeTy::Pair(..)) => {
            return Err(error(
                format!("`{right_name}` is a pair of tables, not a single join target"),
                right_arg.span,
            ));
        }
        None => {
            let message = if sources.partitions.contains_key(right_name) || right_name.contains('.')
            {
                sources.unknown(right_name)
            } else {
                format!("unknown source `{right_name}`")
            };
            return Err(error(message, right_arg.span));
        }
    };
    let (params, body) = lambda_params(&[key_arg], "join", 2, key_arg.span)?;
    let ctx = Context::row(&sources.ambient, params[0], params[1], &left);
    let key_ty = type_key(&ctx, body)?;
    check_join_key(&key_ty, right_name, right, body.span)?;

    let mut columns = left.content.columns.clone();
    let mut totality = left.qualifiers.totality.clone();
    let mut errs = Vec::new();
    for rc in &right.content.columns {
        let clash = columns.iter().any(|c| c.name == rc.name)
            || left.content.key.iter().any(|c| c.name == rc.name);
        if clash {
            errs.push(te(
                format!("join would duplicate column `{}`", rc.name),
                right_arg.span,
            ));
            continue;
        }
        columns.push(rc.clone());
        let optional = match kind {
            JoinKind::Left => true,
            JoinKind::Inner => right.qualifiers.totality.is_optional(&rc.name),
        };
        if optional {
            totality.mark_optional(rc.name.clone());
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }

    // A bag on the right adds one output row per match (`lookup` in
    // `Mensura.Core.Ops`), so the result is a bag, and a fiber is whole
    // only when the left fiber and the right bags it gathers are whole.  A
    // `singletons` table's fibers are whole trivially.
    let whole = |t: &TableType| {
        t.qualifiers.completeness == Completeness::Complete
            || t.qualifiers.cardinality == Cardinality::Singletons
    };
    let (cardinality, completeness) = match right.qualifiers.cardinality {
        Cardinality::Singletons => (left.qualifiers.cardinality, left.qualifiers.completeness),
        Cardinality::Bag if whole(&left) && whole(right) => {
            (Cardinality::Bag, Completeness::Complete)
        }
        Cardinality::Bag => (Cardinality::Bag, Completeness::Incomplete),
    };

    Ok(PipeTy::Table(TableType {
        content: Content {
            key: left.content.key,
            columns,
        },
        qualifiers: Qualifiers {
            cardinality,
            totality,
            completeness,
            exhaustive: match kind {
                JoinKind::Left => left.qualifiers.exhaustive,
                JoinKind::Inner => Exhaustive::new(),
            },
            functional: Functional::new(),
            arranged: Arranged::Unclaimed,
            // A join is not content-identity in ADR 0024's sense (it
            // widens the row and, for the inner form, can drop one), so
            // the window facts and the source's intake contracts are reset
            // conservatively (ADR 0037 decision 2).
            windows: Windows::none(),
            rectangles: Rectangles::new(),
            reductions: Reductions::new(),
            contracts: Vec::new(),
            lineage: left.qualifiers.lineage,
            // Set by `dispatch_op` from both inputs (ADR 0048).
            reach: left.qualifiers.reach,
        },
    }))
}

/// A lookup key is a labelled record whose flattened fields are exactly the
/// right table's key columns, each total and of that column's domain
/// (ADR 0051).  A unit reference is such a record already, and so is the
/// left key `k` when the two keys share their field names.
fn check_join_key(
    key_ty: &Ty,
    right_name: &str,
    right: &TableType,
    span: Span,
) -> Result<(), Vec<TypeError>> {
    let mut fields: Vec<&str> = Vec::new();
    for c in &right.content.key {
        let head = c.name.split('.').next().unwrap_or(&c.name);
        if !fields.contains(&head) {
            fields.push(head);
        }
    }
    let listed = fields
        .iter()
        .map(|f| format!("`{f}`"))
        .collect::<Vec<_>>()
        .join(", ");
    // ADR 0051 decision 1: the bare single value is withdrawn.
    let Ty::Record(_) = key_ty else {
        let record = fields
            .iter()
            .map(|f| format!(".{f} = ..."))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(error(
            format!(
                "a lookup key is a record naming the key fields of `{right_name}`: \
                 write `({record})`"
            ),
            span,
        ));
    };
    let mut given = BTreeMap::new();
    let mut errs = Vec::new();
    flatten_key(key_ty, "", &mut given, &mut errs, span);

    let columns: BTreeMap<&str, &ColumnType> = right
        .content
        .key
        .iter()
        .map(|c| (c.name.as_str(), &c.domain))
        .collect();
    let mut extra = false;
    for (path, (domain, opt)) in &given {
        match columns.get(path.as_str()) {
            None => {
                extra = true;
                errs.push(te(
                    format!(
                        "`{right_name}` has no key field `{path}`; its key fields \
                         are {listed}"
                    ),
                    span,
                ));
            }
            Some(want) if *want != domain => {
                let (want, got) = (domain_name(want), domain_name(domain));
                let article = if got.starts_with(['a', 'e', 'i', 'o', 'u']) {
                    "an"
                } else {
                    "a"
                };
                errs.push(te(
                    format!(
                        "`{path}` is a `{want}` key field of `{right_name}`, but the \
                         record gives {article} `{got}`"
                    ),
                    span,
                ))
            }
            Some(_) if *opt == Optionality::Optional => errs.push(te(
                format!(
                    "`{path}` of the key record may be missing, and a missing value \
                     matches nothing; discharge it with `??` before the lookup"
                ),
                span,
            )),
            Some(_) => {}
        }
    }
    let mut reported: Vec<&str> = Vec::new();
    for c in &right.content.key {
        if given.contains_key(&c.name) {
            continue;
        }
        let head = c.name.split('.').next().unwrap_or(&c.name);
        if reported.contains(&head) {
            continue;
        }
        reported.push(head);
        // ADR 0051 decision 3: no prefix match; a plain column can be
        // demoted on the right instead, which makes the bag visible.
        let message = if !extra && head == c.name && !given.is_empty() {
            format!(
                "`{head}` is part of the key of `{right_name}`: name it in the \
                 key record, or `demote {head}` on `{right_name}` first to look \
                 up every row that shares the other key fields"
            )
        } else {
            format!("the key record is missing `{head}`, a key field of `{right_name}`")
        };
        errs.push(te(message, span));
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

/// Type a lookup key: a record literal field by field (its spreads
/// elaborated as in a `flat_map` row), anything else as a value.
fn type_key(ctx: &Context, expr: &Expr) -> Result<Ty, Vec<TypeError>> {
    let ExprKind::Record(items) = &expr.kind else {
        return type_expr(ctx, expr);
    };
    let mut fields = BTreeMap::new();
    let mut errs = Vec::new();
    for field in elaborate_record(ctx, items)? {
        match field {
            Elaborated::Field(f) => match type_key(ctx, &f.value) {
                Ok(ty) => {
                    fields.insert(f.name.name.clone(), ty);
                }
                Err(e) => errs.extend(e),
            },
            Elaborated::Spread {
                name,
                value: (ty, _),
            } => {
                fields.insert(name, ty);
            }
        }
    }
    if errs.is_empty() {
        Ok(Ty::Record(fields))
    } else {
        Err(errs)
    }
}

/// Flatten a key record to its dotted value fields, as a compound key
/// flattens to dotted columns.
fn flatten_key(
    ty: &Ty,
    prefix: &str,
    out: &mut BTreeMap<String, (ColumnType, Optionality)>,
    errs: &mut Vec<TypeError>,
    span: Span,
) {
    match ty {
        Ty::Record(fields) => {
            for (name, t) in fields {
                let path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                flatten_key(t, &path, out, errs, span);
            }
        }
        Ty::Value { domain, opt } => {
            out.insert(prefix.to_string(), (domain.clone(), *opt));
        }
        _ => errs.push(te(
            format!("`{prefix}` of the key record is not a single value"),
            span,
        )),
    }
}

/// `flat_map |k, r| collection` (section 6.1, Tier A, ADR 0015): the formal row
/// multiset. The body yields a collection of value rows (`( )` empty drops, a
/// bare row keeps, `(a, b)` expands, an `if` filters or branches). The non-key
/// columns are the collection's row schema; the key is preserved; cardinality
/// is the maximum collection size (`<= 1` keeps the input bound, `>= 2` is a
/// `Bag`). A body that can drop (some branch yields fewer rows than it was
/// given) may leave holes in a fiber, so it forfeits `exhaustive`; a provably
/// non-dropping body carries it (`map_exhaustive`, ADR 0020 section 2).
fn op_flat_map(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let table = expect_table(input, span)?;
    let (params, body) = lambda_params(args, "flat_map", 2, span)?;
    let ctx = Context::row(&sources.ambient, params[0], params[1], &table);
    let (schema, sizes) = row_collection(&ctx, body, &table)?;
    let Some(schema) = schema else {
        return Err(error(
            "a `flat_map` body that always drops the row cannot infer the output \
             columns; keep at least one row in some branch",
            body.span,
        ));
    };
    let (columns, totality) = schema_to_content(schema);
    let cardinality = if sizes.max <= 1 {
        table.qualifiers.cardinality
    } else {
        Cardinality::Bag
    };
    let exhaustive = if sizes.min >= 1 {
        table.qualifiers.exhaustive
    } else {
        Exhaustive::new()
    };
    Ok(PipeTy::Table(TableType {
        content: Content {
            key: table.content.key,
            columns,
        },
        qualifiers: Qualifiers {
            cardinality,
            totality,
            completeness: table.qualifiers.completeness,
            exhaustive,
            functional: Functional::new(),
            arranged: Arranged::Unclaimed,
            // The body computes a fresh row, so neither a window grid nor
            // an intake contract survives (ADR 0037 decision 2).
            windows: Windows::none(),
            rectangles: Rectangles::new(),
            reductions: Reductions::new(),
            contracts: Vec::new(),
            lineage: table.qualifiers.lineage,
            reach: table.qualifiers.reach,
        },
    }))
}

/// The collection-size bounds of a `flat_map` body: how few and how many output
/// rows one input row can yield.
#[derive(Clone, Copy)]
struct SizeBounds {
    min: usize,
    max: usize,
}

/// One column of a `flat_map` output row, before it becomes table content.
struct RowColumn {
    name: String,
    domain: ColumnType,
    opt: Optionality,
}

/// The shared schema of the value rows a `flat_map` body yields.
type RowSchema = Vec<RowColumn>;

/// Type a `flat_map` body as a collection of value rows (ADR 0015), returning the
/// shared row schema (or `None` if the body always drops) and the collection's
/// size bounds. `( )` is empty (0), `(a, b, ...)` expands (n), an `if`
/// branches (the bounds join), and any other body is a single row (1).
fn row_collection(
    ctx: &Context,
    body: &Expr,
    input: &TableType,
) -> Result<(Option<RowSchema>, SizeBounds), Vec<TypeError>> {
    match &body.kind {
        ExprKind::Tuple(items) => {
            if items.is_empty() {
                return Ok((None, SizeBounds { min: 0, max: 0 }));
            }
            let mut errs = Vec::new();
            let mut schema: Option<RowSchema> = None;
            for item in items {
                match single_row_schema(ctx, item, input) {
                    Ok(s) => {
                        schema = match schema {
                            None => Some(s),
                            Some(prev) => match unify_row_schema(&prev, &s, item.span) {
                                Ok(merged) => Some(merged),
                                Err(e) => {
                                    errs.extend(e);
                                    Some(prev)
                                }
                            },
                        };
                    }
                    Err(e) => errs.extend(e),
                }
            }
            if !errs.is_empty() {
                return Err(errs);
            }
            Ok((
                schema,
                SizeBounds {
                    min: items.len(),
                    max: items.len(),
                },
            ))
        }
        ExprKind::If { cond, then, els } => {
            let mut errs = require_known_bool(ctx, cond);
            let then_rc = row_collection(ctx, then, input);
            let els_rc = row_collection(ctx, els, input);
            let then_rc = match then_rc {
                Ok(rc) => Some(rc),
                Err(e) => {
                    errs.extend(e);
                    None
                }
            };
            let els_rc = match els_rc {
                Ok(rc) => Some(rc),
                Err(e) => {
                    errs.extend(e);
                    None
                }
            };
            let (Some((then_schema, then_size)), Some((els_schema, els_size))) = (then_rc, els_rc)
            else {
                return Err(errs);
            };
            if !errs.is_empty() {
                return Err(errs);
            }
            // A `( )` branch adopts the other branch's schema.
            let schema = match (then_schema, els_schema) {
                (Some(a), Some(b)) => Some(unify_row_schema(&a, &b, body.span)?),
                (Some(a), None) => Some(a),
                (None, Some(b)) => Some(b),
                (None, None) => None,
            };
            Ok((
                schema,
                SizeBounds {
                    min: then_size.min.min(els_size.min),
                    max: then_size.max.max(els_size.max),
                },
            ))
        }
        _ => Ok((
            Some(single_row_schema(ctx, body, input)?),
            SizeBounds { min: 1, max: 1 },
        )),
    }
}

/// A spread field awaiting its column: the operand's field type and the
/// spread's span, for diagnostics.
type SpreadField = (Ty, Span);

/// Type the spread operands of a record body to their ordered top-level
/// fields (ADR 0043 decision 1), one list per spread in item order.  An
/// operand must be a path to a record: the row `r` or key `k`, the fiber
/// `b`, or a unit-reference group inside one (`...r.course`).
fn spread_operands(
    ctx: &Context,
    items: &[RecordItem],
) -> Result<Vec<Vec<(String, SpreadField)>>, Vec<TypeError>> {
    let mut out = Vec::new();
    let mut errs = Vec::new();
    for item in items {
        let RecordItem::Spread { value, span } = item else {
            continue;
        };
        if spread_path(value).is_none() {
            errs.push(te(
                "a spread takes a path to a record: a lambda parameter (`...r`, \
                 `...b`) or a unit-reference group inside one (`...r.course`)",
                value.span,
            ));
            continue;
        }
        match type_expr(ctx, value) {
            Err(e) => errs.extend(e),
            Ok(Ty::Record(fields) | Ty::Rows(fields)) => out.push(
                fields
                    .into_iter()
                    .map(|(name, ty)| (name, (ty, *span)))
                    .collect(),
            ),
            Ok(_) => errs.push(te(
                "a spread expands a record's fields, and this is a single value; \
                 set it as a field (`.name = ...`) instead",
                value.span,
            )),
        }
    }
    if errs.is_empty() { Ok(out) } else { Err(errs) }
}

/// Elaborate a record body against its typed spreads (ADR 0043), reporting
/// every collision the override rule leaves.
fn elaborate_record<'a>(
    ctx: &Context,
    items: &'a [RecordItem],
) -> Result<Vec<Elaborated<'a, SpreadField>>, Vec<TypeError>> {
    let spreads = spread_operands(ctx, items)?;
    elaborate(items, spreads).map_err(|clashes| {
        clashes
            .iter()
            .map(|c: &Clash| te(c.message(), c.span()))
            .collect()
    })
}

/// Whether a record field named `name` would set a key column: the column
/// itself, or the group of a compound key's dotted columns (ADR 0032).
fn names_key_column(key: &[Column], name: &str) -> bool {
    key.iter().any(|c| c.name == name) || is_group_prefix(key, name)
}

/// Type one value row of a `flat_map` body: a record literal `(.a = ...)` or a value
/// row (e.g. the parameter `r`). Anything else is not a row.  A record's
/// spreads are elaborated first (ADR 0043), so what is typed below is an
/// ordinary record body.
fn single_row_schema(
    ctx: &Context,
    expr: &Expr,
    input: &TableType,
) -> Result<RowSchema, Vec<TypeError>> {
    match &expr.kind {
        ExprKind::Record(items) => {
            let fields = elaborate_record(ctx, items)?;
            let mut schema = Vec::new();
            let mut errs = Vec::new();
            for field in fields {
                let (name, span) = match &field {
                    Elaborated::Field(f) => (f.name.name.clone(), f.name.span),
                    Elaborated::Spread {
                        name,
                        value: (_, span),
                    } => (name.clone(), *span),
                };
                if names_key_column(&input.content.key, &name) {
                    errs.push(te(
                        format!("a `flat_map` row may not set the key column `{name}`"),
                        span,
                    ));
                    continue;
                }
                let (ty, value_span) = match field {
                    Elaborated::Field(f) => match type_expr(ctx, &f.value) {
                        Err(e) => {
                            errs.extend(e);
                            continue;
                        }
                        Ok(ty) => (ty, f.value.span),
                    },
                    // A unit-reference group forwards whole and re-flattens
                    // to its dotted columns, as a bare `r` does.
                    Elaborated::Spread {
                        value: (Ty::Record(sub), _),
                        ..
                    } => {
                        flatten_row_fields(name, sub, &mut schema);
                        continue;
                    }
                    Elaborated::Spread {
                        value: (ty, span), ..
                    } => (ty, span),
                };
                match column_of(&ty) {
                    Some((domain, opt)) => schema.push(RowColumn { name, domain, opt }),
                    None => errs.push(te(
                        format!("field `{name}` is not a single value"),
                        value_span,
                    )),
                }
            }
            if errs.is_empty() {
                Ok(schema)
            } else {
                Err(errs)
            }
        }
        _ => match type_expr(ctx, expr)? {
            Ty::Record(fields) => {
                let mut schema = Vec::new();
                flatten_row_fields(String::new(), fields, &mut schema);
                Ok(schema)
            }
            _ => Err(error(
                "a `flat_map` body must yield rows: a record `(.a = ...)`, the value \
                 row `r`, `( )` to drop, or `(a, b)` to expand",
                expr.span,
            )),
        },
    }
}

/// Flatten a (possibly nested) row record back into dotted row columns
/// (ADR 0032): a unit-reference group forwarded whole becomes its flattened
/// columns again.  Recursing in map order yields the flat names already
/// sorted, because `.` orders below every identifier character; this is the
/// order the evaluator's whole-row rule uses.  Fields that are not single
/// values (and not groups) are dropped, as the flat arm always did.
fn flatten_row_fields(prefix: String, fields: BTreeMap<String, Ty>, out: &mut Vec<RowColumn>) {
    for (name, ty) in fields {
        let full = if prefix.is_empty() {
            name
        } else {
            format!("{prefix}.{name}")
        };
        match ty {
            Ty::Record(sub) => flatten_row_fields(full, sub, out),
            other => {
                if let Some((domain, opt)) = column_of(&other) {
                    out.push(RowColumn {
                        name: full,
                        domain,
                        opt,
                    });
                }
            }
        }
    }
}

/// Unify two row schemas (the branches of an `if` or the items of an expanding
/// collection): the same columns at the same domains, in any order (ADR 0043
/// decision 4); a column optional in either side is optional in the result,
/// which lists the columns in `a`'s order. A mismatch is a located error.
fn unify_row_schema(a: &RowSchema, b: &RowSchema, span: Span) -> Result<RowSchema, Vec<TypeError>> {
    if a.len() != b.len() {
        return Err(error(
            "a `flat_map` collection's rows must share one schema (column count differs)",
            span,
        ));
    }
    let mut merged = Vec::with_capacity(a.len());
    for ca in a {
        let cb = b.iter().find(|cb| cb.name == ca.name);
        let Some(cb) = cb.filter(|cb| cb.domain == ca.domain) else {
            return Err(error(
                "a `flat_map` collection's rows must share one schema (a column differs)",
                span,
            ));
        };
        let opt = if ca.opt == Optionality::Optional || cb.opt == Optionality::Optional {
            Optionality::Optional
        } else {
            Optionality::Total
        };
        merged.push(RowColumn {
            name: ca.name.clone(),
            domain: ca.domain.clone(),
            opt,
        });
    }
    Ok(merged)
}

/// Lower a row schema into table content columns and their totality.
fn schema_to_content(schema: RowSchema) -> (Vec<Column>, Totality) {
    let mut columns = Vec::with_capacity(schema.len());
    let mut totality = Totality::all_total();
    for c in schema {
        if c.opt == Optionality::Optional {
            totality.mark_optional(c.name.clone());
        }
        columns.push(Column {
            name: c.name,
            domain: c.domain,
        });
    }
    (columns, totality)
}

/// Require an expression to be a *total* boolean (an `if` condition): the
/// branching boundary of ADR 0039 decision 3.
fn require_known_bool(ctx: &Context, cond: &Expr) -> Vec<TypeError> {
    match type_expr(ctx, cond) {
        Err(e) => e,
        Ok(Ty::Value {
            domain: ColumnType::Bool,
            opt: Optionality::Total,
        }) => Vec::new(),
        Ok(Ty::Value {
            domain: ColumnType::Bool,
            opt: Optionality::Optional,
        }) => error(
            // ADR 0039.
            "an `if` condition may be missing; state the absent-row policy \
             with `?? true` or `?? false`",
            cond.span,
        ),
        Ok(_) => error("an `if` condition must be a known boolean", cond.span),
    }
}

/// `map_bags |k, b| record` (section 6.2, Tier A): transform each group. The
/// result cardinality is **inferred from the return**: all single-valued fields
/// are the aggregate shape (one row per key, `Singletons`); bag-valued fields are
/// the window shape (one output row per input row, `Bag`). A **reducing** body
/// (the aggregate shape) folds each key's bag, which is silently wrong on a
/// partial bag, so it demands completeness over the current key (ADR 0023);
/// at a `Singletons` input the obligation discharges trivially, since a
/// present key's single row is the identity's whole fiber
/// (`fiberCompleteWrt_of_functional`). The key and lineage are preserved.
/// Completeness is carried through: sound for today's bodies because both
/// shapes emit at least one output row per present fiber, but a property of
/// the body language, not of `map_bags` (no named preservation lemma yet;
/// open question in `docs/language/07-pipelines.md`). `exhaustive` is
/// carried on the same non-emptying grounds (one output row per present key
/// in the aggregate shape, one per input row in the window shape, so no
/// fiber loses a row; `fiberMap_exhaustive`, with `aggregate_exhaustive`
/// the aggregate-shape special case).
fn op_map_bags(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let table = expect_table(input, span)?;
    let (params, body) = lambda_params(args, "map_bags", 2, span)?;
    let ctx = Context::bag(&sources.ambient, params[0], params[1], &table);
    let (columns, totality, cardinality, reductions) =
        bag_record_content(&ctx, body, &table.content.key)?;
    if cardinality == Cardinality::Singletons
        && table.qualifiers.cardinality == Cardinality::Bag
        && table.qualifiers.completeness != Completeness::Complete
    {
        return Err(error(
            "a reducing `map_bags` needs completeness over the current key (a \
             fold over a partial bag is silently wrong); establish it with \
             `completeness_check { ... }` or `assume { complete }` first, \
             after any `demote` (the fact does not survive a key coarsening)",
            span,
        ));
    }
    Ok(PipeTy::Table(TableType {
        content: Content {
            key: table.content.key,
            columns,
        },
        qualifiers: Qualifiers {
            cardinality,
            totality,
            completeness: table.qualifiers.completeness,
            exhaustive: table.qualifiers.exhaustive,
            functional: Functional::new(),
            arranged: Arranged::Unclaimed,
            // The grid facts cross this stage, because `dense` runs after
            // the reduction by construction (ADR 0038 decision 1) and needs
            // the stride and the bound.  What does *not* survive is the
            // point column the fact names: the attributes are computed from
            // the fiber, so `closed`, whose whole test is over the point,
            // demands it downstream and finds it gone.
            windows: table.qualifiers.windows.clone(),
            rectangles: Rectangles::new(),
            // Which columns a single combiner produced, for `dense` to
            // read an identity from (ADR 0038 decision 2).
            reductions,
            contracts: Vec::new(),
            lineage: table.qualifiers.lineage,
            reach: table.qualifiers.reach,
        },
    }))
}

/// Type a `map_bags` record body into columns, totality, the result
/// cardinality, and the single-fold columns (section 6.2). Single-valued
/// fields are aggregates (`Singletons`); bag-valued fields are window values
/// (`Bag`); a mix of the two is rejected.
///
/// The fourth output is ADR 0038 decision 2's recognition, done here because
/// here is where the field's defining expression is in hand: a stage
/// downstream sees columns and cannot ask what produced one.
fn bag_record_content(
    ctx: &Context,
    body: &Expr,
    key: &[Column],
) -> Result<(Vec<Column>, Totality, Cardinality, Reductions), Vec<TypeError>> {
    let ExprKind::Record(items) = &body.kind else {
        return Err(error("`map_bags`'s lambda must return a record", body.span));
    };
    let fields = elaborate_record(ctx, items)?;
    if fields.is_empty() {
        return Err(error(
            "`map_bags`'s record needs at least one field",
            body.span,
        ));
    }
    let has_spread = items
        .iter()
        .any(|item| matches!(item, RecordItem::Spread { .. }));
    // Each output column with its type, the span a diagnostic points at,
    // and, for an explicit field, the expression that defines it.  A spread
    // of the fiber contributes bag-valued fields (`...b` is `.x = b.x` per
    // column, ADR 0043 decision 2), and a group among them forwards whole
    // as its dotted columns.
    let mut leaves: Vec<(String, Ty, Span, Option<&Expr>)> = Vec::new();
    let mut errs = Vec::new();
    for field in fields {
        let (name, span) = match &field {
            Elaborated::Field(f) => (f.name.name.clone(), f.name.span),
            Elaborated::Spread {
                name,
                value: (_, span),
            } => (name.clone(), *span),
        };
        // The key is preserved, so the record may not set it: without this
        // an explicit `.machine = k.machine` (or a `...k`) duplicated the
        // key column.
        if names_key_column(key, &name) {
            errs.push(te(
                format!("a `map_bags` record may not set the key column `{name}`"),
                span,
            ));
            continue;
        }
        match field {
            Elaborated::Field(f) => match type_expr(ctx, &f.value) {
                Err(e) => errs.extend(e),
                Ok(ty) => leaves.push((name, ty, f.value.span, Some(&f.value))),
            },
            Elaborated::Spread {
                value: (ty, span), ..
            } => flatten_group(name, ty, span, &mut leaves),
        }
    }
    let mut columns = Vec::new();
    let mut totality = Totality::all_total();
    let mut reductions = Reductions::new();
    let mut saw_aggregate = false;
    let mut saw_window = false;
    for (name, ty, span, value) in leaves {
        match ty {
            Ty::Bag { domain, opt } => {
                saw_window = true;
                if opt == Optionality::Optional {
                    totality.mark_optional(name.clone());
                }
                columns.push(Column { name, domain });
            }
            ty => match column_of(&ty) {
                Some((domain, opt)) => {
                    saw_aggregate = true;
                    if opt == Optionality::Optional {
                        totality.mark_optional(name.clone());
                    }
                    if let Some(op) = value.and_then(|v| field_reduction(ctx, v)) {
                        reductions.insert(name.clone(), op);
                    }
                    columns.push(Column { name, domain });
                }
                // The fiber gets its own wording: a bare `b` is the single
                // most likely way to land here, and the fix (project,
                // count, or spread) is worth naming (ADR 0031, Decision 1).
                None if matches!(ty, Ty::Rows(_)) => errs.push(te(
                    format!(
                        "field `{name}` is a bag of rows; project a column \
                         (`b.name`), count the group (`#b`), or spread its \
                         columns (`...b`)"
                    ),
                    span,
                )),
                // A descending marker is an order annotation, not a value, so
                // it names its own home rather than reporting a bare "not a
                // value" (ADR 0031, Decision 7).
                None if matches!(ty, Ty::Desc(_)) => errs.push(te(
                    format!(
                        "field `{name}` is a descending marker, which orders a \
                         scan's key and is never stored; drop the `desc`, or \
                         move it into the order key"
                    ),
                    span,
                )),
                None => errs.push(te(format!("field `{name}` is not a value or a bag"), span)),
            },
        }
    }
    if saw_aggregate && saw_window {
        // A spread of the fiber is window-valued, and beside an aggregate it
        // is the first thing people reach for to keep the other columns, so
        // the diagnostic says why that cannot work (ADR 0043 decision 2).
        let hint = if has_spread {
            "; a spread `...b` contributes window values (one per input row), \
             so it cannot sit beside an aggregate, and keeping a column that \
             is constant within the group needs a reducer over it"
        } else {
            ""
        };
        errs.push(te(
            format!(
                "a `map_bags` record must be all aggregates (one row per key) or \
                 all window values (a bag), not a mix{hint}"
            ),
            body.span,
        ));
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    let cardinality = if saw_window {
        Cardinality::Bag
    } else {
        Cardinality::Singletons
    };
    Ok((columns, totality, cardinality, reductions))
}

/// Flatten one spread field of a `map_bags` record into its leaves: a
/// unit-reference group (a record, of bags when it comes from the fiber)
/// becomes its dotted columns, in map order as [`flatten_row_fields`] does.
fn flatten_group(
    name: String,
    ty: Ty,
    span: Span,
    out: &mut Vec<(String, Ty, Span, Option<&Expr>)>,
) {
    match ty {
        Ty::Record(sub) => {
            for (field, ty) in sub {
                flatten_group(format!("{name}.{field}"), ty, span, out);
            }
        }
        ty => out.push((name, ty, span, None)),
    }
}

/// `split |k| pred` (section 6.5, Tier A): route each key to one side of a pair
/// by a predicate over the key. Adds sibling lineage tags; content, cardinality,
/// and completeness are unchanged on both sides. `exhaustive` is destroyed on
/// both sides: the predicate reads the full key, so it can send two variants of
/// the same residual fiber to different sides (`split_not_exhaustive`,
/// ADR 0020 section 2).
fn op_split(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let table = expect_table(input, span)?;
    let (params, body) = lambda_params(args, "split", 1, span)?;
    let ctx = Context::key(&sources.ambient, params[0], &table);
    if !matches!(
        type_expr(&ctx, body)?,
        Ty::Value {
            domain: ColumnType::Bool,
            opt: Optionality::Total,
        }
    ) {
        return Err(error(
            "`split`'s predicate must be a known boolean",
            body.span,
        ));
    }
    let (left, right) = table.qualifiers.lineage.split(split_id(span));
    Ok(PipeTy::Pair(
        split_side(&table, left),
        split_side(&table, right),
    ))
}

/// `union` (section 6.5, Tier A): the union of a pair of tables of the same
/// schema, the same columns in any order (ADR 0043 decision 4); the result
/// lists them in the first table's order. Cardinality is `Singletons` iff both inputs are and their lineages
/// are disjoint, else `Bag`; completeness holds iff both inputs are complete;
/// `exhaustive` holds where both inputs carry it (a union of full fibers is
/// full, `bind_exhaustive`); the lineage tag-sets union.
fn op_union(input: PipeTy, args: &[&Expr], span: Span) -> Result<PipeTy, Vec<TypeError>> {
    if !args.is_empty() {
        return Err(error("`union` takes no arguments", span));
    }
    let (a, b) = match input {
        PipeTy::Pair(a, b) => (a, b),
        PipeTy::Table(_) => return Err(error("`union` expects a pair of tables", span)),
    };
    if !a.content.same_columns(&b.content) {
        return Err(error(
            "`union` requires both tables to have the same schema",
            span,
        ));
    }
    let disjoint = a.qualifiers.lineage.disjoint(&b.qualifiers.lineage);
    let cardinality = if a.qualifiers.cardinality == Cardinality::Singletons
        && b.qualifiers.cardinality == Cardinality::Singletons
        && disjoint
    {
        Cardinality::Singletons
    } else {
        Cardinality::Bag
    };
    let completeness = if a.qualifiers.completeness == Completeness::Complete
        && b.qualifiers.completeness == Completeness::Complete
    {
        Completeness::Complete
    } else {
        Completeness::Incomplete
    };
    let exhaustive: Exhaustive = a
        .qualifiers
        .exhaustive
        .intersection(&b.qualifiers.exhaustive)
        .cloned()
        .collect();
    Ok(PipeTy::Table(TableType {
        content: a.content,
        qualifiers: Qualifiers {
            cardinality,
            totality: a.qualifiers.totality,
            completeness,
            exhaustive,
            functional: Functional::new(),
            arranged: Arranged::Unclaimed,
            // Only the facts both branches carry: a merge must not invent a
            // grid one side does not have (the rule `exhaustive` follows
            // just above).  The intake contract does not survive at all,
            // since a union of two tables is not one registry's intake.
            windows: a.qualifiers.windows.intersect(&b.qualifiers.windows),
            rectangles: Rectangles::new(),
            reductions: Reductions::new(),
            contracts: Vec::new(),
            lineage: a.qualifiers.lineage.union(&b.qualifiers.lineage),
            // Set by `dispatch_op` from both inputs (ADR 0048).
            reach: a.qualifiers.reach,
        },
    }))
}

/// One side of a `split`: the same table under a branch lineage, with the
/// row-presence fact forfeited (`split_not_exhaustive`).
fn split_side(table: &TableType, lineage: Lineage) -> TableType {
    TableType {
        content: table.content.clone(),
        qualifiers: Qualifiers {
            cardinality: table.qualifiers.cardinality,
            totality: table.qualifiers.totality.clone(),
            completeness: table.qualifiers.completeness,
            exhaustive: Exhaustive::new(),
            functional: Functional::new(),
            arranged: Arranged::Unclaimed,
            // A split cuts rows out of the table, so a grid that was
            // complete over it no longer is, and the surviving half is not
            // the registry's intake either.
            windows: Windows::none(),
            rectangles: Rectangles::new(),
            reductions: Reductions::new(),
            contracts: Vec::new(),
            lineage,
            // Set by `dispatch_op` with the split's facts (ADR 0048).
            reach: table.qualifiers.reach.clone(),
        },
    }
}

/// Extract a key-first lambda's parameter names and body, requiring exactly
/// `arity` parameters (ADR 0015): 1 for `split` (`|k|`), 2 for `flat_map` /
/// `map_bags` / the join key (`|k, r|`). A `_` parameter is kept verbatim and
/// binds nothing in the context (the ignored key).
fn lambda_params<'a>(
    args: &[&'a Expr],
    op: &str,
    arity: usize,
    span: Span,
) -> Result<(Vec<&'a str>, &'a Expr), Vec<TypeError>> {
    let [arg] = args else {
        return Err(error(format!("`{op}` expects one lambda argument"), span));
    };
    let ExprKind::Lambda { params, body, .. } = &arg.kind else {
        return Err(error(format!("`{op}` expects a lambda"), arg.span));
    };
    if params.len() != arity {
        let shape = if arity == 1 { "`|k|`" } else { "`|k, r|`" };
        return Err(error(
            format!("`{op}`'s lambda takes {arity} parameter(s), {shape}"),
            arg.span,
        ));
    }
    Ok((
        params.iter().map(|p| p.name.as_str()).collect(),
        body.as_ref(),
    ))
}

/// The column domain and totality a value type contributes, or `None` for a
/// bag, a bag of rows (the fiber is a type-level notion, ADR 0031 Decision
/// 10), a nested record (window/nested returns are deferred), a descending
/// marker (an order annotation, not a value, ADR 0031 Decision 7), or a
/// function (which never enters a column, ADR 0030).
///
/// This is the storage boundary: returning `None` for the fiber is what keeps
/// nested collections out of a column, so the rows type cannot smuggle one in,
/// and returning `None` for `Ty::Desc` is what makes "never storable" hold by
/// construction rather than by a rule someone must remember to write.
fn column_of(ty: &Ty) -> Option<(ColumnType, Optionality)> {
    match ty {
        Ty::Value { domain, opt } => Some((domain.clone(), *opt)),
        Ty::Bag { .. } | Ty::Rows(_) | Ty::Record(_) | Ty::Desc(_) | Ty::Fn(_) | Ty::Builtin(_) => {
            None
        }
    }
}

/// `promote cols` (section 6.3, Tier A): promote each named column into the
/// key. A column must be total to enter the key (ADR 0013, and the
/// `demote_promote` inverse-domain side condition, ADR 0024); lineage is
/// preserved. Completeness is re-derived from the graded cardinality
/// (ADR 0035): a result graded `singletons` is `Complete` (a present
/// singleton fiber is its whole fiber, `fiberCompleteWrt_of_functional`,
/// and this is what restores the fact on a `demote c |> promote c` round
/// trip, keeping the pair truly inverse), and a `bag` result preserves the
/// incoming fact, since refining the key partitions each fiber by row
/// content and a whole fiber partitions into whole sub-fibers.
/// `exhaustive` is **forfeited**,
/// against ADR 0020 section 2's "preserved" sketch: the promoted column
/// refines the residual key, which can cut a fiber (rows
/// `(s, math, score=5)` and `(s, port, score=7)` are exhaustive in the
/// subject axis at residual key `s`, but not at `(s, 5)` after
/// `promote score`), so the carry is unsound as stated.
///
/// Cardinality is **derived from the gradings** (ADR 0024): the gradings are
/// facts about the flat table, so the move leaves them untouched and re-runs
/// the subset check against the grown key. A `singletons` input stays
/// `singletons` (`promote_functional`), and a `bag` whose grading fits the
/// new key becomes `singletons`, the consumption being definitional (the
/// grading *is* `Functional (promote T)` for the promoted columns).
fn op_promote(input: PipeTy, args: &[&Expr], span: Span) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    if args.is_empty() {
        return Err(error("`promote` needs at least one column", span));
    }
    let mut errs = Vec::new();
    let mut cols: Vec<(&str, Span)> = Vec::new();
    for arg in args {
        let ExprKind::Name(col) = &arg.kind else {
            errs.push(te("`promote` expects column names", arg.span));
            continue;
        };
        cols.push((col, arg.span));
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    for (col, span) in &cols {
        if let Err(e) = promote_to_key(&mut table, col, *span) {
            errs.push(e);
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    table.qualifiers.exhaustive.clear();
    table.derive_cardinality();
    // A graded `singletons` result re-derives `Complete` (ADR 0035): a
    // present singleton fiber is whole (`fiberCompleteWrt_of_functional`).
    // A `bag` result keeps the incoming fact (fiber splitting preserves
    // whole fibers); no clearing arm, unlike `demote`, because refining a
    // key never merges fibers.
    if table.qualifiers.cardinality == Cardinality::Singletons {
        table.qualifiers.completeness = Completeness::Complete;
    }
    Ok(PipeTy::Table(table))
}

/// `window w p size stride` (section 6.7, Tier A, ADR 0037 decisions 1, 2,
/// and 3): replicate each row into every window that contains its point `p`,
/// adding the window's start as a fresh key column `w` with `p`'s domain.
///
/// Specified as a derived form (a replicating `flat_map` then `promote w`),
/// which is what makes it Tier A by construction: split-safety and
/// disjointness come from the composition, mechanized as
/// `Mensura.window_splitSafe`.  It is a builtin rather than a library
/// binding twice over: the replication arity is data-dependent, and `w` and
/// `p` are column names, which are not values.
///
/// Content: `w` joins the key with `p`'s domain; `p` itself is untouched and
/// stays wherever it was.  Cardinality and gradings: **extended, not reset**.
/// The replication is injective on (input identity, `w`), so each grading `G`
/// becomes `G + {w}` (`Mensura.window_functional`).  That is the whole reason
/// the fact is tracked: it keeps a downstream scan's tie-freedom derivable
/// inside a window fiber, so `window` then `demote p` needs no ceremony.
/// Rewriting rather than adding is the point, since after replication the
/// table is no longer functional over `G` alone.
fn op_window(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [w_arg, p_arg, size_arg, stride_arg] = args else {
        return Err(error(
            "`window` takes a window column, a point column, a size, and a \
             stride, as in `window w taken_at (15.0 * si.minute) \
             (5.0 * si.minute)`",
            span,
        ));
    };
    let ExprKind::Name(w) = &w_arg.kind else {
        return Err(error(
            "`window`'s window column must be an identifier",
            w_arg.span,
        ));
    };
    let ExprKind::Name(p) = &p_arg.kind else {
        return Err(error(
            "`window`'s point column must be an identifier",
            p_arg.span,
        ));
    };

    // `w` is fresh, unlike every other column argument in the algebra: the
    // operation creates it.  The collision check is `unpivot`'s.
    if table
        .content
        .key
        .iter()
        .chain(&table.content.columns)
        .any(|c| &c.name == w)
    {
        return Err(error(
            format!("`window` would duplicate column `{w}`; name the window column something new"),
            w_arg.span,
        ));
    }

    // `p` must exist, in the key or among the attributes: a window is over a
    // point, and ADR 0037 decision 2 leaves that point where it is.
    let Some(point) = table
        .content
        .key
        .iter()
        .chain(&table.content.columns)
        .find(|c| &c.name == p)
        .cloned()
    else {
        if is_group_prefix(&table.content.key, p) || is_group_prefix(&table.content.columns, p) {
            return Err(error(
                format!(
                    // ADR 0032.
                    "`{p}` is a unit-reference group; windows over its \
                     components are not yet supported"
                ),
                p_arg.span,
            ));
        }
        return Err(error(format!("unknown column `{p}`"), p_arg.span));
    };
    if table.qualifiers.totality.is_optional(p) {
        return Err(error(
            format!(
                "`window` needs `{p}` total: a missing point lands in no \
                 window, so there is nothing to replicate it into"
            ),
            p_arg.span,
        ));
    }

    // The extents are const expressions of type `diff(domain(p))` (ADR 0037
    // decision 3, ADR 0036 decision 4), held here in the point's storage
    // grain so `closed` can later compare `w + size + lateness` in one unit.
    let size = const_extent(sources, size_arg, &point, "size")?;
    let stride = const_extent(sources, stride_arg, &point, "stride")?;

    table.content.key.push(Column {
        name: w.clone(),
        domain: point.domain.clone(),
    });
    table.qualifiers.functional = table
        .qualifiers
        .functional
        .iter()
        .map(|grading| {
            let mut extended = grading.clone();
            extended.insert(w.clone());
            extended
        })
        .collect();
    table.derive_cardinality();
    // The windowing fact, the sibling of `unpivot`'s `exhaustive(axis)`:
    // established by construction here and consumed by `closed`.  It
    // inherits the source's intake contract on `p` when there is one; that
    // is what makes `closed`'s establishment mechanism-grade rather than a
    // claim (ADR 0037 decision 4).
    let contract = table
        .qualifiers
        .contracts
        .iter()
        .find(|c| &c.column == p)
        .cloned();
    table.qualifiers.windows.record(
        w.clone(),
        WindowFact {
            point: p.clone(),
            size,
            stride,
            contract,
            closed: false,
        },
    );
    // The key changed, so the rectangle fact goes the way it does under the
    // other key moves.
    table.qualifiers.exhaustive.clear();
    Ok(PipeTy::Table(table))
}

/// The column named by a point argument, whether bare (`p`) or marked
/// descending (`desc p`).
///
/// The marker is read off the *syntax* rather than typed through
/// `expr_check`: a point is a column name, and column names are not values
/// (ADR 0037 decision 7), so there is no expression here to type.  Matching
/// the name `desc` is sound because it is an ambient builtin that
/// `resolve` refuses to let a program redeclare or shadow.
///
/// The direction is deliberately dropped: no obligation in `op_last`
/// depends on it, and the runtime reads it back off the same syntax.
fn point_argument(arg: &Expr) -> Option<&str> {
    match &arg.kind {
        ExprKind::Name(p) => Some(p),
        ExprKind::App(head, inner) if matches!(&head.kind, ExprKind::Name(n) if n == "desc") => {
            match &inner.kind {
                ExprKind::Name(p) => Some(p),
                _ => None,
            }
        }
        _ => None,
    }
}

/// `last p` (section 6.9, ADR 0037 decision 7): keep, per fiber, the row
/// with the maximal point `p`, the last row of the fiber's arrangement by
/// `p`.  The name is relative to the arrangement rather than to time
/// (ADR 0044), so it composes with the `desc` marker below.
///
/// A **reduction**, not a window: fiber-to-row, so the result is
/// `singletons` at the current key with `p` an ordinary total attribute.
/// Formally the kept row is `getLast (arrange p fiber)`, deterministic by
/// `Mensura.IsArrangement.unique` given tie-freedom.
///
/// It demands both facts the ordered reductions demand, with no special
/// case: **tie-freedom** of `p` (a grading, or `assume { arranged }`,
/// exactly as a scan), because the argmax of a tied key is not determined;
/// and **completeness** at the current key (ADR 0023), because a partial
/// bag's last row is silently wrong.
///
/// **`p` must already be an attribute.**  ADR 0037 decision 7 also
/// specifies a fused form over a key column (`demote p`, then the argmax),
/// and that form is not shipped: its completeness demand would be
/// undischargeable, since the coarsening happens inside the operation, so a
/// claim before it sits at the fine key (which ADR 0035 says nothing
/// survives) and a claim after it comes too late.  The ADR's own example
/// puts the claim in that useless position.  Rejecting the form and naming
/// the explicit spelling keeps every accepted use dischargeable.
///
/// **The dual is the same operation under a marked point** (ADR 0037
/// decision 7, direction settled): `last (desc p)` keeps the *minimal*
/// point, which is `getLast (arrange p fiber)` at the dual order, so
/// `Mensura.IsArrangement.unique` covers it at `ωᵒᵈ` with no new theorem.
/// Nothing below branches on the direction, because nothing below depends on
/// it: the dual of a total order is total and the dual of an injective key is
/// injective, so both obligations discharge by the same rules.  There is no
/// `earliest`: direction is already a value-level marker, and a dual name per
/// point-reduction would double the vocabulary.
fn op_last(input: PipeTy, args: &[&Expr], span: Span) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [p_arg] = args else {
        // `last desc p` flattens to two arguments, so the arity error is
        // the likeliest way to spell the dual wrong; name the fix.
        if let [head, _] = args
            && matches!(&head.kind, ExprKind::Name(n) if n == "desc")
        {
            return Err(error(
                "`last`'s `desc` marker needs parentheses, as in \
                 `last (desc taken_at)`",
                span,
            ));
        }
        return Err(error(
            "`last` takes one point column, as in `last taken_at` or \
             `last (desc taken_at)`",
            span,
        ));
    };
    let Some(p) = point_argument(p_arg) else {
        return Err(error(
            "`last`'s point column must be an identifier, optionally marked \
             descending (`last (desc taken_at)`)",
            p_arg.span,
        ));
    };

    if table.content.key.iter().any(|c| c.name == p) {
        return Err(error(
            format!(
                "`last` needs `{p}` in the fiber, not in the key: coarsening \
                 inside the operation would leave its completeness demand with \
                 nowhere to stand, so write the coarsening out (`demote {p}`, \
                 then the claim the fold rests on, then `last {p}`)"
            ),
            p_arg.span,
        ));
    }
    let Some(point) = table.content.columns.iter().find(|c| c.name == p).cloned() else {
        return Err(error(format!("unknown column `{p}`"), p_arg.span));
    };
    if !point.domain.is_orderable() {
        return Err(error(
            format!(
                "`last` orders by `{p}`, which must land in an orderable \
                 domain (`int`, `real`, a dimensioned real, `date`, \
                 `instant`, or an ordered enum), found `{}`",
                crate::resolve::type_name(&point.domain)
            ),
            p_arg.span,
        ));
    }
    if table.qualifiers.totality.is_optional(p) {
        return Err(error(
            format!(
                "`last` needs `{p}` total: a missing point has no position in \
                 the order, so there is no last row to keep"
            ),
            p_arg.span,
        ));
    }

    // Tie-freedom, the same tier 1 discharge a scan gets: a projection key
    // is injective on the fiber when `key + {p}` contains a grading
    // (`Mensura.keyInjOn_demote_tag`), and `assume { arranged }` is the
    // tier 3 hatch for everything else.
    if table.qualifiers.arranged != Arranged::Assumed {
        let mut with = table.key_names();
        with.insert(p.to_string());
        if !table
            .qualifiers
            .functional
            .iter()
            .any(|grading| grading.is_subset(&with))
        {
            return Err(error(
                format!(
                    "`last`'s point `{p}` may have ties, so the last row is \
                     not determined: nothing says at most one row per key \
                     shares it.  Order by a column projected out of the key \
                     (`demote` carries that fact), or claim it with \
                     `assume {{ arranged }}`"
                ),
                p_arg.span,
            ));
        }
    }

    // Completeness, the demand every reducer makes (ADR 0023): a partial
    // bag's last row is silently wrong.  A `singletons` input discharges
    // it trivially, a present key's single row being its whole fiber.
    if table.qualifiers.cardinality == Cardinality::Bag
        && table.qualifiers.completeness != Completeness::Complete
    {
        return Err(error(
            "`last` reduces each fiber to one row, which is silently wrong \
             on a partial bag, so it needs completeness over the current key; \
             establish it with `completeness_check { ... }` or \
             `assume { complete }` first, after any `demote` (the fact does \
             not survive a key coarsening)",
            span,
        ));
    }

    // Fiber-to-row: one row per present key, so the result is `singletons`
    // and the gradings follow from the key (the conservative `sync_functional`
    // in `dispatch_op` does that, since `last` is not in its carve-out).
    table.qualifiers.cardinality = Cardinality::Singletons;
    table.qualifiers.completeness = Completeness::Complete;
    table.qualifiers.windows.clear();
    table.qualifiers.contracts.clear();
    Ok(PipeTy::Table(table))
}

/// `closed` (section 6.7, ADR 0037 decision 4): drop every window that is
/// still open and establish `Complete` at the current key on the survivors.
///
/// Not a new qualifier and not a new algebra primitive: a **new
/// establishment mechanism** for the existing completeness fact, joining
/// `completeness_check`/`assume` (ADR 0017), the registry rule (ADR 0033),
/// and the exhaustive-axis rule (ADR 0035).  Like `completeness_check` it is
/// a checked stage; unlike it, it *drops* rows rather than asserting over
/// them, because an open window is not an error, it is a window whose answer
/// does not exist yet, and absence is the honest representation.
///
/// The establishment is mechanism-grade: the windowing fact supplies `size`
/// and the source contract supplies `lateness`, both enforced, so "no row of
/// this window can still arrive" is a theorem about the intake
/// (`Mensura.closedWindow_stable`) rather than a claim.  Without a
/// `lateness` declaration there is no mechanism and the stage is rejected,
/// leaving `assume { complete }` as the visible fallback.
fn op_closed(input: PipeTy, args: &[&Expr], span: Span) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    if !args.is_empty() {
        return Err(error(
            "`closed` takes no arguments: the extent comes from the `window` \
             stage and the lateness bound from the source's declaration",
            args[0].span,
        ));
    }

    // A live window column in the current key, whose point has been demoted
    // into the fiber.  That is the shape the stage is specified over, and it
    // is what makes the window a reduction target.
    let key = table.key_names();
    let live: Vec<&String> = table
        .qualifiers
        .windows
        .columns()
        .filter(|w| key.contains(*w))
        .collect();
    let [window] = live.as_slice() else {
        if live.len() > 1 {
            return Err(error(
                "`closed` needs exactly one window column in the key, and this \
                 table has several; close one grid at a time",
                span,
            ));
        }
        return Err(error(
            // ADR 0037.
            "`closed` needs a window column in the key, established by a \
             `window` stage upstream: there is none here, so there \
             is no grid whose windows could be open or closed",
            span,
        ));
    };
    let window = (*window).clone();
    let fact = table
        .qualifiers
        .windows
        .get(&window)
        .expect("the column came from the fact map")
        .clone();

    if fact.closed {
        return Err(error(
            format!(
                "`{window}`'s grid is already closed, and closing it twice says \
                 nothing new: drop this stage"
            ),
            span,
        ));
    }

    if table.content.key.iter().any(|c| c.name == fact.point) {
        return Err(error(
            format!(
                "`closed` needs `{}` in the fiber, not in the key: the window \
                 is only whole once its points are grouped into it, so \
                 `demote {}` first",
                fact.point, fact.point
            ),
            span,
        ));
    }
    if !table.content.columns.iter().any(|c| c.name == fact.point) {
        return Err(error(
            format!(
                "`closed` tests each window against its own points, and `{}` is \
                 no longer a column here: a reduction consumed it, so close the \
                 grid before reducing it",
                fact.point
            ),
            span,
        ));
    }

    let Some(contract) = &fact.contract else {
        return Err(error(
            format!(
                // ADR 0037.
                "`closed` needs a `lateness` contract on `{}` to know when a \
                 window can no longer receive a row; the source declares \
                 none, so there is no mechanism here and the claim must be \
                 made visibly with `assume {{ complete }}` instead",
                fact.point
            ),
            span,
        ));
    };

    // A watermark serves one grain (ADR 0041 decision 2), so a row can only
    // be tested against its own grain's.  The grain columns therefore have
    // to be identifiable per row, which at this point means in the key.
    let missing: Vec<&String> = contract
        .grain
        .iter()
        .filter(|g| !key.contains(*g))
        .collect();
    if !missing.is_empty() {
        let names: Vec<String> = missing.iter().map(|g| format!("`{g}`")).collect();
        return Err(error(
            format!(
                // ADR 0041.
                "`closed` needs the contract's watermark grain in the key, and \
                 {} {} no longer there: a watermark is per grain, so \
                 without it a row cannot be measured against the producer it \
                 came from",
                names.join(", "),
                if missing.len() == 1 { "is" } else { "are" }
            ),
            span,
        ));
    }

    // The establishment.  It is the *arrival*-completeness the registry
    // mechanism gives at its own key, transported to the window key: every
    // row the intake will ever accept for this window is present.  Whether a
    // device's silence was a genuinely absent reading or one lost before the
    // intake is outside the type system, the same boundary ADR 0033 draws.
    table.qualifiers.completeness = Completeness::Complete;
    // Record that this grid now has an upper bound, which is what `dense`
    // reads when it completes the grid (ADR 0038 decision 3).
    table.qualifiers.windows.mark_closed(&window);
    Ok(PipeTy::Table(table))
}

/// `dense w population bound` (section 6.10, ADR 0038): complete the window
/// grid after the reduction, one row per entity per closed slot.
///
/// A window holding no row is absence (ADR 0037 decision 1), which is right
/// for the operation and leaves "how many intervals did this machine report
/// nothing" unanswerable, since the intervals in question are not rows.  This
/// stage makes them rows.
///
/// **It runs after the reduction, never before it** (decision 1).  The
/// tempting design materializes the empty fibers and lets the reduction
/// handle them, which would break ADR 0029 decision 4's guarantee that a
/// reducing lambda never sees an empty bag.  Filling reduced rows keeps that
/// guarantee and computes the same table
/// (`Mensura.dense_fiberMap_foldFiber`), and it keeps the conclusion that
/// matters: a filled row is a *reduced* row, so a count of zero says zero
/// rows were reduced rather than that a placeholder was invented and counted.
///
/// **Two of the four grid inputs are given, and must be** (decision 3).
/// Stride and origin come from the `window` declaration and the upper bound
/// from `closed`; the population (which entities should have windows) and
/// each entity's lower bound are policy that no data determines.  Inferring
/// them is the ADR 0034 repair pattern: taking the earliest observed window
/// as the bound would make a sensor offline on day one look like a sensor
/// not yet installed, and inferring the population from the windowed bag
/// would silently omit the entity that never reported, which is the case the
/// stage exists to expose.
///
/// **What it establishes.**  `Complete` at its own key, mechanism-grade
/// (the mechanism is the grid enumeration), plus the rectangularity fact a
/// subsequent `demote w` consumes to re-derive completeness at the coarsened
/// key rather than clear it (decision 4,
/// `Mensura.demote_fiberCompleteWrt_dense`).  A column produced by a single
/// fold at an identity-carrying combiner stays total and fills with that
/// identity; every other column, compound expressions included, goes
/// optional, because there is no maximum of nothing and a sentinel would lie
/// (decision 2).
fn op_dense(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [w_arg, pop_arg, bound_arg] = args else {
        return Err(error(
            // ADR 0038 decision 3.
            "`dense` takes a window column, the store whose rows are the \
             population, and that store's lower-bound column, as in `dense w \
             machines activated`; the last two are policy and are never \
             inferred",
            span,
        ));
    };

    let ExprKind::Name(window) = &w_arg.kind else {
        return Err(error(
            "`dense`'s first argument names the window column to complete",
            w_arg.span,
        ));
    };
    let key = table.key_names();
    if !key.contains(window) {
        return Err(error(
            format!(
                "`dense` needs `{window}` in the key: the grid it completes is \
                 the window column's, and a column outside the key indexes \
                 nothing"
            ),
            w_arg.span,
        ));
    }
    let Some(fact) = table.qualifiers.windows.get(window).cloned() else {
        return Err(error(
            format!(
                // ADR 0038 decision 5.
                "`{window}` carries no window fact, so its values are not known \
                 to lie on a grid: `dense` completes what a `window` stage \
                 built, and over a raw order key there \
                 is no step to complete against"
            ),
            w_arg.span,
        ));
    };
    if !fact.closed {
        return Err(error(
            // ADR 0038 decision 3.
            "`dense` bounds the grid above by closedness, so `closed` must run \
             upstream: without it the stage would fill windows past the \
             watermark, declaring a future that has not happened confirmed \
             empty",
            span,
        ));
    }
    if table.qualifiers.cardinality != Cardinality::Singletons {
        return Err(error(
            "`dense` completes reduced rows, one per (entity, window), and this \
             table is still a bag: reduce it with `map_bags` first (the grid is \
             filled after the reduction, so no lambda ever faces an empty \
             bag)",
            span,
        ));
    }

    // The population.  Resolved by name like a join's right side, and
    // `singletons`, since one row per entity is what makes the grid a
    // rectangle rather than a product.
    let Some(pop_name) = table_name(pop_arg) else {
        return Err(error(
            "`dense`'s population must be a source name (the store whose rows \
             say which entities should have windows)",
            pop_arg.span,
        ));
    };
    let pop_name = &pop_name;
    let population = match sources.get(pop_name) {
        Some(PipeTy::Table(t)) => t,
        Some(PipeTy::Pair(..)) => {
            return Err(error(
                format!("`{pop_name}` is a pair of tables, not a population"),
                pop_arg.span,
            ));
        }
        None => return Err(error(sources.unknown(pop_name), pop_arg.span)),
    };
    if population.qualifiers.cardinality != Cardinality::Singletons {
        return Err(error(
            format!(
                "`dense` needs a `singletons` population, and `{pop_name}` is a \
                 bag: one row per entity is what makes the completed grid a \
                 rectangle"
            ),
            pop_arg.span,
        ));
    }

    // The population is keyed like the windowed rows minus the window
    // column, which is the only way a population row can say which grid it
    // bounds.  Compared by name and domain, as a join compares its key, or
    // reached through one unit reference (ADR 0049 decision 4).
    let residual: Vec<&Column> = table
        .content
        .key
        .iter()
        .filter(|c| &c.name != window)
        .collect();
    if !population_matches(&population.content.key, &residual) {
        let residual_names: Vec<String> =
            residual.iter().map(|c| format!("`{}`", c.name)).collect();
        let pop_names: Vec<String> = population
            .content
            .key
            .iter()
            .map(|c| format!("`{}`", c.name))
            .collect();
        return Err(error(
            format!(
                "`dense` needs `{pop_name}` keyed like the windowed rows without \
                 the window column, and it is not: the rows are keyed by {} \
                 beside `{window}`, while `{pop_name}` is keyed by {}",
                residual_names.join(", "),
                pop_names.join(", ")
            ),
            pop_arg.span,
        ));
    }

    // The per-entity lower bound: a column on the population, total, and in
    // the window column's own domain, since the grid aligns the bound to a
    // slot.
    let ExprKind::Name(bound) = &bound_arg.kind else {
        return Err(error(
            "`dense`'s last argument names the population's lower-bound column \
             (where each entity's history starts)",
            bound_arg.span,
        ));
    };
    let Some(bound_col) = population
        .content
        .columns
        .iter()
        .chain(population.content.key.iter())
        .find(|c| &c.name == bound)
    else {
        let hint = suffix(
            bound,
            population
                .content
                .columns
                .iter()
                .chain(population.content.key.iter())
                .map(|c| c.name.clone()),
        );
        return Err(error(
            format!("`{pop_name}` has no column `{bound}`{hint}"),
            bound_arg.span,
        ));
    };
    if population.qualifiers.totality.is_optional(bound) {
        return Err(error(
            format!(
                "`dense` needs `{bound}` total: an entity whose lower bound is \
                 missing has no grid to complete, and skipping it silently is \
                 the absence this stage exists to remove"
            ),
            bound_arg.span,
        ));
    }
    let window_col = table
        .content
        .key
        .iter()
        .find(|c| &c.name == window)
        .expect("the window column is in the key");
    if bound_col.domain != window_col.domain {
        let extra = if bound_col.domain == ColumnType::Date {
            ": a calendar bound needs the zone-dependent `date` to `instant` \
             conversion, which is deferred, so record the bound as the absolute \
             event it is"
        } else {
            ""
        };
        return Err(error(
            format!(
                "`dense` needs `{bound}` in `{window}`'s domain ({}), and it is \
                 {}{extra}",
                crate::resolve::type_name(&window_col.domain),
                crate::resolve::type_name(&bound_col.domain)
            ),
            bound_arg.span,
        ));
    }

    // Decision 2's typing consequence, and the point of the stage: a column
    // whose combiner has an identity fills with it, and every other column
    // is honestly absent on a filled row.
    let widen: Vec<String> = table
        .content
        .columns
        .iter()
        .filter(|c| {
            !table
                .qualifiers
                .reductions
                .get(&c.name)
                .copied()
                .is_some_and(combiner_has_identity)
        })
        .map(|c| c.name.clone())
        .collect();
    for name in widen {
        table.qualifiers.totality.mark_optional(name);
    }
    table.qualifiers.completeness = Completeness::Complete;
    table.qualifiers.rectangles.insert(window.clone());
    // A filled row is a population key, so the rows lie in the union of
    // the two regions, not in the input's alone.
    table.qualifiers.lineage = table
        .qualifiers
        .lineage
        .union(&population.qualifiers.lineage);
    Ok(PipeTy::Table(table))
}

/// Whether `dense`'s population is keyed like the windowed rows without the
/// window column (ADR 0038 decision 3).
///
/// Two spellings of the same key match.  The direct one: the residual key
/// and the population's key agree column by column in name and domain.  The
/// reference one (ADR 0049 decision 4): the residual key is exactly the
/// flattening of one unit-reference field `f`, so each residual column is
/// `f.<c>` for the population's key column `c`, in order and in the same
/// domain.  ADR 0032 defines those dotted columns as the referenced unit's
/// key, so the match is a renaming and the completed grid is the same
/// rectangle.  A prefix shared by only some of the columns, or two
/// different prefixes, is no single reference and is still rejected.
fn population_matches(population: &[Column], residual: &[&Column]) -> bool {
    if population.len() != residual.len() {
        return false;
    }
    let direct = population
        .iter()
        .zip(residual)
        .all(|(p, r)| p.name == r.name && p.domain == r.domain);
    if direct {
        return true;
    }
    let Some((field, _)) = residual.first().and_then(|r| r.name.split_once('.')) else {
        return false;
    };
    population.iter().zip(residual).all(|(p, r)| {
        r.name
            .strip_prefix(field)
            .and_then(|rest| rest.strip_prefix('.'))
            .is_some_and(|rest| rest == p.name)
            && p.domain == r.domain
    })
}

/// One `window` extent: a const expression of the point's difference type
/// (ADR 0036 decision 4), positive, and exact in the point's storage grain.
///
/// The same shape as a `lateness` bound (`resolve.rs::resolve_lateness`), and
/// deliberately the same diagnostics: both are compile-time durations against
/// a point column, and an author who has met one should recognize the other.
/// Unlike a bound, an extent must be strictly positive: a zero-width window
/// contains nothing and a zero stride is not a grid.
fn const_extent(
    sources: &Sources,
    arg: &Expr,
    point: &Column,
    what: &str,
) -> Result<i64, Vec<TypeError>> {
    use crate::consts::ConstValue;
    let value =
        crate::consts::eval_const_expr(arg, &sources.consts, &sources.modules).map_err(|errs| {
            errs.into_iter()
                .map(|e| te(e.message, e.span))
                .collect::<Vec<_>>()
        })?;
    match (&point.domain, &value) {
        (ColumnType::Instant, ConstValue::Real { magnitude, dim })
            if *dim == crate::units::Dimension::base("time").expect("time is a base axis") =>
        {
            match crate::temporal::whole_milliseconds(*magnitude) {
                Ok(ms) if ms > 0 => Ok(ms),
                Ok(_) => Err(error(
                    format!("`window`'s {what} must be positive"),
                    arg.span,
                )),
                Err(message) => Err(error(message, arg.span)),
            }
        }
        (ColumnType::Instant, other) => Err(error(
            format!(
                "`window`'s {what} must be a duration (`time[real]`, the \
                 difference type of `instant`), found `{}`",
                other.describe()
            ),
            arg.span,
        )),
        (ColumnType::Int, ConstValue::Int(n)) if *n > 0 => Ok(*n),
        (ColumnType::Int, ConstValue::Int(_)) => Err(error(
            format!("`window`'s {what} must be positive"),
            arg.span,
        )),
        (ColumnType::Int, other) => Err(error(
            format!(
                "`window`'s {what} must be an `int` (the difference type of \
                 `int`), found `{}`",
                other.describe()
            ),
            arg.span,
        )),
        (ColumnType::Date, _) => Err(error(
            format!(
                // ADR 0036 decision 4.
                "a window over `{}` is not yet supported: `diff(date)` is \
                 deferred",
                point.name
            ),
            arg.span,
        )),
        (other, _) => Err(error(
            format!(
                "`window` needs an orderable point column whose domain has a \
                 difference type (`instant` or `int`), and `{}` is `{}`",
                point.name,
                crate::resolve::type_name(other)
            ),
            arg.span,
        )),
    }
}

/// Whether `name` is a unit-reference group prefix among `cols` (ADR 0032):
/// some flattened column continues it past a `.`.
fn is_group_prefix(cols: &[Column], name: &str) -> bool {
    cols.iter().any(|c| {
        c.name.len() > name.len()
            && c.name.starts_with(name)
            && c.name.as_bytes()[name.len()] == b'.'
    })
}

fn promote_to_key(table: &mut TableType, col: &str, span: Span) -> Result<(), TypeError> {
    if table.content.key.iter().any(|c| c.name == col) {
        return Err(te(format!("`{col}` is already in the key"), span));
    }
    let Some(pos) = table.content.columns.iter().position(|c| c.name == col) else {
        if is_group_prefix(&table.content.columns, col) {
            return Err(te(
                format!(
                    // ADR 0032.
                    "`{col}` is a unit-reference group; key moves on its \
                     components are not yet supported"
                ),
                span,
            ));
        }
        return Err(te(format!("unknown column `{col}`"), span));
    };
    if !table.content.columns[pos].domain.is_key_eligible() {
        return Err(te(
            format!(
                "`promote` cannot promote `{col}`: its type is not key-eligible \
                 (a continuous `real` measurement is not an identity)"
            ),
            span,
        ));
    }
    if table.qualifiers.totality.is_optional(col) {
        return Err(te(
            format!("`promote` requires `{col}` to be total; narrow it first"),
            span,
        ));
    }
    let column = table.content.columns.remove(pos);
    table.content.key.push(column);
    Ok(())
}

/// `demote cols` (section 6.3, Tier B, ADR 0017 as amended by ADR 0023 and
/// ADR 0035): drop key components into the non-key part. Content: the named
/// key columns become ordinary columns. Cardinality: **derived from the
/// gradings** (ADR 0024): the move leaves the gradings untouched and re-runs
/// the subset check against the shrunken key, so a genuine coarsening
/// rises to `bag` (no grading fits the retained key) while the round trip
/// `promote c |> demote c` re-derives `singletons` from the source
/// grading (`demote_promote`). Completeness: **re-derived from the graded
/// cardinality** (ADR 0035): a `singletons` result is `Complete` (a present
/// singleton fiber is its whole fiber, `fiberCompleteWrt_of_functional`),
/// while a genuine coarsening **clears** the fact, since merging fibers
/// turns an absent fine key into a gap inside a coarse fiber
/// (ADR 0035's recorded fiber-gap counterexample); a reducer over the
/// coarsened bag
/// establishes the fact after the `demote`, never before. Lineage:
/// **dropped** (`demote_not_preservesDisjoint`), the lineage break that
/// keeps `demote` Tier B on its own.
fn op_demote(input: PipeTy, args: &[&Expr], span: Span) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    if args.is_empty() {
        return Err(error("`demote` needs at least one column", span));
    }
    let mut errs = Vec::new();
    let mut to_drop: Vec<String> = Vec::new();
    for arg in args {
        let ExprKind::Name(col) = &arg.kind else {
            errs.push(te("`demote` expects column names", arg.span));
            continue;
        };
        if !table.content.key.iter().any(|c| &c.name == col) {
            if is_group_prefix(&table.content.key, col) {
                errs.push(te(
                    format!(
                        // ADR 0032.
                        "`{col}` is a unit-reference group; key moves on its \
                         components are not yet supported"
                    ),
                    arg.span,
                ));
            } else {
                errs.push(te(format!("not an key column `{col}`"), arg.span));
            }
            continue;
        }
        if to_drop.contains(col) {
            errs.push(te(
                format!("`demote` names `{col}` more than once"),
                arg.span,
            ));
            continue;
        }
        to_drop.push(col.clone());
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    let was_complete = table.qualifiers.completeness == Completeness::Complete;
    // `to_drop` is now distinct, so this counts distinct dropped key columns.
    if to_drop.len() == table.content.key.len() {
        return Err(error("`demote` must leave at least one key column", span));
    }
    // Move each dropped key column into the non-key part.
    let (dropped, kept): (Vec<Column>, Vec<Column>) = table
        .content
        .key
        .drain(..)
        .partition(|c| to_drop.contains(&c.name));
    table.content.key = kept;
    table.content.columns.extend(dropped);
    table.derive_cardinality();
    // Was the coarsening along axes already known rectangular?  `exhaustive`
    // (ADR 0020) says every residual key present carries its row for *every*
    // variant of the axis, which is exactly the absence the clearing rule
    // below guards against, so the two facts compose (ADR 0035, open
    // questions): the coarse bag at a present key is the union of the fibers
    // over the axis, exhaustiveness makes every one of them present, and
    // fiber-completeness makes each whole, so the union is whole.  Multi-
    // column demotes chain, hence `all`.
    //
    // A completed window grid (ADR 0038 decision 4) is the second fact with
    // this shape, and the same argument covers it: `dense` materialized every
    // slot between the entity's declared lower bound and the closed upper
    // bound, so the coarse fiber is the whole rectangle rather than a sample
    // of it (`Mensura.demote_fiberCompleteWrt_dense`).  This is the one place
    // a genuinely coarsening `demote` re-establishes completeness from a
    // checked fact, and it is available only over a grid, where the step is a
    // compile-time constant and closedness bounds the run above.
    let rectangular = was_complete
        && !to_drop.is_empty()
        && to_drop.iter().all(|c| {
            table.qualifiers.exhaustive.contains(c.as_str())
                || table.qualifiers.rectangles.contains(c.as_str())
        });
    // Completeness is re-derived from the graded cardinality (ADR 0035): the
    // fact is about the current key against a fixed intended population, and
    // a genuine coarsening forfeits it, because a whole key absent at the
    // fine key becomes a gap inside a coarse fiber
    // (ADR 0035's recorded fiber-gap counterexample; the reference-relative
    // `demote_completeWrt` remains true but co-coarsens the reference, which
    // is not what the reducing `map_bags` consumes). At a graded
    // `singletons` result (an exact ADR 0024 round trip) the fact is
    // re-derived instead: a present singleton fiber is its whole fiber
    // (`fiberCompleteWrt_of_functional`), which keeps the key moves a true
    // inverse pair on the whole qualifier vector.
    table.qualifiers.completeness = match table.qualifiers.cardinality {
        Cardinality::Singletons => Completeness::Complete,
        // A coarsening along exhaustive axes only is not a genuine loss:
        // see `rectangular` above.
        Cardinality::Bag if rectangular => Completeness::Complete,
        Cardinality::Bag => Completeness::Incomplete,
    };
    table.qualifiers.lineage = Lineage::dropped();
    // `exhaustive` is forfeited: ADR 0020 section 2 sketches the retained-axis
    // carry (a union of full fibers is full), but the key-changing propagation
    // rows are the ADR's open formal work item, so the checker stays
    // conservative until they are mechanized.
    table.qualifiers.exhaustive.clear();
    // The grid fact is consumed here and spent: it says the window column's
    // values are the whole grid *per residual key*, which is a statement
    // about the key this move just changed.
    table.qualifiers.rectangles.clear();
    Ok(PipeTy::Table(table))
}

/// `unpivot name value` (section 6.6, Tier A, ADR 0020): fold **all**
/// attribute columns, which must share one domain, into one `value` column,
/// spreading their *names* into a new `enum` key column `name`. A missing
/// cell yields no row (drop semantics), so `value` is total by construction
/// (`unpivotDrop_minimal`). Cardinality and lineage are preserved
/// (`unpivotDrop_splitSafe`, `unpivotDrop_preservesDisjoint`). Establishes
/// `exhaustive(name)` exactly when every folded column is total
/// (`unpivotDrop_exhaustive`); an optional folded column drops cells, which
/// leaves holes and forfeits the row-presence facts.
fn op_unpivot(input: PipeTy, args: &[&Expr], span: Span) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [name_arg, value_arg] = args else {
        return Err(error(
            "`unpivot` takes a name column and a value column; it folds all \
             attribute columns (project first to exclude one)",
            span,
        ));
    };
    let ExprKind::Name(name_col) = &name_arg.kind else {
        return Err(error(
            "`unpivot`'s name column must be an identifier",
            name_arg.span,
        ));
    };
    let ExprKind::Name(value_col) = &value_arg.kind else {
        return Err(error(
            "`unpivot`'s value column must be an identifier",
            value_arg.span,
        ));
    };
    if name_col == value_col {
        return Err(error(
            "`unpivot`'s name and value columns must differ",
            name_arg.span,
        ));
    }

    // The fold is total over the attributes (exclusion is upstream
    // projection), and they must share one domain.
    let Some(first) = table.content.columns.first() else {
        return Err(error(
            "`unpivot` needs at least one attribute column to fold",
            span,
        ));
    };
    let domain = first.domain.clone();
    let mut errs = Vec::new();
    for c in &table.content.columns[1..] {
        if c.domain != domain {
            errs.push(te(
                format!(
                    "`unpivot` folds all attribute columns, which must share one \
                     domain; `{}` differs (project it away first)",
                    c.name
                ),
                span,
            ));
        }
    }

    // The new name and value columns must not collide with an key column
    // (every attribute is folded, so only the key survives the fold).
    for (arg, new_col) in [(name_arg, name_col), (value_arg, value_col)] {
        if table.content.key.iter().any(|c| &c.name == new_col) {
            errs.push(te(
                format!("`unpivot` would duplicate column `{new_col}`"),
                arg.span,
            ));
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }

    // Fold: the attribute names become the `name` enum key, their cells the
    // `value` column. A known cell keeps its row, a missing cell yields none,
    // so `value` is total regardless of the folded columns' totality.
    let folded: Vec<String> = table
        .content
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect();
    let all_total = folded.iter().all(|c| table.qualifiers.totality.is_total(c));
    table.content.columns.clear();
    for col in &folded {
        table.qualifiers.totality.narrow(col);
    }
    table.content.columns.push(Column {
        name: value_col.clone(),
        domain,
    });
    table.content.key.push(Column {
        name: name_col.clone(),
        domain: ColumnType::Enum {
            name: name_col.clone(),
            variants: folded,
            // Column names carry no intended order: the enum is unordered.
            ordered: false,
        },
    });
    // A pre-existing row-presence fact would survive a total fold (ADR 0020
    // section 2), but that carry crosses a key change, which is the ADR's
    // open formal work item; the checker keeps only the fact it can establish
    // by mechanism.
    table.qualifiers.exhaustive.clear();
    if all_total {
        table.qualifiers.exhaustive.insert(name_col.clone());
    } else {
        // Dropped cells leave holes in the fibers: nothing is established,
        // and the input's completeness fact is forfeited with the rows.
        table.qualifiers.completeness = Completeness::Incomplete;
    }
    Ok(PipeTy::Table(table))
}

/// `pivot name value` (section 6.6, Tier B, ADR 0020): the inverse of
/// `unpivot`, in one form. `name` must be an enum-domained **key** column
/// (`promote` promotes an attribute first); the input must be
/// `singletons` with `value` as its only attribute (the key discipline is
/// what makes each spread cell well-defined). It consumes **no completeness
/// fact**: an absent (key, variant) row becomes a missing cell, and the
/// spread columns are total iff `exhaustive(name)` holds and `value` is
/// total (`pivot_total_of_exhaustive`; the total `value` column is the
/// `Minimal` hypothesis). Not split-invariant, so lineage is dropped
/// (`pivot_not_splitInvariant`).
fn op_pivot(input: PipeTy, args: &[&Expr], span: Span) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [name_arg, value_arg] = args else {
        return Err(error(
            "`pivot` takes a name column and a value column",
            span,
        ));
    };
    let ExprKind::Name(name_col) = &name_arg.kind else {
        return Err(error(
            "`pivot`'s name column must be an identifier",
            name_arg.span,
        ));
    };
    let ExprKind::Name(value_col) = &value_arg.kind else {
        return Err(error(
            "`pivot`'s value column must be an identifier",
            value_arg.span,
        ));
    };
    if name_col == value_col {
        return Err(error(
            "`pivot`'s name and value columns must differ",
            value_arg.span,
        ));
    }

    // `name` spreads an key column; an attribute is rejected with the
    // composition hint (ADR 0020: the bag long form is `promote` away).
    let Some(idx_pos) = table.content.key.iter().position(|c| &c.name == name_col) else {
        if table.content.columns.iter().any(|c| &c.name == name_col) {
            return Err(error(
                format!(
                    "`pivot` spreads an key column; promote `{name_col}` with \
                     `promote {name_col}` first"
                ),
                name_arg.span,
            ));
        }
        return Err(error(format!("unknown column `{name_col}`"), name_arg.span));
    };
    let ColumnType::Enum { variants, .. } = table.content.key[idx_pos].domain.clone() else {
        return Err(error(
            format!("`pivot` requires `{name_col}` to be a finite-enumerable enum"),
            name_arg.span,
        ));
    };
    if table.content.key.len() == 1 {
        return Err(error(
            "`pivot` must leave at least one key column",
            name_arg.span,
        ));
    }
    if table.qualifiers.cardinality != Cardinality::Singletons {
        return Err(error(
            "`pivot` requires a singletons input: each (key, name) cell must hold \
             at most one value; aggregate upstream first",
            span,
        ));
    }
    let Some(value_pos) = table
        .content
        .columns
        .iter()
        .position(|c| &c.name == value_col)
    else {
        return Err(error(
            format!("unknown column `{value_col}`"),
            value_arg.span,
        ));
    };
    if table.content.columns.len() != 1 {
        return Err(error(
            format!(
                "`pivot` requires `{value_col}` to be the only attribute column; \
                 drop or aggregate the others first"
            ),
            span,
        ));
    }
    let value_domain = table.content.columns[value_pos].domain.clone();
    // A spread variant must not collide with a retained key column (the
    // name key and value column are about to be removed).
    let mut errs = Vec::new();
    for variant in &variants {
        if table
            .content
            .key
            .iter()
            .any(|c| &c.name == variant && &c.name != name_col)
        {
            errs.push(te(
                format!("`pivot` would duplicate column `{variant}`"),
                name_arg.span,
            ));
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }

    table.content.key.remove(idx_pos);
    table.content.columns.clear();
    // The totality upgrade (ADR 0020): the rectangle supplies the row at
    // every (key, variant) and the total value column supplies the value in
    // it (`pivot_total_of_exhaustive`). A single-variant enum is exhaustive
    // trivially (`exhaustive_of_subsingleton`). Otherwise a spread cell may
    // be absent-row-turned-missing, so the columns are optional.
    let value_total = table.qualifiers.totality.is_total(value_col);
    let rectangle = table.qualifiers.exhaustive.contains(name_col.as_str()) || variants.len() == 1;
    let spread_total = rectangle && value_total;
    table.qualifiers.totality.narrow(value_col);
    for variant in variants {
        if !spread_total {
            table.qualifiers.totality.mark_optional(variant.clone());
        }
        table.content.columns.push(Column {
            name: variant,
            domain: value_domain.clone(),
        });
    }
    // The name axis leaves the key, consuming its fact. A fact over another
    // axis of the residual key would survive (ADR 0020 section 2), but that
    // carry crosses a key change, the ADR's open formal work item, so the
    // checker stays conservative.
    table.qualifiers.exhaustive.clear();
    table.qualifiers.lineage = Lineage::dropped();
    Ok(PipeTy::Table(table))
}

/// `assume { complete }` (section 8, ADR 0017): admit a completeness obligation
/// by fiat, locally and visibly. The block holds the single recognized claim
/// `complete`. In M1 the only consumable obligation is completeness, so that is
/// the only claim accepted.
fn op_assume(input: PipeTy, args: &[&Expr], span: Span) -> Result<PipeTy, Vec<TypeError>> {
    let [block_arg] = args else {
        return Err(error("`assume` takes a `{ ... }` block of claims", span));
    };
    let ExprKind::Block(block) = &block_arg.kind else {
        return Err(error("`assume` expects a `{ ... }` block", block_arg.span));
    };
    let mut table = match input {
        PipeTy::Pair(a, b) => return assume_confined(a, b, block, span),
        PipeTy::Table(t) => t,
    };
    let mut errs = Vec::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Expr(e) => match &e.kind {
                ExprKind::Name(claim) if claim == "complete" => {
                    table.qualifiers.completeness = Completeness::Complete;
                }
                // The second claim ADR 0017 anticipated ("the block form
                // generalizes later without a surface change"): tie-freedom of a
                // scan's order key, ADR 0029 Decision 11's tier 3.  Needed
                // because the ordered primitives demand what no grading covers
                // for a computed or ungraded key.
                ExprKind::Name(claim) if claim == "arranged" => {
                    table.qualifiers.arranged = Arranged::Assumed;
                }
                // ADR 0048 decision 5.
                ExprKind::Name(claim) if claim == "confined" => errs.push(te(
                    "`confined` is a claim about a `split`'s two sides, so it \
                     belongs directly after the `split`, before the pair is \
                     taken apart",
                    e.span,
                )),
                _ => errs.push(te(
                    "`assume` accepts the claims `complete`, `arranged`, and, \
                     directly after a `split`, `confined`",
                    e.span,
                )),
            },
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } => {
                errs.push(te(
                    "`assume` blocks hold claims, not `let` bindings",
                    value.span,
                ));
            }
            Stmt::Assert(e) => {
                errs.push(te(
                    "use `completeness_check` for `assert`, not `assume`",
                    e.span,
                ));
            }
        }
    }
    if errs.is_empty() {
        Ok(PipeTy::Table(table))
    } else {
        Err(errs)
    }
}

/// `assume { confined }` directly after a `split` (ADR 0048 decision 5):
/// each side touches only itself at that split, a fact the checker could
/// not derive because a cross-row group of the input is not aligned with
/// the predicate.  The only claim a pair admits: the others are about one
/// table.
fn assume_confined(
    mut a: TableType,
    mut b: TableType,
    block: &Block,
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut errs = Vec::new();
    let mut claimed = false;
    for stmt in &block.stmts {
        match stmt {
            Stmt::Expr(e) if matches!(&e.kind, ExprKind::Name(c) if c == "confined") => {
                claimed = true;
            }
            Stmt::Expr(e) => errs.push(te(
                "over a pair, `assume` accepts only `confined`; claim the \
                 others of each side once the pair is taken apart",
                e.span,
            )),
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } => errs.push(te(
                "`assume` blocks hold claims, not `let` bindings",
                value.span,
            )),
            Stmt::Assert(e) => errs.push(te(
                "use `completeness_check` for `assert`, not `assume`",
                e.span,
            )),
        }
    }
    if claimed && errs.is_empty() {
        match Reach::assume_confined(&a.qualifiers.reach, &b.qualifiers.reach) {
            Ok((left, right)) => {
                a.qualifiers.reach = left;
                b.qualifiers.reach = right;
            }
            Err(message) => errs.push(te(message, span)),
        }
    } else if !claimed && errs.is_empty() {
        errs.push(te("`assume` over a pair claims `confined`", block.span));
    }
    if errs.is_empty() {
        Ok(PipeTy::Pair(a, b))
    } else {
        Err(errs)
    }
}

/// `require { confined P.p; supported P.p }` (ADR 0050 decision 3): demand
/// facts of the table at this point, a compile error when one does not
/// hold.  The input passes through unchanged.
fn op_require(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let [block_arg] = args else {
        return Err(error("`require` takes a `{ ... }` block of facts", span));
    };
    let ExprKind::Block(block) = &block_arg.kind else {
        return Err(error("`require` expects a `{ ... }` block", block_arg.span));
    };
    let table = match input {
        PipeTy::Table(t) => t,
        PipeTy::Pair(..) => {
            return Err(error(
                "`require` states facts of one table; take the pair apart first",
                span,
            ));
        }
    };
    const USAGE: &str = "`require` accepts the facts `confined P.p` and `supported P.p`, \
                         for a part `p` of a partition `P`";
    let mut errs = Vec::new();
    for stmt in &block.stmts {
        let fact = match stmt {
            Stmt::Expr(e) => e,
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } => {
                errs.push(te(
                    "`require` blocks hold facts, not `let` bindings",
                    value.span,
                ));
                continue;
            }
            Stmt::Assert(e) => {
                errs.push(te("`require` blocks hold facts, not `assert`s", e.span));
                continue;
            }
        };
        let ExprKind::App(head, arg) = &fact.kind else {
            errs.push(te(USAGE, fact.span));
            continue;
        };
        let (ExprKind::Name(word), ExprKind::Member(inner, part)) = (&head.kind, &arg.kind) else {
            errs.push(te(USAGE, fact.span));
            continue;
        };
        if word != "confined" && word != "supported" {
            errs.push(te(USAGE, head.span));
            continue;
        }
        let ExprKind::Name(partition) = &inner.kind else {
            errs.push(te(USAGE, arg.span));
            continue;
        };
        let Some(info) = sources.partitions.get(partition) else {
            errs.push(te(format!("unknown partition `{partition}`"), inner.span));
            continue;
        };
        let part = part.name.as_str();
        let Some(side) = info.side_of(part) else {
            errs.push(te(
                sources.unknown(&format!("{partition}.{part}")),
                arg.span,
            ));
            continue;
        };
        let reach = &table.qualifiers.reach;
        let entry = reach.splits.get(&info.id);
        let derives = entry.is_some() || !reach.roots.is_disjoint(&info.roots);
        if !derives {
            errs.push(te(
                format!(
                    "this table does not derive from `{partition}`, so it has no part \
                     to be {word} to"
                ),
                fact.span,
            ));
            continue;
        }
        if word == "confined" {
            errs.extend(confinement_errors(
                info,
                partition,
                part,
                entry,
                "this table",
                fact.span,
            ));
        } else {
            let outside = |cause: String| {
                te(
                    format!("this table has rows outside part `{part}` of `{partition}`: {cause}"),
                    fact.span,
                )
            };
            match entry {
                None => errs.push(outside(format!(
                    "it reads `{partition}`'s source directly, not one of its parts"
                ))),
                Some(s) => {
                    let lost: Vec<&String> = s
                        .reads
                        .iter()
                        .filter(|f| !reach.intact.contains(*f) || !table.key_names().contains(*f))
                        .collect();
                    if let Some(f) = lost.first() {
                        errs.push(outside(format!(
                            "the field `{f}` the part predicates read is no longer \
                             carried unchanged in the key"
                        )));
                    } else if s.supported == Some(side) {
                        // Every row lies in the part.
                    } else if let Some(other) = s.supported {
                        errs.push(outside(format!(
                            "its rows lie in part `{}`",
                            info.part_at(other)
                        )));
                    } else {
                        errs.push(outside(
                            "a union or population brought in rows of another part".to_string(),
                        ));
                    }
                }
            }
        }
    }
    if errs.is_empty() {
        Ok(PipeTy::Table(table))
    } else {
        Err(errs)
    }
}

/// The errors of `confined P.part` for a table whose entry at `P` is
/// `entry`, reported at `at`; `subject` names the table in the message.
fn confinement_errors(
    info: &PartitionInfo,
    partition: &str,
    part: &str,
    entry: Option<&SplitReach>,
    subject: &str,
    at: Span,
) -> Vec<TypeError> {
    // The parts the table's values depend on: one side, both, or, for a
    // table that reads the source outside its parts, every part.
    let touched: Vec<&str> = match entry.and_then(|s| s.touched.side()) {
        Some(s) => vec![info.part_at(s)],
        None => info.parts.iter().map(String::as_str).collect(),
    };
    let mut errs = Vec::new();
    for q in touched {
        if info.flows(q, part) {
            continue;
        }
        errs.push(te(
            format!(
                "{subject} depends on rows of part `{q}` of `{partition}`, which does not \
                 flow into `{part}`; compute the statistic from part `{part}` and look it \
                 up where it is needed"
            ),
            at,
        ));
        if let Some(widened) = entry.and_then(|s| s.widened) {
            errs.push(te(
                format!("this stage made the table depend on part `{q}`"),
                widened,
            ));
        }
    }
    errs
}

/// The demand every view makes without a `require` (ADR 0050 decision 7):
/// a view whose rows all come from one part of a partition is confined to
/// that part.  The part is the one `supported` records, which only the row
/// providers change, so a statistic demoted past the predicate's fields
/// still demands it.  A view over the source itself, or mixing rows of
/// several parts, demands nothing.  `at` is the view's name.
pub fn default_demands(sources: &Sources, table: &TableType, at: Span) -> Vec<TypeError> {
    let reach = &table.qualifiers.reach;
    let mut errs = Vec::new();
    for (partition, info) in &sources.partitions {
        let Some(entry) = reach.splits.get(&info.id) else {
            continue;
        };
        let Some(side) = entry.supported else {
            continue;
        };
        let part = info.part_at(side);
        errs.extend(confinement_errors(
            info,
            partition,
            part,
            Some(entry),
            &format!("this view's rows come from part `{part}`, and it"),
            at,
        ));
    }
    errs
}

/// A checked partition: what `require` needs, and each part's table by
/// part name.
pub type CheckedPartition = (PartitionInfo, Vec<(String, TableType)>);

/// Check a `partition` declaration against its source (ADR 0050 decisions
/// 1, 2, and 5), returning what `require` needs and each part's table.  A
/// part is a side of a split of the source under the partition's own
/// identity, so lineage and reach treat it as they treat a `split` side,
/// with one identity for the whole program.
pub fn type_partition(
    sources: &Sources,
    decl: &PartitionDecl,
) -> Result<CheckedPartition, Vec<TypeError>> {
    let mut errs = Vec::new();
    let names: Vec<&str> = decl.parts.iter().map(|p| p.name.name.as_str()).collect();
    let mut seen = BTreeSet::new();
    for p in &decl.parts {
        if !seen.insert(p.name.name.as_str()) {
            errs.push(te(format!("duplicate part `{}`", p.name.name), p.name.span));
        }
    }
    let last = decl.parts.len() - 1;
    for (i, p) in decl.parts.iter().enumerate() {
        match (&p.predicate, i == last) {
            (None, false) => errs.push(te("`otherwise` may only be the last part", p.body_span)),
            (Some(_), true) => errs.push(te(
                "the last part of a partition must be `otherwise`",
                p.body_span,
            )),
            _ => {}
        }
    }

    // The flow: known parts, no self-edge, acyclic, and transitively
    // closed.
    let mut flow: BTreeSet<(String, String)> = BTreeSet::new();
    for e in &decl.flow {
        let mut known = true;
        for end in [&e.from, &e.to] {
            if !names.contains(&end.name.as_str()) {
                known = false;
                errs.push(te(
                    format!("unknown part `{}` in the flow", end.name),
                    end.span,
                ));
            }
        }
        if !known {
            continue;
        }
        if e.from.name == e.to.name {
            errs.push(te(
                format!(
                    "every part reads itself, so the flow does not state `{0} -> {0}`",
                    e.from.name
                ),
                e.span,
            ));
            continue;
        }
        if !flow.insert((e.from.name.clone(), e.to.name.clone())) {
            errs.push(te(
                format!("the flow states `{} -> {}` twice", e.from.name, e.to.name),
                e.span,
            ));
        }
    }
    let edge_span = |a: &str, b: &str| {
        decl.flow
            .iter()
            .find(|e| e.from.name == a && e.to.name == b)
            .map_or(decl.span, |e| e.span)
    };
    for (p, q) in &flow {
        if p < q && flow.contains(&(q.clone(), p.clone())) {
            errs.push(te(
                format!("the flow between `{p}` and `{q}` runs both ways, so the parts are not separated"),
                edge_span(q, p),
            ));
        }
    }
    for (p, q) in &flow {
        for (q2, r) in &flow {
            if q == q2 && p != r && !flow.contains(&(p.clone(), r.clone())) {
                errs.push(te(
                    format!(
                        "the flow `{q} -> {r}` and `{p} -> {q}` let `{p}` reach `{r}`, so the \
                         flow must also state `{p} -> {r}`"
                    ),
                    edge_span(q, r),
                ));
            }
        }
    }
    // A longer cycle needs every edge closed transitively, which yields a
    // two-way pair, reported above; so acyclicity needs no separate pass.

    let source = match sources.get(&decl.source.name) {
        Some(PipeTy::Table(t)) => Some(t.clone()),
        Some(PipeTy::Pair(..)) => {
            errs.push(te(
                format!("`{}` is a pair of tables, not a source", decl.source.name),
                decl.source.span,
            ));
            None
        }
        None => {
            errs.push(te(sources.unknown(&decl.source.name), decl.source.span));
            None
        }
    };

    // Two parts in the first slice: reach records a split's touch as one
    // side or both (ADR 0050 decision 5).
    if decl.parts.len() != 2 {
        errs.push(te(
            format!(
                "a partition into {} parts is not yet supported; write exactly two parts",
                decl.parts.len()
            ),
            decl.name.span,
        ));
    }
    let Some(source) = source else {
        return Err(errs);
    };
    if !errs.is_empty() {
        return Err(errs);
    }
    let first = &decl.parts[0];
    let Some(predicate) = &first.predicate else {
        return Err(errs);
    };
    let (params, body) = lambda_params(&[predicate], "partition", 1, predicate.span)?;
    let ctx = Context::key(&sources.ambient, params[0], &source);
    if !matches!(
        type_expr(&ctx, body)?,
        Ty::Value {
            domain: ColumnType::Bool,
            opt: Optionality::Total,
        }
    ) {
        return Err(error(
            "a part's predicate must be a known boolean",
            body.span,
        ));
    }
    let id = split_id(decl.span);
    let reads = key_reads(params[0], body, &key_columns(&source));
    let (left_lineage, right_lineage) = source.qualifiers.lineage.split(id);
    let (mut left_reach, mut right_reach) = source.qualifiers.reach.split(id, reads);
    left_reach.mark_widened(decl.span);
    right_reach.mark_widened(decl.span);
    let mut left = split_side(&source, left_lineage);
    let mut right = split_side(&source, right_lineage);
    left.qualifiers.reach = left_reach;
    right.qualifiers.reach = right_reach;
    let info = PartitionInfo {
        id,
        parts: names.iter().map(|n| n.to_string()).collect(),
        flow,
        roots: source.qualifiers.reach.roots.clone(),
    };
    Ok((
        info,
        vec![(names[0].to_string(), left), (names[1].to_string(), right)],
    ))
}

/// `completeness_check { assert <bool>; ... }` (section 8, ADR 0017): a pipe
/// stage whose boolean asserts witness that the partition is complete over the
/// current key. Each assert is a boolean over the key context (`k`). Establishes
/// `Complete`; all other qualifiers preserved.
fn op_completeness_check(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [block_arg] = args else {
        return Err(error(
            "`completeness_check` takes a `{ assert ... }` block",
            span,
        ));
    };
    let ExprKind::Block(block) = &block_arg.kind else {
        return Err(error(
            "`completeness_check` expects a `{ ... }` block",
            block_arg.span,
        ));
    };
    let mut errs = Vec::new();
    let mut assert_count = 0;
    let ctx = Context::key(&sources.ambient, "k", &table);
    for stmt in &block.stmts {
        match stmt {
            Stmt::Assert(e) => {
                assert_count += 1;
                errs.extend(require_known_bool(&ctx, e));
            }
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } => {
                errs.push(te(
                    "a `completeness_check` block holds only `assert`s",
                    value.span,
                ));
            }
            Stmt::Expr(e) => {
                errs.push(te(
                    "a `completeness_check` block holds only `assert`s",
                    e.span,
                ));
            }
        }
    }
    if assert_count == 0 {
        errs.push(te(
            "`completeness_check` needs at least one `assert` to witness completeness",
            block.span,
        ));
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    table.qualifiers.completeness = Completeness::Complete;
    Ok(PipeTy::Table(table))
}

/// Decompose a curried application `f a b c` into the head `f` and the argument
/// list `[a, b, c]`. A non-application returns `(expr, [])`.
fn flatten_app(expr: &Expr) -> (&Expr, Vec<&Expr>) {
    let mut args = Vec::new();
    let mut cur = expr;
    while let ExprKind::App(func, arg) = &cur.kind {
        args.push(arg.as_ref());
        cur = func;
    }
    args.reverse();
    (cur, args)
}

/// Type a view body (a block hosting a pipeline, `docs/language/10-views.md`):
/// each `let` binding extends the source environment, and the final statement
/// is a trailing expression whose value is the materialized result. `assert`
/// (Tier B / completeness) is deferred.
pub fn type_view_body(sources: &Sources, block: &Block) -> Result<PipeTy, Vec<TypeError>> {
    let mut env = sources.clone();
    let mut errs = Vec::new();
    let mut result: Option<PipeTy> = None;
    let last = block.stmts.len().saturating_sub(1);
    for (i, stmt) in block.stmts.iter().enumerate() {
        match stmt {
            Stmt::Let { name, value, .. } => match type_pipeline(&env, value) {
                Ok(pipe) => env.bind(&name.name, pipe),
                Err(e) => errs.extend(e),
            },
            Stmt::LetPair {
                left,
                right,
                value,
                span,
            } => {
                if left.name == right.name && left.name != "_" {
                    errs.push(te(
                        format!("`{}` names both sides of the pair", left.name),
                        *span,
                    ));
                }
                // Each side keeps its type, sibling lineage tag included
                // (ADR 0047 decision 4); `_` discards a side.  A single table
                // is an error, but binding it to both names keeps later uses
                // from reporting the same mistake again as unknown sources.
                let sides = match type_pipeline(&env, value) {
                    Ok(PipeTy::Pair(a, b)) => Some((a, b)),
                    Ok(PipeTy::Table(t)) => {
                        errs.push(te(
                            "`let (a, b)` destructures a pair, such as a `split`'s result, \
                             but this is a single table",
                            value.span,
                        ));
                        Some((t.clone(), t))
                    }
                    Err(e) => {
                        errs.extend(e);
                        None
                    }
                };
                if let Some((a, b)) = sides {
                    for (name, side) in [(left, a), (right, b)] {
                        if name.name != "_" {
                            env.bind(&name.name, PipeTy::Table(side));
                        }
                    }
                }
            }
            Stmt::Assert(e) => {
                errs.push(te("`assert` in a view body is not yet supported", e.span));
            }
            Stmt::Expr(e) if i == last => match type_pipeline(&env, e) {
                Ok(pipe) => result = Some(pipe),
                Err(er) => errs.extend(er),
            },
            Stmt::Expr(e) => {
                errs.push(te(
                    "a view body allows only `let` bindings before its final result expression",
                    e.span,
                ));
            }
        }
    }
    // A trailing expression that failed has been reported already.
    let trailing_failed = matches!(block.stmts.last(), Some(Stmt::Expr(_))) && !errs.is_empty();
    match result {
        Some(pipe) if errs.is_empty() => Ok(pipe),
        Some(_) => Err(errs),
        None if trailing_failed => Err(errs),
        None => {
            errs.push(te("a view body must end in a table expression", block.span));
            Err(errs)
        }
    }
}

/// The free table names a view body reads, in order of appearance, each with
/// the span of its first use (ADR 0042 decision 2).
///
/// Mirrors [`type_pipeline`]'s structure rather than walking every name, so
/// only the positions that resolve a table count: pipeline position, a
/// join's right side, and `dense`'s population.  A column selector or a
/// lambda body naming a view is not a reference, and a name an earlier
/// `let` bound is local.
pub fn table_references(block: &Block) -> Vec<(String, Span)> {
    let mut local: Vec<&str> = Vec::new();
    let mut found: Vec<(String, Span)> = Vec::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { name, value, .. } => {
                pipeline_refs(value, &local, &mut found);
                local.push(&name.name);
            }
            Stmt::LetPair {
                left, right, value, ..
            } => {
                pipeline_refs(value, &local, &mut found);
                local.push(&left.name);
                local.push(&right.name);
            }
            Stmt::Expr(e) => pipeline_refs(e, &local, &mut found),
            Stmt::Assert(_) => {}
        }
    }
    found
}

fn pipeline_refs(expr: &Expr, local: &[&str], found: &mut Vec<(String, Span)>) {
    match &expr.kind {
        ExprKind::Name(name) => {
            if !local.contains(&name.as_str()) && !found.iter().any(|(n, _)| n == name) {
                found.push((name.clone(), expr.span));
            }
        }
        // A part `partition.part` (ADR 0050), reported with its dot.
        ExprKind::Member(..) => {
            if let Some(name) = table_name(expr)
                && !found.iter().any(|(n, _)| *n == name)
            {
                found.push((name, expr.span));
            }
        }
        ExprKind::Tuple(items) => {
            for item in items {
                pipeline_refs(item, local, found);
            }
        }
        ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
            pipeline_refs(lhs, local, found);
            stage_refs(rhs, false, local, found);
        }
        ExprKind::App(..) => stage_refs(expr, true, local, found),
        _ => {}
    }
}

/// The table names a stage's arguments read: the named table of a join or a
/// `dense`, and, for a bare application, the trailing input.
fn stage_refs(stage: &Expr, bare: bool, local: &[&str], found: &mut Vec<(String, Span)>) {
    let (head, mut args) = flatten_app(stage);
    if bare && let Some(input) = args.pop() {
        pipeline_refs(input, local, found);
    }
    let ExprKind::Name(op) = &head.kind else {
        return;
    };
    let named = match op.as_str() {
        "lookup" | "lookup_total" => args.first(),
        "dense" => args.get(1),
        _ => None,
    };
    if let Some(named) = named
        && table_name(named).is_some()
    {
        pipeline_refs(named, local, found);
    }
}

/// Rewrite every part reference `partition.part` in a table position to the
/// plain name `partition.part`, which a lowered body binds (ADR 0050).  The
/// positions are [`table_references`]'s, so a member access inside a lambda
/// is never touched.
pub fn rename_part_refs(block: &mut Block, parts: &BTreeSet<String>) {
    fn pipeline(expr: &mut Expr, parts: &BTreeSet<String>) {
        if matches!(expr.kind, ExprKind::Member(..))
            && let Some(name) = table_name(expr).filter(|n| parts.contains(n))
        {
            expr.kind = ExprKind::Name(name);
            return;
        }
        match &mut expr.kind {
            ExprKind::Tuple(items) => items.iter_mut().for_each(|i| pipeline(i, parts)),
            ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
                pipeline(lhs, parts);
                stage(rhs, false, parts);
            }
            ExprKind::App(..) => stage(expr, true, parts),
            _ => {}
        }
    }
    fn stage(expr: &mut Expr, bare: bool, parts: &BTreeSet<String>) {
        // The spine `op a b ... input`: read the operation first, then walk
        // the arguments mutably.
        let (head, args) = flatten_app(expr);
        let ExprKind::Name(op) = &head.kind else {
            return;
        };
        let named = match op.as_str() {
            "lookup" | "lookup_total" => Some(0),
            "dense" => Some(1),
            _ => None,
        };
        let n = args.len();
        let input = if bare { n.checked_sub(1) } else { None };
        let mut spine: Vec<&mut Expr> = Vec::new();
        let mut cur = expr;
        while let ExprKind::App(func, arg) = &mut cur.kind {
            spine.push(arg.as_mut());
            cur = func.as_mut();
        }
        spine.reverse();
        for (i, arg) in spine.into_iter().enumerate() {
            if Some(i) == input || Some(i) == named {
                pipeline(arg, parts);
            }
        }
    }
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } | Stmt::Expr(value) => {
                pipeline(value, parts)
            }
            Stmt::Assert(_) => {}
        }
    }
}

/// Type a view body and require it to materialize a single table (a view is not
/// a bare pair, `10-views.md`). Returns the output table type.
pub fn type_view(sources: &Sources, body: &Block) -> Result<TableType, Vec<TypeError>> {
    match type_view_body(sources, body)? {
        PipeTy::Table(table) => Ok(table),
        PipeTy::Pair(..) => Err(error(
            "a view must materialize a single table, not a pair",
            body.span,
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Column as StorageColumn, ColumnRole, ColumnType, Schema};
    use crate::reach::{Group, Touched};
    use crate::table::{Cardinality, Side};
    use mensura_syntax::StoreKind;

    fn scol(name: &str, ty: ColumnType, role: ColumnRole, optional: bool) -> StorageColumn {
        StorageColumn {
            name: name.to_string(),
            ty,
            role,
            optional,
            span: Span::new(0, 0),
        }
    }

    fn from_cols(store: &str, unit: &str, columns: Vec<StorageColumn>) -> TableType {
        TableType::from_store(&Schema {
            store: store.to_string(),
            kind: StoreKind::Store,
            unit: unit.to_string(),
            columns,
            cardinality: Cardinality::Singletons,
            foreign_keys: Vec::new(),
            lateness: Vec::new(),
            span: Span::new(0, 0),
        })
    }

    fn sample_sources() -> Sources {
        let readings = from_cols(
            "readings",
            "Reading",
            vec![
                scol("ts", ColumnType::Int, ColumnRole::Key, false),
                scol("machine", ColumnType::String, ColumnRole::Attr, false),
                scol("temperature", ColumnType::Real, ColumnRole::Attr, false),
                scol("taken_at", ColumnType::Date, ColumnRole::Attr, false),
                scol("peak", ColumnType::Real, ColumnRole::Attr, true),
                scol("flag", ColumnType::Bool, ColumnRole::Attr, false),
                scol("note", ColumnType::String, ColumnRole::Attr, true),
            ],
        );
        let machines = from_cols(
            "machines",
            "Machine",
            vec![
                scol("machine", ColumnType::String, ColumnRole::Key, false),
                scol("vendor", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        Sources::new()
            .with("readings", readings)
            .with("machines", machines)
            .with_ambient(ambient_with_modules(&["bag", "series"]))
    }

    /// The ambient a program gets from `import bag` (ADR 0031, Decision 8).
    /// These tests type pipeline *expressions* rather than whole programs, so
    /// there is no `import` item to resolve; injecting the module's env here
    /// is the equivalent, and keeps the fixtures reading as a user would
    /// write them.
    fn ambient_with_bag() -> crate::expr_check::Ambient {
        ambient_with_modules(&["bag"])
    }

    /// The ambient a program gets from importing each named bundled module.
    /// These tests type bare pipelines, so there is no `import` item to
    /// resolve; injecting the modules' envs is the equivalent.
    fn ambient_with_modules(names: &[&str]) -> crate::expr_check::Ambient {
        let mut ambient = crate::expr_check::intrinsics();
        for name in names {
            let env = crate::modules::bundled(name)
                .unwrap_or_else(|| panic!("`{name}` is bundled"))
                .as_ref()
                .unwrap_or_else(|e| panic!("`{name}` resolves cleanly: {e:?}"));
            let members = env
                .values
                .iter()
                .filter_map(|(n, v)| Some((n.clone(), v.ty()?)))
                .collect();
            ambient.insert((*name).to_string(), crate::expr_check::Ty::Record(members));
        }
        ambient
    }

    /// The bundled module environments as `Sources::with_consts` wants
    /// them: `window`'s extents are compile-time *values*, so the ambient's
    /// types are not enough (ADR 0037 decision 3).
    fn modules_map(names: &[&str]) -> BTreeMap<String, &'static crate::modules::ModuleEnv> {
        names
            .iter()
            .map(|name| {
                let env = crate::modules::bundled(name)
                    .unwrap_or_else(|| panic!("`{name}` is bundled"))
                    .as_ref()
                    .unwrap_or_else(|e| panic!("`{name}` resolves cleanly: {e:?}"));
                ((*name).to_string(), env)
            })
            .collect()
    }

    /// The fleet's shape in miniature: a registry keyed by
    /// `(machine_id, taken_at)` with an `instant` point and a declared
    /// intake contract, which is what `window` needs and `sample_sources`
    /// (whose `taken_at` is a `date` attribute) cannot provide.
    fn windowed_sources(with_contract: bool) -> Sources {
        let schema = Schema {
            store: "readings".to_string(),
            kind: StoreKind::Registry,
            unit: "Reading".to_string(),
            columns: vec![
                scol("machine_id", ColumnType::String, ColumnRole::Key, false),
                scol("taken_at", ColumnType::Instant, ColumnRole::Key, false),
                scol("temperature", ColumnType::Real, ColumnRole::Attr, false),
                scol("seq", ColumnType::Int, ColumnRole::Attr, false),
                scol("day", ColumnType::Date, ColumnRole::Attr, false),
                scol("peak", ColumnType::Real, ColumnRole::Attr, true),
                scol("note", ColumnType::String, ColumnRole::Attr, true),
            ],
            cardinality: Cardinality::Singletons,
            foreign_keys: Vec::new(),
            lateness: if with_contract {
                vec![crate::model::Lateness {
                    column: "taken_at".to_string(),
                    bound: 600_000,
                    grain: vec!["machine_id".to_string()],
                    span: Span::new(0, 0),
                }]
            } else {
                Vec::new()
            },
            span: Span::new(0, 0),
        };
        // The population `dense` completes a grid over (ADR 0038 decision 3):
        // keyed like the windowed rows without the window column, with an
        // absolute lower bound and one calendar column to reject against.
        let machines = Schema {
            store: "machines".to_string(),
            kind: StoreKind::Store,
            unit: "Machine".to_string(),
            columns: vec![
                scol("machine_id", ColumnType::String, ColumnRole::Key, false),
                scol("activated", ColumnType::Instant, ColumnRole::Attr, false),
                scol("commissioned", ColumnType::Date, ColumnRole::Attr, false),
                scol("retired", ColumnType::Instant, ColumnRole::Attr, true),
            ],
            cardinality: Cardinality::Singletons,
            foreign_keys: Vec::new(),
            lateness: Vec::new(),
            span: Span::new(0, 0),
        };
        Sources::new()
            .with("readings", TableType::from_store(&schema))
            .with("machines", TableType::from_store(&machines))
            .with_ambient(ambient_with_modules(&["bag", "series", "si"]))
            .with_consts(BTreeMap::new(), modules_map(&["si"]))
    }

    fn pipe_ty(sources: &Sources, src: &str) -> Result<PipeTy, Vec<TypeError>> {
        let toks = mensura_syntax::tokenize(src).expect("lex");
        let expr = mensura_syntax::parse_expr(&toks).expect("parse");
        type_pipeline(sources, &expr)
    }

    fn table_of(pipe: PipeTy) -> TableType {
        match pipe {
            PipeTy::Table(t) => t,
            PipeTy::Pair(..) => panic!("expected a single table, found a pair"),
        }
    }

    #[test]
    fn source_name_is_its_table() {
        let s = sample_sources();
        let PipeTy::Table(t) = pipe_ty(&s, "readings").expect("a table") else {
            panic!("readings should be a table");
        };
        assert_eq!(t.content.key[0].name, "ts");
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn unknown_source_errors() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "ghost").expect_err("unknown source");
        assert!(errs[0].message.contains("unknown source `ghost`"));
    }

    #[test]
    fn tuple_of_two_is_a_pair() {
        let s = sample_sources();
        assert!(matches!(
            pipe_ty(&s, "(readings, readings)"),
            Ok(PipeTy::Pair(..))
        ));
    }

    #[test]
    fn unknown_operation_errors() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> nope").expect_err("unknown op");
        assert!(errs[0].message.contains("unsupported operation `nope`"));
    }

    #[test]
    fn unknown_source_suggests_a_close_name() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readngs").expect_err("typo");
        assert!(errs[0].message.contains("did you mean `readings`?"));
    }

    #[test]
    fn unknown_operation_suggests_a_close_name() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> demot machine").expect_err("typo");
        assert!(errs[0].message.contains("did you mean `demote`?"));
    }

    #[test]
    fn promote_promotes_a_total_column() {
        let s = sample_sources();
        let t = table_of(pipe_ty(&s, "readings |> promote machine").expect("ok"));
        assert!(t.content.key.iter().any(|c| c.name == "machine"));
        assert!(!t.content.columns.iter().any(|c| c.name == "machine"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn promote_rejects_optional_column() {
        let s = sample_sources();
        // `note` is key-eligible (string) but optional.
        let errs = pipe_ty(&s, "readings |> promote note").expect_err("optional");
        assert!(errs[0].message.contains("to be total"));
    }

    #[test]
    fn promote_rejects_real_column() {
        let s = sample_sources();
        // `temperature` is a real measurement: not key-eligible (ADR 0014).
        let errs = pipe_ty(&s, "readings |> promote temperature").expect_err("real");
        assert!(errs[0].message.contains("key-eligible"));
    }

    #[test]
    fn promote_unknown_column_errors() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> promote bogus").expect_err("unknown column");
        assert!(errs[0].message.contains("unknown column `bogus`"));
    }

    #[test]
    fn map_derives_columns_preserving_cardinality() {
        let s = sample_sources();
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> flat_map |k, r| (.hot = r.temperature > 30.0)",
            )
            .expect("ok"),
        );
        assert!(t.content.key.iter().any(|c| c.name == "ts"));
        assert_eq!(t.content.columns.len(), 1);
        assert_eq!(t.content.columns[0].name, "hot");
        assert_eq!(t.content.columns[0].domain, ColumnType::Bool);
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn map_propagates_field_errors() {
        let s = sample_sources();
        // `peak` is a `real?`, so `+ 1` is an int/real mismatch: optionality
        // lifts (ADR 0039), the domain rule still rejects.
        let errs =
            pipe_ty(&s, "readings |> flat_map |k, r| (.x = r.peak + 1)").expect_err("mismatch");
        assert!(errs[0].message.contains("same type"));
    }

    #[test]
    fn map_keeps_the_value_row() {
        let s = sample_sources();
        // `|k, r| r` is the identity: the value columns are preserved, the key
        // and cardinality unchanged (ADR 0015).
        let t = table_of(pipe_ty(&s, "readings |> flat_map |k, r| r").expect("ok"));
        assert!(t.content.key.iter().any(|c| c.name == "ts"));
        for name in ["machine", "temperature", "peak", "flag", "note"] {
            assert!(t.content.columns.iter().any(|c| c.name == name), "{name}");
        }
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    fn column_names(t: &TableType) -> Vec<&str> {
        t.content.columns.iter().map(|c| c.name.as_str()).collect()
    }

    #[test]
    fn a_spread_is_the_whole_row() {
        let s = sample_sources();
        // `(...r)` is exactly `r`, and a computed field joins the spread's
        // columns in canonical order, by name (ADR 0043 decision 4).
        let whole = table_of(pipe_ty(&s, "readings |> flat_map |k, r| r").expect("ok"));
        let spread = table_of(pipe_ty(&s, "readings |> flat_map |k, r| (...r)").expect("ok"));
        assert_eq!(column_names(&whole), column_names(&spread));
        assert_eq!(whole.qualifiers.totality, spread.qualifiers.totality);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> flat_map |k, r| (.hot = r.temperature > 1.0, ...r)",
            )
            .expect("ok"),
        );
        let mut expected = vec!["hot"];
        expected.extend(column_names(&whole));
        expected.sort_unstable();
        assert_eq!(column_names(&t), expected);
    }

    #[test]
    fn an_override_is_the_same_record_wherever_it_is_written() {
        let s = sample_sources();
        let whole = table_of(pipe_ty(&s, "readings |> flat_map |k, r| r").expect("ok"));
        for body in [
            "(.temperature = r.temperature * 2.0, ...r)",
            "(...r, .temperature = r.temperature * 2.0)",
        ] {
            let src = format!("readings |> flat_map |k, r| {body}");
            let t = table_of(pipe_ty(&s, &src).expect("ok"));
            assert_eq!(column_names(&t), column_names(&whole), "{body}");
        }
        // An override may change the column's type and totality.
        let t =
            table_of(pipe_ty(&s, "readings |> flat_map |k, r| (.peak = 0.0, ...r)").expect("ok"));
        assert!(t.qualifiers.totality.is_total("peak"));
    }

    #[test]
    fn record_collisions_are_errors() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> flat_map |k, r| (.a = 1, .a = 2)")
            .expect_err("explicit twice");
        assert!(errs[0].message.contains("set twice"), "{}", errs[0].message);
        let errs =
            pipe_ty(&s, "readings |> flat_map |k, r| (...r, ...r)").expect_err("spread twice");
        assert!(
            errs[0].message.contains("two spreads"),
            "{}",
            errs[0].message
        );
    }

    #[test]
    fn a_spread_needs_a_path_to_a_record() {
        let s = sample_sources();
        let errs =
            pipe_ty(&s, "readings |> flat_map |k, r| (...r.temperature)").expect_err("a value");
        assert!(
            errs[0].message.contains("single value"),
            "{}",
            errs[0].message
        );
        let errs = pipe_ty(
            &s,
            "readings |> flat_map |k, r| (...(if r.flag then r else r))",
        )
        .expect_err("not a path");
        assert!(errs[0].message.contains("path"), "{}", errs[0].message);
        let errs = pipe_ty(&s, "readings |> flat_map |k, r| (...k, ...r)").expect_err("the key");
        assert!(
            errs[0].message.contains("key column `ts`"),
            "{}",
            errs[0].message
        );
    }

    #[test]
    fn rows_written_in_another_order_unify() {
        // Column order carries no meaning (ADR 0043 decision 4).
        let s = sample_sources();
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> flat_map |k, r| if r.flag then (.a = 1, ...r) else (...r, .a = 2)",
            )
            .expect("one schema"),
        );
        assert!(column_names(&t).contains(&"a"));
        assert!(column_names(&t).is_sorted());
    }

    #[test]
    fn a_union_matches_columns_by_name() {
        // The store lists its attributes as declared, the spread row by name;
        // the union takes them as the same schema (ADR 0043 decision 4).
        let s = sample_sources();
        let store = table_of(pipe_ty(&s, "readings").expect("ok"));
        let spread = table_of(pipe_ty(&s, "readings |> flat_map |k, r| (...r)").expect("ok"));
        assert_ne!(column_names(&store), column_names(&spread));
        pipe_ty(
            &s,
            "(readings, readings |> flat_map |k, r| (...r)) |> union",
        )
        .expect("the same columns in another order");
        let errs = pipe_ty(
            &s,
            "(readings, readings |> flat_map |k, r| (.extra = 1, ...r)) |> union",
        )
        .expect_err("a column more");
        assert!(
            errs[0].message.contains("same schema"),
            "{}",
            errs[0].message
        );
    }

    #[test]
    fn a_spread_fiber_is_window_shaped() {
        let s = sample_sources();
        // `...b` is one bag-valued field per column, so beside a window value
        // it is the window shape, one row per input row (ADR 0043 decision 2).
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> map_bags |k, b| \
                 (.prev = series.lag (|r| r.temperature) (|r| k.ts) b, ...b)",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
        assert!(column_names(&t).contains(&"prev"));
        assert!(column_names(&t).contains(&"machine"));
        // Beside an aggregate it is the rejected mix, and the error says why.
        let errs = pipe_ty(&s, "readings |> map_bags |k, b| (.n = #b, ...b)").expect_err("mix");
        assert!(
            errs[0].message.contains("spread `...b`"),
            "{}",
            errs[0].message
        );
    }

    #[test]
    fn map_bags_may_not_set_the_key() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> map_bags |k, b| (.ts = k.ts, .n = #b)")
            .expect_err("sets the key");
        assert!(
            errs[0].message.contains("key column `ts`"),
            "{}",
            errs[0].message
        );
    }

    #[test]
    fn map_filters_by_dropping_a_branch() {
        let s = sample_sources();
        // `if r.flag then r else ()` keeps or drops a row: a filter, still
        // `Singletons` (max collection size is 1).
        let t = table_of(
            pipe_ty(&s, "readings |> flat_map |_, r| if r.flag then r else ()").expect("ok"),
        );
        assert!(t.content.columns.iter().any(|c| c.name == "temperature"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn map_expands_to_a_bag() {
        let s = sample_sources();
        // A two-row collection expands each input row: cardinality becomes `Bag`.
        let t = table_of(pipe_ty(&s, "readings |> flat_map |k, r| (r, r)").expect("ok"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
    }

    #[test]
    fn map_that_always_drops_cannot_infer_schema() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> flat_map |k, r| ()").expect_err("no schema");
        assert!(errs[0].message.contains("infer the output"));
    }

    #[test]
    fn map_row_may_not_set_the_index() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> flat_map |k, r| (.ts = 1)").expect_err("key column");
        assert!(errs[0].message.contains("key column `ts`"));
    }

    #[test]
    fn map_bags_summarizes_to_singletons() {
        let s = sample_sources();
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine \
                 |> map_bags |k, b| (.temp_mean = bag.sum b.temperature / cast[real] #b, .temp_max = bag.max b.temperature)",
            )
            .expect("ok"),
        );
        assert!(t.content.key.iter().any(|c| c.name == "machine"));
        assert!(t.content.columns.iter().any(|c| c.name == "temp_mean"));
        assert!(t.content.columns.iter().any(|c| c.name == "temp_max"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn map_bags_rejects_non_numeric_aggregate() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> map_bags |k, b| (.m = bag.sum b.machine)")
            .expect_err("non-numeric");
        // The demand now comes from the combiner table rather than from a
        // per-aggregate signature: `bag.sum` is `fold `+``, and the `+` row
        // folds a numeric domain (ADR 0031, Decision 6).
        assert!(
            errs[0].message.contains("folds a numeric domain"),
            "got: {}",
            errs[0].message
        );
    }

    #[test]
    fn map_bags_with_a_bag_field_stays_a_bag() {
        let s = sample_sources();
        // A bag-valued field is the window shape: one output row per input row.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> map_bags |k, b| (.temps = b.temperature)",
            )
            .expect("ok"),
        );
        assert!(t.content.columns.iter().any(|c| c.name == "temps"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
    }

    #[test]
    fn map_bags_rejects_mixed_aggregate_and_window() {
        let s = sample_sources();
        let errs = pipe_ty(
            &s,
            "readings |> map_bags |k, b| (.m = bag.sum b.temperature, .t = b.temperature)",
        )
        .expect_err("mixed");
        assert!(errs.iter().any(|e| e.message.contains("not a mix")));
    }

    #[test]
    fn split_yields_disjoint_halves() {
        let s = sample_sources();
        let PipeTy::Pair(a, b) = pipe_ty(&s, "readings |> split |k| k.ts > 100").expect("ok")
        else {
            panic!("split yields a pair");
        };
        assert!(a.qualifiers.lineage.disjoint(&b.qualifiers.lineage));
        assert_eq!(a.content, b.content);
        assert_eq!(a.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn split_rejects_non_bool_predicate() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> split |k| k.ts").expect_err("non-bool");
        assert!(errs[0].message.contains("must be a known boolean"));
    }

    #[test]
    fn split_predicate_sees_only_index() {
        let s = sample_sources();
        // `machine` is a column, not in the key, so it is unknown in the key.
        let errs = pipe_ty(&s, "readings |> split |k| k.machine == \"m1\"").expect_err("unknown");
        assert!(errs[0].message.contains("unknown column `machine`"));
    }

    #[test]
    fn bind_reconstructs_disjoint_split() {
        let s = sample_sources();
        let t = table_of(pipe_ty(&s, "readings |> split |k| k.ts > 100 |> union").expect("ok"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn bind_of_overlapping_inputs_is_a_bag() {
        let s = sample_sources();
        let t = table_of(pipe_ty(&s, "(readings, readings) |> union").expect("ok"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
    }

    #[test]
    fn bind_requires_a_pair() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> union").expect_err("not a pair");
        assert!(errs[0].message.contains("expects a pair"));
    }

    #[test]
    fn lookup_adds_optional_columns() {
        let s = sample_sources();
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> lookup machines |_, r| (.machine = r.machine)",
            )
            .expect("ok"),
        );
        assert!(t.content.columns.iter().any(|c| c.name == "vendor"));
        assert!(t.qualifiers.totality.is_optional("vendor"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn lookup_total_keeps_totality() {
        let s = sample_sources();
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> lookup_total machines |_, r| (.machine = r.machine)",
            )
            .expect("ok"),
        );
        assert!(t.qualifiers.totality.is_total("vendor"));
    }

    /// `sample_sources` with `machines` a bag (several rows per machine),
    /// complete or not.
    fn bag_machines(complete: bool) -> Sources {
        let mut machines = from_cols(
            "machines",
            "Machine",
            vec![
                scol("machine", ColumnType::String, ColumnRole::Key, false),
                scol("vendor", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        machines.qualifiers.cardinality = Cardinality::Bag;
        machines.qualifiers.completeness = if complete {
            Completeness::Complete
        } else {
            Completeness::Incomplete
        };
        sample_sources().with("machines", machines)
    }

    #[test]
    fn lookup_into_a_bag_is_a_bag() {
        for op in ["lookup", "lookup_total"] {
            let t = table_of(
                pipe_ty(
                    &bag_machines(true),
                    &format!("readings |> {op} machines (|_, r| (.machine = r.machine))"),
                )
                .expect("ok"),
            );
            assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
            // A singletons left side and a complete right bag: whole.
            assert_eq!(t.qualifiers.completeness, Completeness::Complete);
        }
    }

    #[test]
    fn lookup_into_a_partial_bag_is_partial() {
        let t = table_of(
            pipe_ty(
                &bag_machines(false),
                "readings |> lookup machines |_, r| (.machine = r.machine)",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.completeness, Completeness::Incomplete);
        // So a reducer downstream carries the obligation.
        let errs = pipe_ty(
            &bag_machines(false),
            "readings |> lookup machines |_, r| (.machine = r.machine) \
             |> map_bags |k, b| (.n = #b)",
        )
        .expect_err("partial");
        assert!(errs[0].message.contains("needs completeness"));
    }

    #[test]
    fn join_key_domain_must_match() {
        let s = sample_sources();
        // `ts` is a number, but `machines` is keyed by a string.
        let errs = pipe_ty(&s, "readings |> lookup machines |k, r| (.machine = k.ts)")
            .expect_err("domain");
        assert!(
            errs[0].message.contains(
                "`machine` is a `string` key field of `machines`, but the record gives an `int`"
            ),
            "{}",
            errs[0].message
        );
    }

    /// Sources for record keys: `visits` keyed by two fields, `sites` by
    /// one, and `homes` whose `home` attribute is a reference to a site.
    fn record_key_sources() -> Sources {
        let visits = from_cols(
            "visits",
            "Visit",
            vec![
                scol("cohort", ColumnType::String, ColumnRole::Key, false),
                scol("id", ColumnType::Int, ColumnRole::Key, false),
                scol("score", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        let admissions = from_cols(
            "admissions",
            "Admission",
            vec![
                scol("cohort", ColumnType::String, ColumnRole::Key, false),
                scol("patient_id", ColumnType::Int, ColumnRole::Key, false),
                scol("ward", ColumnType::String, ColumnRole::Attr, true),
            ],
        );
        let sites = from_cols(
            "sites",
            "Site",
            vec![
                scol("code", ColumnType::String, ColumnRole::Key, false),
                scol("region", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        let homes = from_cols(
            "homes",
            "Home",
            vec![
                scol("id", ColumnType::Int, ColumnRole::Key, false),
                scol("home.code", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        pal_sources()
            .with("visits", visits)
            .with("admissions", admissions)
            .with("sites", sites)
            .with("homes", homes)
    }

    #[test]
    fn a_lookup_key_is_a_record_of_the_right_key() {
        let s = record_key_sources();
        // Two fields, by name and in either order, renamed on the left.
        for key in [
            "(.cohort = k.cohort, .id = k.id)",
            "(.id = k.id, .cohort = k.cohort)",
        ] {
            let t =
                table_of(pipe_ty(&s, &format!("pals |> lookup visits |k, _| {key}")).expect(key));
            assert!(t.content.columns.iter().any(|c| c.name == "score"));
        }
        pipe_ty(
            &s,
            "admissions |> lookup visits |k, _| (.cohort = k.cohort, .id = k.patient_id)",
        )
        .expect("renamed");
        // The left key itself, when the field names agree.
        pipe_ty(&s, "pals |> lookup visits |k, _| k").expect("identity");
        // A reference is the record of its unit's key.
        pipe_ty(&s, "homes |> lookup sites |_, r| r.home").expect("reference");
    }

    #[test]
    fn a_bare_lookup_key_is_rejected_with_the_record_to_write() {
        let s = record_key_sources();
        let errs = pipe_ty(&s, "pals |> lookup cohorts |_, r| r.friend").expect_err("bare");
        assert!(
            errs[0].message.contains("write `(.cohort = ...)`"),
            "{}",
            errs[0].message
        );
    }

    #[test]
    fn a_lookup_key_record_must_be_exactly_the_right_key() {
        let s = record_key_sources();
        // A prefix: the plain missing field gets the `demote` hint.
        let errs =
            pipe_ty(&s, "pals |> lookup visits |k, _| (.cohort = k.cohort)").expect_err("prefix");
        assert!(
            errs[0].message.contains("`demote id` on `visits`"),
            "{}",
            errs[0].message
        );
        // An extra field names the right key's fields.
        let errs = pipe_ty(
            &s,
            "pals |> lookup visits |k, r| (.cohort = k.cohort, .id = k.id, .friend = r.friend)",
        )
        .expect_err("extra");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("`visits` has no key field `friend`")),
            "{errs:?}"
        );
        // An optional value has no key to match.
        let errs = pipe_ty(&s, "admissions |> lookup sites |_, r| (.code = r.ward)")
            .expect_err("optional");
        assert!(
            errs[0].message.contains("discharge it with `??`"),
            "{}",
            errs[0].message
        );
        pipe_ty(
            &s,
            "admissions |> lookup sites |_, r| (.code = r.ward ?? \"none\")",
        )
        .expect("discharged");
    }

    #[test]
    fn only_a_one_label_projection_is_an_aligned_lookup() {
        // `(.cohort = k.cohort)` is today's aligned case; a two-field key
        // into the same statistic is not recognized as aligned.
        let s = patient_sources();
        let (north, _) = pair_of(
            pipe_ty(
                &s,
                "patients |> lookup cohort_mean |k, r| (.cohort = k.cohort) \
                 |> split |k| k.cohort == \"north\"",
            )
            .expect("ok"),
        );
        let (_, touched) = only_split(&north);
        assert_eq!(touched, Touched::Left);
    }

    /// A homogeneous wide source, the shape `unpivot` folds: all attributes
    /// share one domain. `sparse` marks `hi` optional.
    fn wide_source(sparse: bool) -> Sources {
        let wide = from_cols(
            "wide",
            "Slot",
            vec![
                scol("ts", ColumnType::Int, ColumnRole::Key, false),
                scol("lo", ColumnType::Real, ColumnRole::Attr, false),
                scol("hi", ColumnType::Real, ColumnRole::Attr, sparse),
            ],
        );
        Sources::new()
            .with("wide", wide)
            .with_ambient(ambient_with_bag())
    }

    #[test]
    fn unpivot_folds_all_attributes_and_establishes_exhaustive() {
        let s = wide_source(false);
        let t = table_of(pipe_ty(&s, "wide |> unpivot metric reading").expect("ok"));
        let metric = t
            .content
            .key
            .iter()
            .find(|c| c.name == "metric")
            .expect("metric in the key");
        assert!(matches!(metric.domain, ColumnType::Enum { .. }));
        assert_eq!(t.content.columns.len(), 1);
        assert_eq!(t.content.columns[0].name, "reading");
        // Drop semantics: the long value column is total by construction.
        assert!(t.qualifiers.totality.is_total("reading"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
        // Every folded column is total: the rectangle holds by mechanism
        // (`unpivotDrop_exhaustive`).
        assert!(t.qualifiers.exhaustive.contains("metric"));
    }

    #[test]
    fn unpivot_of_an_optional_column_establishes_nothing() {
        let s = wide_source(true);
        let t = table_of(pipe_ty(&s, "wide |> unpivot metric reading").expect("ok"));
        // The dropped cells leave holes: no rectangle fact; the value column
        // is still total (a missing cell yields no row).
        assert!(t.qualifiers.exhaustive.is_empty());
        assert!(t.qualifiers.totality.is_total("reading"));
    }

    #[test]
    fn unpivot_rejects_mismatched_domains() {
        let s = sample_sources();
        // `readings` mixes real, bool, and string attributes: no shared domain.
        let errs = pipe_ty(&s, "readings |> unpivot metric reading").expect_err("domain mismatch");
        assert!(errs[0].message.contains("share one domain"));
    }

    #[test]
    fn unpivot_needs_an_attribute_to_fold() {
        let bare = from_cols(
            "bare",
            "Slot",
            vec![scol("ts", ColumnType::Int, ColumnRole::Key, false)],
        );
        let s = Sources::new()
            .with("bare", bare)
            .with_ambient(ambient_with_bag());
        let errs = pipe_ty(&s, "bare |> unpivot metric reading").expect_err("no attributes");
        assert!(errs[0].message.contains("at least one attribute"));
    }

    #[test]
    fn unpivot_rejects_the_retired_column_list() {
        let s = wide_source(false);
        // ADR 0016's list form is gone: the fold is total over the attributes.
        let errs = pipe_ty(&s, "wide |> unpivot metric reading (lo, hi)").expect_err("list form");
        assert!(errs[0].message.contains("folds all attribute columns"));
    }

    /// A source with a non-key `enum` column: `pivot` rejects it with the
    /// `promote` hint (the bag long form is composition, ADR 0020).
    fn enum_source() -> Sources {
        let obs = from_cols(
            "obs",
            "Obs",
            vec![
                scol("ts", ColumnType::Int, ColumnRole::Key, false),
                scol(
                    "metric",
                    ColumnType::Enum {
                        name: "Metric".to_string(),
                        variants: vec!["lo".to_string(), "hi".to_string()],
                        ordered: false,
                    },
                    ColumnRole::Attr,
                    false,
                ),
                scol("reading", ColumnType::Real, ColumnRole::Attr, false),
                scol("tag", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        Sources::new()
            .with("obs", obs)
            .with_ambient(ambient_with_bag())
    }

    #[test]
    fn pivot_inverts_unpivot_with_no_discharge() {
        let s = wide_source(false);
        let whole = table_of(pipe_ty(&s, "wide").expect("source"));
        let t = table_of(
            pipe_ty(&s, "wide |> unpivot metric reading |> pivot metric reading").expect("ok"),
        );
        // The round trip restores the wide content with no `assume` and no
        // completeness discharge (`pivot_unpivotDrop`); the rectangle
        // established by `unpivot` upgrades the spread columns to total.
        assert_eq!(t.content, whole.content);
        assert!(t.qualifiers.totality.is_total("lo"));
        assert!(t.qualifiers.totality.is_total("hi"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
        // `pivot` drops lineage (`pivot_not_splitInvariant`) and consumes the
        // rectangle.
        assert_eq!(t.qualifiers.lineage, Lineage::root());
        assert!(t.qualifiers.exhaustive.is_empty());
    }

    #[test]
    fn pivot_of_a_sparse_fold_spreads_optional_columns() {
        let s = wide_source(true);
        // `hi` is optional: `unpivot` establishes nothing, and `pivot`
        // honestly yields optional spread columns (no obligation, ADR 0020).
        let t = table_of(
            pipe_ty(&s, "wide |> unpivot metric reading |> pivot metric reading").expect("ok"),
        );
        assert!(t.qualifiers.totality.is_optional("lo"));
        assert!(t.qualifiers.totality.is_optional("hi"));
    }

    #[test]
    fn pivot_rejects_an_attribute_name_column() {
        let s = enum_source();
        // `metric` sits in attribute position: the bag long form is reachable
        // by composition, so the rejection points at `promote`.
        let errs = pipe_ty(&s, "obs |> pivot metric reading").expect_err("attribute position");
        assert!(errs[0].message.contains("promote"));
    }

    #[test]
    fn pivot_after_promote_spreads_a_promoted_enum() {
        let s = enum_source();
        let t = table_of(
            pipe_ty(
                &s,
                "obs |> flat_map |_, r| (.metric = r.metric, .reading = r.reading) \
                 |> promote metric |> pivot metric reading",
            )
            .expect("ok"),
        );
        assert!(t.content.columns.iter().any(|c| c.name == "lo"));
        assert!(t.content.columns.iter().any(|c| c.name == "hi"));
        // Stored sparse data pivots directly: no rectangle fact, so the
        // spread columns are honestly optional (ADR 0020).
        assert!(t.qualifiers.totality.is_optional("lo"));
        assert!(t.qualifiers.totality.is_optional("hi"));
    }

    #[test]
    fn pivot_demands_singletons() {
        let s = wide_source(false);
        // A bag input (expanded by map) cannot pivot: cells are not card <= 1.
        let errs = pipe_ty(
            &s,
            "wide |> unpivot metric reading |> flat_map |k, r| (r, r) |> pivot metric reading",
        )
        .expect_err("bag");
        assert!(errs[0].message.contains("singletons"));
    }

    #[test]
    fn pivot_name_column_must_be_enum() {
        let s = sample_sources();
        // `ts` is an key column, but `int` is not finite-enumerable.
        let errs = pipe_ty(&s, "readings |> promote machine |> pivot ts machine")
            .expect_err("not enumerable");
        assert!(errs[0].message.contains("finite-enumerable"));
    }

    #[test]
    fn pivot_requires_the_value_to_be_the_only_attribute() {
        let s = wide_source(false);
        // A surviving second attribute must be dropped or aggregated first.
        let errs = pipe_ty(
            &s,
            "wide |> unpivot metric reading \
             |> flat_map |_, r| (.reading = r.reading, .extra = 1) \
             |> pivot metric reading",
        )
        .expect_err("extra attribute");
        assert!(errs[0].message.contains("only attribute"));
    }

    #[test]
    fn pivot_must_leave_an_index_column() {
        // A long table keyed by the name axis alone cannot pivot.
        let long = from_cols(
            "long",
            "Slot",
            vec![
                scol(
                    "metric",
                    ColumnType::Enum {
                        name: "Metric".to_string(),
                        variants: vec!["lo".to_string(), "hi".to_string()],
                        ordered: false,
                    },
                    ColumnRole::Key,
                    false,
                ),
                scol("reading", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        let s = Sources::new()
            .with("long", long)
            .with_ambient(ambient_with_bag());
        let errs = pipe_ty(&s, "long |> pivot metric reading").expect_err("empty key");
        assert!(errs[0].message.contains("at least one key"));
    }

    #[test]
    fn demote_clears_completeness_on_a_genuine_coarsening() {
        let s = sample_sources();
        // Promote `machine`, establish completeness, then genuinely coarsen
        // by dropping `ts`: result is a bag (no grading fits the retained
        // key) and the fact is **forfeited** (ADR 0035), establish step
        // notwithstanding: an absent fine key becomes a gap inside a coarse
        // fiber, so the claim made at the fine key says nothing about the
        // bags the coarse key folds.  Lineage dropped as before.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> assume { complete } \
                 |> demote ts",
            )
            .expect("ok"),
        );
        assert!(!t.content.key.iter().any(|c| c.name == "ts"));
        assert!(t.content.columns.iter().any(|c| c.name == "ts"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
        assert_eq!(t.qualifiers.completeness, Completeness::Incomplete);
        assert_eq!(t.qualifiers.lineage, Lineage::root());
    }

    // --- demote along an exhaustive axis (ADR 0035, adopted) -------------

    /// A wide source whose folded columns are both total, so `unpivot`
    /// establishes `exhaustive`.  `optional` makes one column `?`, which
    /// defeats it (a dropped cell leaves the variant absent).
    fn paired_source(optional: bool) -> Sources {
        Sources::new().with(
            "paired",
            TableType::from_store(&Schema {
                store: "paired".to_string(),
                kind: StoreKind::Registry,
                unit: "Slot".to_string(),
                columns: vec![
                    scol("slot", ColumnType::String, ColumnRole::Key, false),
                    scol("internal", ColumnType::Real, ColumnRole::Attr, false),
                    scol("external", ColumnType::Real, ColumnRole::Attr, optional),
                ],
                cardinality: Cardinality::Singletons,
                foreign_keys: Vec::new(),
                lateness: Vec::new(),
                span: Span::new(0, 0),
            }),
        )
    }

    #[test]
    fn demote_along_an_exhaustive_axis_keeps_completeness() {
        // The composition ADR 0035 records: `exhaustive(sensor)` rules out
        // exactly the absences the clearing rule guards against, so the
        // coarse bag is the whole variant set and the fold is faithful.
        let s = paired_source(false);
        let t =
            table_of(pipe_ty(&s, "paired |> unpivot sensor reading |> demote sensor").expect("ok"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
        assert_eq!(t.qualifiers.completeness, Completeness::Complete);
    }

    #[test]
    fn a_reducer_over_an_exhaustive_demote_needs_no_assume() {
        let s = paired_source(false);
        pipe_ty(
            &s,
            "paired |> unpivot sensor reading |> demote sensor \
             |> map_bags |k, b| (.n = #b)",
        )
        .expect("the rectangle discharges the reducer");
    }

    #[test]
    fn demote_without_the_exhaustive_fact_still_clears() {
        // One folded column optional: `unpivot` establishes nothing, so the
        // coarsening is a genuine one and ADR 0035's rule applies.
        let s = paired_source(true);
        let t =
            table_of(pipe_ty(&s, "paired |> unpivot sensor reading |> demote sensor").expect("ok"));
        assert_eq!(t.qualifiers.completeness, Completeness::Incomplete);
    }

    #[test]
    fn demoting_a_non_exhaustive_axis_alongside_clears() {
        // `sensor` is exhaustive; `taken_at` is an ordinary key column and
        // is not.  The rule needs *every* demoted column to be rectangular,
        // so naming both clears the fact.
        let s = Sources::new().with(
            "paired",
            TableType::from_store(&Schema {
                store: "paired".to_string(),
                kind: StoreKind::Registry,
                unit: "Slot".to_string(),
                columns: vec![
                    scol("slot", ColumnType::String, ColumnRole::Key, false),
                    scol("taken_at", ColumnType::Date, ColumnRole::Key, false),
                    scol("internal", ColumnType::Real, ColumnRole::Attr, false),
                    scol("external", ColumnType::Real, ColumnRole::Attr, false),
                ],
                cardinality: Cardinality::Singletons,
                foreign_keys: Vec::new(),
                lateness: Vec::new(),
                span: Span::new(0, 0),
            }),
        );
        let t = table_of(
            pipe_ty(
                &s,
                "paired |> unpivot sensor reading |> demote sensor taken_at",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.completeness, Completeness::Incomplete);
    }

    #[test]
    fn a_filter_defeats_the_exhaustive_demote() {
        // `flat_map` can drop rows, so it forfeits `exhaustive`; the
        // coarsening is then genuine again.
        let s = paired_source(false);
        let t = table_of(
            pipe_ty(
                &s,
                "paired |> unpivot sensor reading \
                 |> flat_map |k, r| if k.sensor == \"internal\" then r else () \
                 |> demote sensor",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.completeness, Completeness::Incomplete);
    }

    #[test]
    fn demote_alone_needs_no_completeness() {
        let s = sample_sources();
        // ADR 0023: a rekey with no downstream reducer is admitted on its
        // own; a possibly partial bag is an honest representation of the rows
        // present, and the obligation belongs to the reducer.  Shrinking a
        // column other than the promoted one keeps this a genuine rekey
        // rather than an ADR 0024 round trip.
        let t = table_of(pipe_ty(&s, "readings |> promote machine |> demote ts").expect("ok"));
        assert!(t.content.key.iter().any(|c| c.name == "machine"));
        assert!(t.content.columns.iter().any(|c| c.name == "ts"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
        assert_eq!(t.qualifiers.completeness, Completeness::Incomplete);
        assert_eq!(t.qualifiers.lineage, Lineage::root());
    }

    #[test]
    fn reducing_map_bags_over_a_bag_demands_completeness() {
        let s = sample_sources();
        // The fold lands where the unsoundness is (ADR 0023): a reducing
        // `map_bags` over a possibly partial bag is rejected without an
        // establish step.  The rekey must not be an exact ADR 0024 round
        // trip, or the singletons input would discharge trivially.
        let errs = pipe_ty(
            &s,
            "readings |> promote machine |> demote ts \
             |> map_bags |k, b| (.n = #b)",
        )
        .expect_err("incomplete bag");
        assert!(errs[0].message.contains("reducing `map_bags`"), "{errs:?}");
    }

    fn registry_readings(cardinality: Cardinality) -> TableType {
        let (machine_role, ts) = match cardinality {
            // A bag registry is keyed by the entity; time is an observation.
            Cardinality::Bag => (ColumnRole::Key, ColumnRole::Attr),
            // A singletons registry keys the reading itself.
            Cardinality::Singletons => (ColumnRole::Attr, ColumnRole::Key),
        };
        TableType::from_store(&Schema {
            store: "readings".to_string(),
            kind: StoreKind::Registry,
            unit: "Reading".to_string(),
            columns: vec![
                scol("ts", ColumnType::Int, ts, false),
                scol("machine", ColumnType::String, machine_role, false),
                scol("temperature", ColumnType::Real, ColumnRole::Attr, false),
            ],
            cardinality,
            foreign_keys: Vec::new(),
            lateness: Vec::new(),
            span: Span::new(0, 0),
        })
    }

    #[test]
    fn a_bag_registry_reduces_at_its_own_key_with_no_establish_step() {
        // The surviving contentful case (ADR 0033 as amended by ADR 0035):
        // an `attr*` registry pins the reference population per entity, so a
        // reducer at the registry's own key needs no ceremony.  The same
        // pipeline over a bag *store* is rejected
        // (`reducing_map_bags_over_a_bag_demands_completeness` shows the
        // shape).
        let s = sample_sources().with("registry_readings", registry_readings(Cardinality::Bag));
        let t = table_of(
            pipe_ty(&s, "registry_readings |> map_bags |k, b| (.n = #b)")
                .expect("a bag registry discharges the reducer at its own key"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn a_demoted_registry_no_longer_discharges_the_reducer() {
        // ADR 0035: the by-mechanism fact holds at the registry's own key
        // and does not survive the coarsening; recording every reading
        // received is not receiving every reading that happened.  The
        // reducer over the demoted bag demands its own establishment step,
        // placed after the `demote`.
        let s = sample_sources().with(
            "registry_readings",
            registry_readings(Cardinality::Singletons),
        );
        let errs = pipe_ty(
            &s,
            "registry_readings |> promote machine |> demote ts \
             |> map_bags |k, b| (.n = #b)",
        )
        .expect_err("the fact was forfeited at the coarsening");
        assert!(errs[0].message.contains("reducing `map_bags`"), "{errs:?}");
        pipe_ty(
            &s,
            "registry_readings |> promote machine |> demote ts \
             |> assume { complete } |> map_bags |k, b| (.n = #b)",
        )
        .expect("establishing after the demote discharges the reducer");
    }

    /// Equality up to attribute order (ADR 0024): a round trip restores the
    /// key (order included), the attribute *set*, and every qualifier;
    /// demoted columns re-enter at the end of the attribute list, so the
    /// attribute order itself is not part of the restoration.
    fn assert_restores(t: &TableType, base: &TableType) {
        assert_eq!(t.content.key, base.content.key);
        let names = |cols: &[Column]| -> BTreeMap<String, ColumnType> {
            cols.iter()
                .map(|c| (c.name.clone(), c.domain.clone()))
                .collect()
        };
        assert_eq!(names(&t.content.columns), names(&base.content.columns));
        assert_eq!(t.qualifiers, base.qualifiers);
    }

    #[test]
    fn round_trip_restores_the_source_type() {
        let s = sample_sources();
        // ADR 0024: the promote/demote round trip re-derives the source's
        // type from the surviving grading (`demote_promote` at the type
        // level): `singletons` again, every qualifier restored.
        let base = table_of(pipe_ty(&s, "readings").expect("ok"));
        let t = table_of(pipe_ty(&s, "readings |> promote machine |> demote machine").expect("ok"));
        assert_restores(&t, &base);
    }

    #[test]
    fn round_trip_restores_in_the_demote_first_order() {
        // The opposite composition (`promote_demote`, ADR 0024) restores
        // unconditionally: the demoted column is total by construction, and
        // the source grading fits the re-grown key.
        let events = from_cols(
            "events",
            "Event",
            vec![
                scol("ts", ColumnType::Int, ColumnRole::Key, false),
                scol("machine", ColumnType::String, ColumnRole::Key, false),
                scol("temperature", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        let s = Sources::new()
            .with("events", events)
            .with_ambient(ambient_with_bag());
        let base = table_of(pipe_ty(&s, "events").expect("ok"));
        let t = table_of(pipe_ty(&s, "events |> demote machine |> promote machine").expect("ok"));
        assert_restores(&t, &base);
    }

    #[test]
    fn chained_moves_round_trip_through_one_grading() {
        let s = sample_sources();
        // Chained promotions need no stack (ADR 0024): the single source
        // grading survives every move untouched, and each demotion re-runs
        // the subset check against the shrunken key.
        let base = table_of(pipe_ty(&s, "readings").expect("ok"));
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> promote flag \
                 |> demote flag |> demote machine",
            )
            .expect("ok"),
        );
        assert_restores(&t, &base);
    }

    #[test]
    fn round_trip_survives_a_content_identity_stage() {
        let s = sample_sources();
        // What a snapshot mechanism could not do (ADR 0024): the gradings
        // ride through `assume`/`completeness_check`, so the round trip
        // still restores `singletons` with an establish step between the
        // moves, and with it `Complete`: the exact round trip is graded
        // `singletons`, so the key move re-derives the fact rather than
        // clearing it (ADR 0035), keeping the pair a true inverse on the
        // whole qualifier vector.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> assume { complete } \
                 |> demote machine",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
        assert_eq!(t.qualifiers.completeness, Completeness::Complete);
    }

    #[test]
    fn a_promote_that_rederives_singletons_rederives_completeness() {
        let s = sample_sources();
        // The demote-first order (ADR 0024's `promote_demote`) restores the
        // fact too (ADR 0035): the coarsening clears it with the grading
        // surviving, and promoting the column back re-derives `singletons`
        // and with it the trivial fiber fact
        // (`fiberCompleteWrt_of_functional`).  The re-derivation fires on
        // the graded cardinality, not only on exact round trips.
        let bag = table_of(pipe_ty(&s, "readings |> promote machine |> demote ts").expect("ok"));
        assert_eq!(bag.qualifiers.completeness, Completeness::Incomplete);
        let t = table_of(
            pipe_ty(&s, "readings |> promote machine |> demote ts |> promote ts").expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
        assert_eq!(t.qualifiers.completeness, Completeness::Complete);
    }

    #[test]
    fn promotion_consumes_a_grading_from_a_bag() {
        let s = sample_sources();
        // The cross-view shape in one pipeline (ADR 0024): the bag over
        // `machine` still carries the `{ts}` grading, so promoting `ts`
        // back is `singletons` again; consumption is definitional (the
        // grading *is* `Functional (promote T)`).
        let bag = table_of(pipe_ty(&s, "readings |> promote machine |> demote ts").expect("ok"));
        assert_eq!(bag.qualifiers.cardinality, Cardinality::Bag);
        let t = table_of(
            pipe_ty(&s, "readings |> promote machine |> demote ts |> promote ts").expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn an_intervening_map_resets_the_gradings() {
        let s = sample_sources();
        // The conservative rule (ADR 0024): `flat_map` has no transport witness,
        // so it resets the gradings to its own output cardinality and the
        // later demotion is a genuine coarsening, not a round trip.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine \
                 |> flat_map |k, r| (.temperature = r.temperature) \
                 |> demote machine",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
    }

    #[test]
    fn reducing_map_bags_after_an_exact_round_trip_is_admitted() {
        let s = sample_sources();
        // ADR 0024 composed with ADR 0023: the round trip restores the
        // `singletons` cardinality, so the reducer's obligation discharges
        // trivially (`fiberCompleteWrt_of_functional`) with no establish step.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> demote machine \
                 |> map_bags |k, b| (.n = #b)",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn the_establish_step_sits_after_the_demote() {
        let s = sample_sources();
        // ADR 0035: the fact is about the current key, so the discharge for
        // a reducer over a coarsened bag is placed after the `demote`.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> demote ts |> assume { complete } \
                 |> map_bags |k, b| (.n = #b)",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn an_establish_step_before_the_demote_is_forfeited() {
        let s = sample_sources();
        // The same pipeline with the claim made at the fine key: the
        // coarsening forfeits it (ADR 0035), so the reducer still rejects.
        let errs = pipe_ty(
            &s,
            "readings |> promote machine |> assume { complete } |> demote ts \
             |> map_bags |k, b| (.n = #b)",
        )
        .expect_err("the fine-key claim does not survive the coarsening");
        assert!(errs[0].message.contains("reducing `map_bags`"), "{errs:?}");
    }

    #[test]
    fn window_map_bags_over_a_bag_needs_no_completeness() {
        let s = sample_sources();
        // Only the reducing shape consumes the fact; a window body (a bag
        // return) is one output row per input row, faithful on a partial bag.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> demote machine \
                 |> map_bags |k, b| (.temps = b.temperature)",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
    }

    /// **The completeness demand is per combiner, not per output shape**
    /// (ADR 0037 decision 5, settling ADR 0029's flag; this test's ancestor
    /// was named for the shape rule the decision retired).  A fold-admitting
    /// scan contains its reduction (`Mensura.scanl_getLast_eq_foldBag`), so
    /// over a genuinely coarsened bag it is rejected exactly as the reducing
    /// shape is, and `assume { complete }` is the visible discharge; the
    /// output is still the window shape (a bag) once the fact holds.
    #[test]
    fn a_fold_admitting_scan_demands_completeness_like_a_reducer() {
        let s = sample_sources();
        let errs = pipe_ty(
            &s,
            "readings |> promote machine |> demote ts \
             |> map_bags |k, b| (.run = series.running_max (|r| r.temperature) (|r| r.ts) b)",
        )
        .expect_err("running_max contains bag.max");
        assert!(
            errs[0].message.contains("contains its reduction"),
            "unexpected: {}",
            errs[0].message
        );
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> demote ts |> assume { complete } \
                 |> map_bags |k, b| (.run = series.running_max (|r| r.temperature) (|r| r.ts) b)",
            )
            .expect("discharged"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
    }

    /// The keep combiners stay ceremony-free at the very same fiber: their
    /// outputs are claims about adjacency among *present* rows, which a
    /// partial bag represents honestly (ADR 0037 decision 5).
    #[test]
    fn a_keep_combiner_scan_demands_no_completeness() {
        let s = sample_sources();
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> demote ts \
                 |> map_bags |k, b| (.prev = series.lag (|r| r.temperature) (|r| r.ts) b)",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
        assert!(t.qualifiers.totality.is_optional("prev"));
    }

    /// **`series.lag` yields an optional column**, with no pipe-layer rule to
    /// make it so: `lag` is a `prescan` at keep-right, keep-right has no
    /// identity, and an exclusive scan's first position folds the empty prefix.
    /// The optionality is decided in `type_scan` and flows through the record's
    /// existing `mark_optional` path, which is the evidence that the primitive
    /// decomposition carries its own consequences.
    #[test]
    fn lag_yields_an_optional_column() {
        let s = sample_sources();
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> demote machine \
                 |> map_bags |k, b| (.prev = series.lag (|r| r.temperature) (|r| r.taken_at) b)",
            )
            .expect("ok"),
        );
        assert!(
            t.qualifiers.totality.is_optional("prev"),
            "the earliest row in a group has no predecessor, so `lag` is optional"
        );
        // Its inclusive sibling has no such hole: every prefix `1..i` is
        // non-empty, so `running_max` stays total at the same combiner class.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> demote machine \
                 |> map_bags |k, b| (.run = series.running_max (|r| r.temperature) (|r| r.taken_at) b)",
            )
            .expect("ok"),
        );
        assert!(!t.qualifiers.totality.is_optional("run"));
    }

    /// A descending marker orders a key and is not a value, so it cannot be a
    /// column.  `column_of` returning `None` for it is what makes that hold by
    /// construction (ADR 0031, Decision 7).
    #[test]
    fn a_descending_marker_cannot_be_a_column() {
        let s = sample_sources();
        let errs =
            pipe_ty(&s, "readings |> map_bags |k, b| (.d = desc 1)").expect_err("not storable");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("desc") || e.message.contains("descending")),
            "unexpected: {:?}",
            errs.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    #[test]
    fn reducing_map_bags_over_singletons_discharges_trivially() {
        let s = sample_sources();
        // At `card <= 1` a present key's single row is its whole fiber
        // (`fiberCompleteWrt_of_functional`), so the ordinary aggregation over
        // a plain store is ceremony-free (ADR 0023).
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> map_bags |k, b| (.m = bag.max b.temperature)",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn demote_cannot_empty_the_index() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> demote ts").expect_err("empty key");
        assert!(errs[0].message.contains("at least one key"));
    }

    #[test]
    fn demote_unknown_column_errors() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> demote bogus").expect_err("unknown");
        assert!(errs[0].message.contains("not an key column `bogus`"));
    }

    #[test]
    fn assume_establishes_completeness() {
        let s = sample_sources();
        let t = table_of(pipe_ty(&s, "readings |> assume { complete }").expect("ok"));
        assert_eq!(t.qualifiers.completeness, Completeness::Complete);
    }

    #[test]
    fn assume_rejects_unknown_claim() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> assume { whatever }").expect_err("unknown claim");
        assert!(errs[0].message.contains("assume"));
    }

    #[test]
    fn completeness_check_establishes_completeness() {
        let s = sample_sources();
        let t = table_of(
            pipe_ty(&s, "readings |> completeness_check { assert k.ts > 0 }").expect("ok"),
        );
        assert_eq!(t.qualifiers.completeness, Completeness::Complete);
    }

    #[test]
    fn completeness_check_needs_a_boolean_assert() {
        let s = sample_sources();
        let errs =
            pipe_ty(&s, "readings |> completeness_check { assert k.ts }").expect_err("non-bool");
        assert!(errs[0].message.contains("boolean"));
    }

    #[test]
    fn completeness_check_needs_at_least_one_assert() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> completeness_check { }").expect_err("empty");
        assert!(errs[0].message.contains("at least one"));
    }

    #[test]
    fn unpivot_rejects_duplicate_output_column() {
        let s = wide_source(false);
        // The new name column collides with the `ts` key column.
        let errs = pipe_ty(&s, "wide |> unpivot ts reading").expect_err("duplicate");
        assert!(errs[0].message.contains("would duplicate column `ts`"));
    }

    #[test]
    fn unpivot_rejects_name_equal_value() {
        let s = wide_source(false);
        let errs = pipe_ty(&s, "wide |> unpivot x x").expect_err("name == value");
        assert!(errs[0].message.contains("must differ"));
    }

    #[test]
    fn pivot_rejects_name_equal_value() {
        let s = enum_source();
        let errs = pipe_ty(&s, "obs |> pivot metric metric").expect_err("name == value");
        assert!(errs[0].message.contains("must differ"));
    }

    #[test]
    fn pivot_rejects_variant_colliding_with_a_column() {
        // A retained key column `lo` collides with the spread variant `lo`.
        let long = from_cols(
            "long",
            "Slot",
            vec![
                scol("ts", ColumnType::Int, ColumnRole::Key, false),
                scol("lo", ColumnType::Int, ColumnRole::Key, false),
                scol(
                    "metric",
                    ColumnType::Enum {
                        name: "Metric".to_string(),
                        variants: vec!["lo".to_string(), "hi".to_string()],
                        ordered: false,
                    },
                    ColumnRole::Key,
                    false,
                ),
                scol("reading", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        let s = Sources::new()
            .with("long", long)
            .with_ambient(ambient_with_bag());
        let errs = pipe_ty(&s, "long |> pivot metric reading").expect_err("collision");
        assert!(errs[0].message.contains("would duplicate column `lo`"));
    }

    // Propagation of the rectangle fact (ADR 0020 section 2): each rule below
    // is backed by a theorem in `formal/Mensura/` (section 11 of the typing
    // reference); the key-changing carries stay conservative until their
    // formal work item lands.

    #[test]
    fn exhaustive_survives_a_non_dropping_map() {
        let s = wide_source(false);
        // The body has no `( )` branch: `map_exhaustive`.
        let t = table_of(
            pipe_ty(
                &s,
                "wide |> unpivot metric reading |> flat_map |_, r| (.r2 = r.reading)",
            )
            .expect("ok"),
        );
        assert!(t.qualifiers.exhaustive.contains("metric"));
    }

    #[test]
    fn a_dropping_map_forfeits_exhaustive() {
        let s = wide_source(false);
        // A filter can empty one variant of a fiber (`map_exhaustive`'s
        // non-dropping hypothesis is necessary).
        let t = table_of(
            pipe_ty(
                &s,
                "wide |> unpivot metric reading \
                 |> flat_map |_, r| if r.reading > 0.0 then r else ()",
            )
            .expect("ok"),
        );
        assert!(t.qualifiers.exhaustive.is_empty());
    }

    #[test]
    fn exhaustive_survives_map_bags_and_bind_of_carriers() {
        let s = wide_source(false);
        // `fiberMap_exhaustive` (both `map_bags` shapes) and
        // `bind_exhaustive` (a union of full fibers is full).
        let t = table_of(
            pipe_ty(
                &s,
                "wide |> unpivot metric reading \
                 |> map_bags |_, b| (.reading = bag.max b.reading)",
            )
            .expect("ok"),
        );
        assert!(t.qualifiers.exhaustive.contains("metric"));
        let bound = table_of(
            pipe_ty(
                &s,
                "(wide |> unpivot metric reading, wide |> unpivot metric reading) |> union",
            )
            .expect("ok"),
        );
        assert!(bound.qualifiers.exhaustive.contains("metric"));
    }

    #[test]
    fn split_forfeits_exhaustive() {
        let s = wide_source(false);
        // A key predicate can cut a fiber across sides
        // (`split_not_exhaustive`), so both branches lose the fact and the
        // rebound table carries none.
        let t = table_of(
            pipe_ty(
                &s,
                "wide |> unpivot metric reading |> split |k| k.ts > 100 |> union",
            )
            .expect("ok"),
        );
        assert!(t.qualifiers.exhaustive.is_empty());
    }

    #[test]
    fn promote_forfeits_exhaustive() {
        // The promoted column refines the residual key, which can cut a
        // fiber: the ADR 0020 section 2 sketch does not hold for this row,
        // so the checker forfeits the fact (see `op_promote`).
        let wide = from_cols(
            "wide",
            "Slot",
            vec![
                scol("ts", ColumnType::Int, ColumnRole::Key, false),
                scol("lo", ColumnType::String, ColumnRole::Attr, false),
                scol("hi", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        let s = Sources::new()
            .with("wide", wide)
            .with_ambient(ambient_with_bag());
        let t =
            table_of(pipe_ty(&s, "wide |> unpivot metric reading |> promote reading").expect("ok"));
        assert!(t.qualifiers.exhaustive.is_empty());
    }

    #[test]
    fn lookup_total_forfeits_exhaustive() {
        let wide = from_cols(
            "wide",
            "Slot",
            vec![
                scol("ts", ColumnType::Int, ColumnRole::Key, false),
                scol("lo", ColumnType::String, ColumnRole::Attr, false),
                scol("hi", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        let machines = from_cols(
            "machines",
            "Machine",
            vec![
                scol("machine", ColumnType::String, ColumnRole::Key, false),
                scol("vendor", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        let s = Sources::new()
            .with("wide", wide)
            .with("machines", machines)
            .with_ambient(ambient_with_bag());
        // An unmatched row drops out of its fiber; `lookup` keeps it
        // (`lookup_exhaustive`), `lookup_total` does not.
        let kept = table_of(
            pipe_ty(
                &s,
                "wide |> unpivot metric reading |> lookup machines |_, r| (.machine = r.reading)",
            )
            .expect("ok"),
        );
        assert!(kept.qualifiers.exhaustive.contains("metric"));
        let dropped = table_of(
            pipe_ty(
                &s,
                "wide |> unpivot metric reading |> lookup_total machines |_, r| (.machine = r.reading)",
            )
            .expect("ok"),
        );
        assert!(dropped.qualifiers.exhaustive.is_empty());
    }

    #[test]
    fn demote_rejects_repeated_column() {
        let s = sample_sources();
        let errs = pipe_ty(&s, "readings |> promote machine |> demote machine machine")
            .expect_err("repeated");
        assert!(errs[0].message.contains("more than once"));
    }

    // The two worked examples from docs/language/10-views.md, end to end.

    #[test]
    fn worked_example_machine_temperature() {
        let s = sample_sources();
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine \
                 |> map_bags |k, b| (.temp_mean = bag.sum b.temperature / cast[real] #b, .temp_max = bag.max b.temperature)",
            )
            .expect("machine_temperature types"),
        );
        assert!(t.content.key.iter().any(|c| c.name == "ts"));
        assert!(t.content.key.iter().any(|c| c.name == "machine"));
        assert_eq!(t.content.columns.len(), 2);
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn worked_example_full_dataset_reconstructs() {
        let s = sample_sources();
        let whole = table_of(pipe_ty(&s, "readings").expect("source"));
        let rebound = table_of(
            pipe_ty(&s, "readings |> split |k| k.ts > 100 |> union").expect("full_dataset"),
        );
        // Binding the disjoint split halves reconstructs the schema and keeps
        // `singletons` (union_split, 09 §11).
        assert_eq!(rebound.content, whole.content);
        assert_eq!(rebound.qualifiers.cardinality, Cardinality::Singletons);
    }

    fn view_body(src: &str) -> Block {
        let toks = mensura_syntax::tokenize(src).expect("lex");
        let program = mensura_syntax::parse(&toks).expect("parse");
        match program.items.into_iter().next().expect("an item") {
            mensura_syntax::Item::View(v) => v.body,
            _ => panic!("expected a view"),
        }
    }

    #[test]
    fn view_body_typechecks_machine_temperature() {
        let s = sample_sources();
        let body = view_body(
            "view machine_temperature { readings |> promote machine \
             |> map_bags |k, b| (.temp_max = bag.max b.temperature) }",
        );
        let t = type_view(&s, &body).expect("ok");
        assert!(t.content.key.iter().any(|c| c.name == "machine"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn view_body_accepts_bare_application() {
        // The exact path the `bare_application` corpus case takes (resolve ->
        // type_view -> type_pipeline): a view body written `op args data`, equal
        // to its `data |> op args` pipe mirror (ADR 0018).
        let s = sample_sources();
        let bare = view_body("view v { promote machine readings }");
        let piped = view_body("view v { readings |> promote machine }");
        assert_eq!(type_view(&s, &bare), type_view(&s, &piped));
    }

    #[test]
    fn view_body_threads_let_bindings() {
        let s = sample_sources();
        let body = view_body(
            "view full_dataset { let parts = readings |> split |k| k.ts > 100; parts |> union }",
        );
        let t = type_view(&s, &body).expect("ok");
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn view_must_materialize_a_single_table() {
        let s = sample_sources();
        let body = view_body("view bad { readings |> split |k| k.ts > 100 }");
        let errs = type_view(&s, &body).expect_err("pair");
        assert!(errs[0].message.contains("single table"));
    }

    #[test]
    fn let_pair_binds_the_sides_of_a_split() {
        // ADR 0047: each name is a side, with its sibling lineage tag.
        let s = sample_sources();
        let side = |pick: &str| {
            let body = view_body(&format!(
                "view v {{ let (lo, hi) = readings |> split |k| k.ts > 100; {pick} }}"
            ));
            type_view(&s, &body).expect("ok")
        };
        let (lo, hi) = (side("lo"), side("hi"));
        assert!(lo.qualifiers.lineage.disjoint(&hi.qualifiers.lineage));
        assert_eq!(lo.content, hi.content);
        // The sides recombine like the undestructured pair.
        let rebound = side("(lo, hi) |> union");
        assert_eq!(rebound.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn let_pair_underscore_discards_a_side() {
        let s = sample_sources();
        let body = view_body("view v { let (_, hi) = readings |> split |k| k.ts > 100; hi }");
        assert!(type_view(&s, &body).is_ok());
        let body = view_body("view v { let (_, hi) = readings |> split |k| k.ts > 100; _ }");
        let errs = type_view(&s, &body).expect_err("`_` binds nothing");
        assert!(errs[0].message.contains("unknown source `_`"));
    }

    #[test]
    fn let_pair_rejects_a_single_table() {
        let s = sample_sources();
        let body = view_body("view v { let (a, b) = readings; a }");
        let errs = type_view(&s, &body).expect_err("not a pair");
        assert!(errs[0].message.contains("destructures a pair"));
    }

    #[test]
    fn let_pair_rejects_one_name_for_both_sides() {
        let s = sample_sources();
        let body = view_body("view v { let (a, a) = readings |> split |k| k.ts > 100; a }");
        let errs = type_view(&s, &body).expect_err("duplicate");
        assert!(errs[0].message.contains("names both sides"));
    }

    #[test]
    fn let_pair_names_are_local_not_references() {
        let body = view_body("view v { let (a, b) = readings |> split |k| k.ts > 100; a }");
        let refs: Vec<String> = table_references(&body)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(refs, vec!["readings".to_string()]);
    }

    #[test]
    fn view_assert_is_deferred() {
        let s = sample_sources();
        let body = view_body("view bad { assert true; readings }");
        let errs = type_view(&s, &body).expect_err("assert");
        assert!(errs[0].message.contains("assert"));
    }

    // ADR 0018: `data |> op args` and `op args data` are one application, checked
    // identically. The result type carries no source spans, so the two spellings
    // produce an equal `PipeTy` (`docs/toolkit/01-application-checking.md`).

    #[test]
    fn application_equals_pipe_for_promote() {
        let s = sample_sources();
        assert_eq!(
            pipe_ty(&s, "promote machine readings"),
            pipe_ty(&s, "readings |> promote machine"),
        );
    }

    #[test]
    fn application_equals_pipe_for_map() {
        let s = sample_sources();
        // The lambda is parenthesized in the bare form so the trailing `readings`
        // is the operation's input, not part of the lambda body.
        assert_eq!(
            pipe_ty(&s, "flat_map (|k, r| r) readings"),
            pipe_ty(&s, "readings |> flat_map |k, r| r"),
        );
    }

    #[test]
    fn application_equals_pipe_for_join() {
        let s = sample_sources();
        assert_eq!(
            // Not the last argument, so the lambda keeps its parentheses.
            pipe_ty(
                &s,
                "lookup machines (|_, r| (.machine = r.machine)) readings"
            ),
            pipe_ty(
                &s,
                "readings |> lookup machines |_, r| (.machine = r.machine)"
            ),
        );
    }

    #[test]
    fn application_equals_pipe_for_bind() {
        let s = sample_sources();
        // The pair is the input in both spellings (a tuple is one argument).
        assert_eq!(
            pipe_ty(&s, "union (readings, readings)"),
            pipe_ty(&s, "(readings, readings) |> union"),
        );
    }

    #[test]
    fn application_and_pipe_share_the_unknown_op_diagnostic() {
        let s = sample_sources();
        let bare = pipe_ty(&s, "nope readings").expect_err("unknown op");
        let piped = pipe_ty(&s, "readings |> nope").expect_err("unknown op");
        // The span differs (the op sits at a different offset in each spelling),
        // but the resolution and message are identical.
        assert_eq!(bare[0].message, piped[0].message);
        assert!(bare[0].message.contains("unsupported operation `nope`"));
    }

    #[test]
    fn application_and_pipe_share_the_arity_diagnostic() {
        let s = sample_sources();
        let bare = pipe_ty(&s, "flat_map readings").expect_err("missing lambda");
        let piped = pipe_ty(&s, "readings |> flat_map").expect_err("missing lambda");
        assert_eq!(bare[0].message, piped[0].message);
        assert!(bare[0].message.contains("lambda"));
    }

    #[test]
    fn bare_partial_application_is_not_supported() {
        let s = sample_sources();
        // There is no partial application (ADR 0018 open question 2): the trailing
        // argument is always the input, so `promote machine` reads `machine` as
        // the input table (an unknown source) rather than a partially applied
        // stage. It is rejected, not invented.
        let errs = pipe_ty(&s, "promote machine").expect_err("no input");
        assert!(errs[0].message.contains("unknown source `machine`"));
    }

    /// `window w p size stride` adds `w` to the key with `p`'s domain and
    /// leaves `p` where it was (ADR 0037 decisions 1 and 2).
    #[test]
    fn window_extends_the_key_with_the_point_domain() {
        let s = windowed_sources(true);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (5.0 * si.minute)",
            )
            .expect("ok"),
        );
        assert_eq!(
            t.content
                .key
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["machine_id", "taken_at", "w"]
        );
        assert_eq!(t.content.key[2].domain, ColumnType::Instant);
        // The replication is injective on (input identity, `w`), so a
        // `singletons` source stays `singletons` at the extended key.
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    /// **The reason the fact is tracked** (ADR 0037 decision 2): each
    /// grading `G` becomes `G + {w}`, so after the window the times are
    /// still unique inside one `(machine, window)` bag and a scan's
    /// tie-freedom discharges with no ceremony, exactly as it does without
    /// the window.
    #[test]
    fn window_extends_the_gradings_so_a_scan_stays_ceremony_free() {
        let s = windowed_sources(true);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute)",
            )
            .expect("ok"),
        );
        let extended: std::collections::BTreeSet<String> = ["machine_id", "taken_at", "w"]
            .iter()
            .map(|s| s.to_string())
            .collect();
        assert!(
            t.qualifiers.functional.contains(&extended),
            "expected the grading to extend with `w`, found {:?}",
            t.qualifiers.functional
        );
        // The payoff, end to end: demote the point and scan inside the
        // window fiber with no `assume { arranged }`.  The scan at `>>` also
        // demands completeness (ADR 0037 decision 5), which `assume` states
        // here because `closed` has not shipped yet.
        assert!(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at \
                 |> assume { complete } \
                 |> map_bags |k, b| (.run = series.running_max (|r| r.temperature) (|r| r.taken_at) b)",
            )
            .is_ok(),
            "the extended grading should discharge the scan's order key"
        );
    }

    /// A window over an `int` point needs no unit machinery: `diff(int)` is
    /// `int` (ADR 0036 decision 4), which is what count-based windows ride
    /// on (ADR 0037 decision 3).
    #[test]
    fn window_accepts_an_int_point_with_int_extents() {
        let s = windowed_sources(true);
        let t = table_of(pipe_ty(&s, "readings |> window w seq 100 10").expect("ok"));
        assert_eq!(t.content.key[2].domain, ColumnType::Int);
    }

    /// The canonical M5 program (ADR 0037's worked example) carries **no
    /// `assume` at all**: every fact is established by a mechanism and
    /// consumed by a demand, which is the language's whole pitch.
    #[test]
    fn closed_establishes_completeness_for_the_reducer() {
        let s = windowed_sources(true);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at \
                 |> closed \
                 |> map_bags |k, b| (.peak = bag.max b.temperature)",
            )
            .expect("no assume anywhere"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
        assert_eq!(
            t.content
                .key
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["machine_id", "w"]
        );
        // Without `closed` the same pipeline is the ADR 0023 rejection: the
        // coarsening cleared the registry's fine-key fact.
        let errs = pipe_ty(
            &s,
            "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
             |> demote taken_at \
             |> map_bags |k, b| (.peak = bag.max b.temperature)",
        )
        .expect_err("no establishment");
        assert!(errs[0].message.contains("needs completeness"));
    }

    /// `last p` reduces each fiber to its maximal-point row, demanding
    /// tie-freedom and completeness exactly as the other ordered
    /// reductions do (ADR 0037 decision 7).
    #[test]
    fn last_reduces_to_the_maximal_point_row() {
        let s = windowed_sources(true);
        // The explicit spelling: coarsen, claim what the fold rests on,
        // then reduce.  Tie-freedom comes from the surviving grading, so
        // there is no `assume { arranged }`.
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> demote taken_at |> assume { complete } |> last taken_at",
            )
            .expect("ok"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
        assert_eq!(
            t.content
                .key
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["machine_id"]
        );
        // `p` survives as an ordinary total attribute.
        assert!(t.content.columns.iter().any(|c| c.name == "taken_at"));
        assert!(t.qualifiers.totality.is_total("taken_at"));
        // After `closed` both demands discharge by mechanism, with no
        // claim anywhere in the pipeline.
        assert!(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at |> closed |> last taken_at",
            )
            .is_ok()
        );
    }

    /// `last (desc p)` is the same operation at the dual order, so it
    /// produces the same type and demands the same facts (ADR 0037
    /// decision 7, direction settled).
    #[test]
    fn last_takes_the_descending_marker() {
        let s = windowed_sources(true);
        let ascending = table_of(
            pipe_ty(
                &s,
                "readings |> demote taken_at |> assume { complete } |> last taken_at",
            )
            .expect("ok"),
        );
        let descending = table_of(
            pipe_ty(
                &s,
                "readings |> demote taken_at |> assume { complete } \
                 |> last (desc taken_at)",
            )
            .expect("the dual is reachable"),
        );
        assert_eq!(ascending.content, descending.content);
        assert_eq!(ascending.qualifiers, descending.qualifiers);
        // The marker is transparent to both obligations, so the tie-freedom
        // and completeness rejections read the same under it: the dual of a
        // total order is total, the dual of an injective key injective.
        for (src, needle) in [
            (
                "readings |> demote taken_at |> last (desc taken_at)",
                "needs completeness",
            ),
            (
                "readings |> demote taken_at |> assume { complete } \
                 |> last (desc temperature)",
                "may have ties",
            ),
        ] {
            let errs = pipe_ty(&s, src).expect_err(src);
            assert!(errs.iter().any(|e| e.message.contains(needle)), "{src}");
        }
    }

    #[test]
    fn last_rejections_name_their_rule() {
        let s = windowed_sources(true);
        for (src, needle) in [
            // The fused key-column form is not shipped: its completeness
            // demand would have nowhere to stand (ADR 0037 decision 7).
            ("readings |> last taken_at", "not in the key"),
            // The reducer's two facts, each demanded on its own terms.
            (
                "readings |> demote taken_at |> last taken_at",
                "needs completeness",
            ),
            (
                "readings |> demote taken_at |> assume { complete } |> last temperature",
                "may have ties",
            ),
            // A point needs an order, and it needs to be there at all.
            (
                "readings |> demote taken_at |> assume { complete } |> last note",
                "orderable domain",
            ),
            (
                "readings |> demote taken_at |> assume { complete } |> last peak",
                "needs `peak` total",
            ),
            ("readings |> demote taken_at |> last nope", "unknown column"),
            (
                "readings |> demote taken_at |> last",
                "takes one point column",
            ),
            // The ADR 0037 spelling is gone, not aliased (ADR 0044), and the
            // edit-distance hint points at the new one.
            (
                "readings |> demote taken_at |> assume { complete } |> latest taken_at",
                "did you mean `last`?",
            ),
            // The marker is a marker on one argument, so the flattened
            // application is an arity error that names the fix.
            (
                "readings |> demote taken_at |> assume { complete } \
                 |> last desc taken_at",
                "needs parentheses",
            ),
            (
                "readings |> demote taken_at |> assume { complete } \
                 |> last (desc (desc taken_at))",
                "must be an identifier",
            ),
        ] {
            let errs = pipe_ty(&s, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {:?}",
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
    }

    /// ADR 0049 decision 4: a population matches the residual key directly
    /// or as the flattening of exactly one unit reference, in order and
    /// domain; every other shape is still a mismatch.
    #[test]
    fn dense_population_matches_directly_or_through_one_reference() {
        let col = |name: &str, domain: ColumnType| Column {
            name: name.to_string(),
            domain,
        };
        let population = [
            col("plant", ColumnType::String),
            col("sensor", ColumnType::Int),
        ];
        let check = |residual: &[Column]| {
            population_matches(&population, &residual.iter().collect::<Vec<_>>())
        };
        assert!(check(&population));
        assert!(check(&[
            col("sensor.plant", ColumnType::String),
            col("sensor.sensor", ColumnType::Int),
        ]));
        // Two prefixes are two references, not one.
        assert!(!check(&[
            col("sensor.plant", ColumnType::String),
            col("probe.sensor", ColumnType::Int),
        ]));
        // Out of order, a different domain, or a column beside the reference.
        assert!(!check(&[
            col("sensor.sensor", ColumnType::Int),
            col("sensor.plant", ColumnType::String),
        ]));
        assert!(!check(&[
            col("sensor.plant", ColumnType::String),
            col("sensor.sensor", ColumnType::String),
        ]));
        assert!(!check(&[
            col("sensor.plant", ColumnType::String),
            col("sensor.sensor", ColumnType::Int),
            col("channel", ColumnType::Int),
        ]));
        // A prefix that is only a prefix of the name, not a field.
        assert!(!check(&[
            col("sensorx.plant", ColumnType::String),
            col("sensor.sensor", ColumnType::Int),
        ]));
    }

    #[test]
    fn dense_completes_the_grid() {
        let s = windowed_sources(true);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at \
                 |> closed \
                 |> map_bags |k, b| (.n = #b, .peak = bag.max b.temperature) \
                 |> dense w machines activated",
            )
            .expect("the dense worked example"),
        );
        // Decision 2: `#b` is a fold at `+`, which has an identity, so `n`
        // stays total and fills with zero; `bag.max` has none, so `peak` is
        // honestly absent on a filled row.
        assert!(t.qualifiers.totality.is_total("n"));
        assert!(t.qualifiers.totality.is_optional("peak"));
        // Decision 4: the fill establishes completeness, and the fact
        // survives the one key move the silence query needs.
        assert_eq!(t.qualifiers.completeness, Completeness::Complete);
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
        let silence = table_of(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at \
                 |> closed \
                 |> map_bags |k, b| (.n = #b) \
                 |> dense w machines activated \
                 |> demote w \
                 |> map_bags |k, b| (.silent = bag.sum b.n)",
            )
            .expect("no assume anywhere"),
        );
        assert_eq!(
            silence
                .content
                .key
                .iter()
                .map(|c| c.name.as_str())
                .collect::<Vec<_>>(),
            vec!["machine_id"]
        );
        // Without the fill, the same coarsening clears the fact and the
        // reducer demands it back (ADR 0035, ADR 0023).
        let errs = pipe_ty(
            &s,
            "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
             |> demote taken_at \
             |> closed \
             |> map_bags |k, b| (.n = #b) \
             |> demote w \
             |> map_bags |k, b| (.silent = bag.sum b.n)",
        )
        .expect_err("the coarsening cleared the fact");
        assert!(errs[0].message.contains("needs completeness"));
    }

    #[test]
    fn dense_rejections_name_their_rule() {
        let s = windowed_sources(true);
        let windowed = "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                        |> demote taken_at";
        let reduced = format!("{windowed} |> closed |> map_bags |k, b| (.n = #b)");
        for (src, needle) in [
            // Arity: both policy arguments are required (decision 3).
            (
                format!("{reduced} |> dense w"),
                "takes a window column".to_string(),
            ),
            // No grid: `dense` is the window-grid stage, not `resample`
            // (decision 5).
            (
                format!("{reduced} |> dense machine_id machines activated"),
                "carries no window fact".to_string(),
            ),
            // A column outside the key indexes nothing.
            (
                format!("{reduced} |> dense n machines activated"),
                "needs `n` in the key".to_string(),
            ),
            // No upper bound without `closed` (decision 3).
            // A grid nobody closed has no upper bound, even where the
            // reducer's own demand was met by a visible claim instead.
            (
                format!(
                    "{windowed} |> assume {{ complete }} \
                         |> map_bags |k, b| (.n = #b) \
                         |> dense w machines activated"
                ),
                "bounds the grid above by closedness".to_string(),
            ),
            // Before the reduction there is nothing to fill (decision 1).
            (
                format!("{windowed} |> closed |> dense w machines activated"),
                "completes reduced rows".to_string(),
            ),
            // The population must be keyed like the windowed rows.
            (
                format!("{reduced} |> dense w readings activated"),
                "keyed like the windowed rows".to_string(),
            ),
            (
                format!("{reduced} |> dense w fleet activated"),
                "unknown source `fleet`".to_string(),
            ),
            // The bound is a column of the population, total, and in the
            // window column's domain.
            (
                format!("{reduced} |> dense w machines started"),
                "no column `started`".to_string(),
            ),
            (
                format!("{reduced} |> dense w machines retired"),
                "needs `retired` total".to_string(),
            ),
            (
                format!("{reduced} |> dense w machines commissioned"),
                "which is deferred".to_string(),
            ),
        ] {
            let errs = pipe_ty(&s, &src).expect_err(&src);
            assert!(
                errs.iter().any(|e| e.message.contains(&needle)),
                "`{needle}` not found for `{src}`: {:?}",
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn closed_rejections_name_their_rule() {
        let contracted = windowed_sources(true);
        let bare = windowed_sources(false);
        for (s, src, needle) in [
            // No grid at all.
            (
                &contracted,
                "readings |> closed",
                "needs a window column in the key",
            ),
            // The point is still in the key, so the window is not yet whole.
            (
                &contracted,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) |> closed",
                "in the fiber, not in the key",
            ),
            // No contract: no mechanism, so the claim must be visible.
            (
                &bare,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at |> closed",
                "assume { complete }",
            ),
            // The watermark grain must survive to the point of the filter
            // (ADR 0041 decision 2).
            (
                &contracted,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at machine_id |> closed",
                "watermark grain",
            ),
            (
                &contracted,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at |> closed w",
                "takes no arguments",
            ),
        ] {
            let errs = pipe_ty(s, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {:?}",
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn window_rejections_name_their_rule() {
        let s = windowed_sources(true);
        for (src, needle) in [
            // `w` is fresh, unlike every other column argument.
            (
                "readings |> window temperature taken_at (15.0 * si.minute) (5.0 * si.minute)",
                "would duplicate column",
            ),
            (
                "readings |> window w nope (15.0 * si.minute) (5.0 * si.minute)",
                "unknown column",
            ),
            // The point needs a difference type (ADR 0036 decision 4).
            (
                "readings |> window w day (15.0 * si.minute) (5.0 * si.minute)",
                "deferred",
            ),
            (
                "readings |> window w temperature (15.0 * si.minute) (5.0 * si.minute)",
                "difference type",
            ),
            (
                "readings |> window w note (15.0 * si.minute) (5.0 * si.minute)",
                "total",
            ),
            // The extents are const, of the point's difference type,
            // positive, and exact on the millisecond grid.
            (
                "readings |> window w taken_at 15 (5.0 * si.minute)",
                "must be a duration",
            ),
            (
                "readings |> window w taken_at (0.0 * si.minute) (5.0 * si.minute)",
                "must be positive",
            ),
            (
                "readings |> window w taken_at (15.0 * si.minute) (-5.0 * si.minute)",
                "must be positive",
            ),
            (
                "readings |> window w taken_at (0.0001 * second) (5.0 * si.minute)",
                "not rounded",
            ),
            ("readings |> window w taken_at", "takes a window column"),
        ] {
            let errs = pipe_ty(&s, src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {:?}",
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
    }

    // ---- Reach (ADR 0048) ----

    /// `patients` keyed by `(cohort, id)`, the ADR 0048 Context store, with
    /// `cohort_mean`, the per-cohort statistic built from it, as a view.
    fn patient_sources() -> Sources {
        let patients = from_cols(
            "patients",
            "Patient",
            vec![
                scol("cohort", ColumnType::String, ColumnRole::Key, false),
                scol("id", ColumnType::Int, ColumnRole::Key, false),
                scol("age", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        let s = sample_sources().with("patients", patients);
        let mean = table_of(pipe_ty(&s, COHORT_MEAN).expect("the statistic checks"));
        s.with("cohort_mean", mean)
    }

    const COHORT_MEAN: &str = "patients |> demote id |> assume { complete } \
                               |> map_bags |k, b| (.total_age = bag.sum b.age)";

    /// The one split a table's values depend on, and the sides touched.
    fn only_split(t: &TableType) -> (SplitId, Touched) {
        let splits = &t.qualifiers.reach.splits;
        assert_eq!(splits.len(), 1, "expected one split, got {splits:?}");
        let (id, s) = splits.iter().next().expect("one split");
        (*id, s.touched)
    }

    fn view_side(s: &Sources, body: &str) -> TableType {
        let body = view_body(&format!("view v {{ {body} }}"));
        type_view(s, &body).expect("the view checks")
    }

    fn pair_of(pipe: PipeTy) -> (TableType, TableType) {
        match pipe {
            PipeTy::Pair(a, b) => (a, b),
            PipeTy::Table(_) => panic!("expected a pair"),
        }
    }

    #[test]
    fn a_store_is_its_own_root_and_touches_nothing() {
        let s = patient_sources();
        let t = table_of(pipe_ty(&s, "patients").expect("ok"));
        let r = &t.qualifiers.reach;
        assert_eq!(r.roots, BTreeSet::from(["patients".to_string()]));
        assert!(r.splits.is_empty() && r.groups.is_empty());
        assert_eq!(
            r.intact,
            BTreeSet::from(["cohort".to_string(), "id".to_string()])
        );
    }

    #[test]
    fn the_statistic_carries_a_gather_through_assume() {
        // Review fix: the content-identity stages keep the gather, or the
        // Context's own `cohort_mean` would get an opaque group.
        let s = patient_sources();
        let t = table_of(pipe_ty(&s, COHORT_MEAN).expect("ok"));
        assert_eq!(
            t.qualifiers.reach.gather,
            Some(BTreeSet::from(["cohort".to_string()]))
        );
    }

    #[test]
    fn a_whole_table_statistic_split_by_entity_touches_both_sides() {
        // The Context leak: disjoint, and not confined.
        let s = patient_sources();
        let (train, test) = pair_of(
            pipe_ty(
                &s,
                "patients |> lookup cohort_mean |k, r| (.cohort = k.cohort) |> split |k| k.id < 500",
            )
            .expect("building and splitting a contaminated table is not an error"),
        );
        assert!(train.qualifiers.lineage.disjoint(&test.qualifiers.lineage));
        assert_eq!(only_split(&train).1, Touched::Both);
        assert_eq!(only_split(&test).1, Touched::Both);
        assert_eq!(
            train.qualifiers.reach.groups,
            BTreeSet::from([Group::Fields(BTreeSet::from(["cohort".to_string()]))])
        );
    }

    #[test]
    fn a_split_aligned_with_the_statistic_confines_each_side() {
        // `lookup_demote_aggregate_split`: split by the lookup key, each
        // side's means come only from its own cohorts.
        let s = patient_sources();
        let (north, rest) = pair_of(
            pipe_ty(
                &s,
                "patients |> lookup cohort_mean |k, r| (.cohort = k.cohort) \
                 |> split |k| k.cohort == \"north\"",
            )
            .expect("ok"),
        );
        let (id, touched) = only_split(&north);
        assert_eq!(touched, Touched::Left);
        assert_eq!(north.qualifiers.reach.confined_to(id), Some(Side::Left));
        assert_eq!(rest.qualifiers.reach.confined_to(id), Some(Side::Right));
    }

    #[test]
    fn a_fixed_right_table_adds_no_group() {
        // `lookup_splitSafe`: a right table sharing no root is fixed.
        let s = sample_sources();
        let (lo, _) = pair_of(
            pipe_ty(
                &s,
                "readings |> lookup machines |k, r| (.machine = r.machine) |> split |k| k.ts > 100",
            )
            .expect("ok"),
        );
        let r = &lo.qualifiers.reach;
        assert!(r.groups.is_empty());
        assert_eq!(
            r.roots,
            BTreeSet::from(["machines".to_string(), "readings".to_string()])
        );
        assert_eq!(only_split(&lo).1, Touched::Left);
    }

    /// A second store of patients, sharing no root with `patients`.
    fn with_others(s: Sources) -> Sources {
        let others = from_cols(
            "others",
            "Patient",
            vec![
                scol("cohort", ColumnType::String, ColumnRole::Key, false),
                scol("id", ColumnType::Int, ColumnRole::Key, false),
                scol("age", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        s.with("others", others)
    }

    #[test]
    fn a_union_with_an_untagged_table_is_untagged() {
        // The unsplit store holds rows anywhere, so the union is not
        // disjoint from `train`, and a union with `train` is a bag.
        let s = patient_sources();
        let prelude = "let (train, test) = patients |> split |k| k.id < 500; \
                       let mixed = (test, patients) |> union \
                       |> assume { complete } \
                       |> map_bags |k, b| (.age = bag.sum b.age);";
        let train = view_side(&s, &format!("{prelude} train"));
        let mixed = view_side(&s, &format!("{prelude} mixed"));
        assert_eq!(mixed.qualifiers.lineage, Lineage::root());
        assert!(!train.qualifiers.lineage.disjoint(&mixed.qualifiers.lineage));
        let both = view_side(&s, &format!("{prelude} (train, mixed) |> union"));
        assert_eq!(both.qualifiers.cardinality, Cardinality::Bag);
    }

    #[test]
    fn a_union_with_the_unsplit_root_touches_both_sides() {
        // The root carries the other side's rows although it does not
        // mention the split.
        let s = patient_sources();
        let t = view_side(
            &s,
            "let (north, _) = patients |> split |k| k.cohort == \"north\"; \
             (north, patients) |> union",
        );
        assert_eq!(only_split(&t).1, Touched::Both);
    }

    #[test]
    fn a_union_with_a_foreign_table_stays_confined_but_unsupported() {
        let s = with_others(patient_sources());
        let t = view_side(
            &s,
            "let (north, _) = patients |> split |k| k.cohort == \"north\"; \
             (north, others) |> union",
        );
        let (id, touched) = only_split(&t);
        assert_eq!(touched, Touched::Left);
        assert_eq!(t.qualifiers.reach.splits[&id].supported, None);
    }

    #[test]
    fn an_aligned_statistic_needs_the_rows_on_the_side() {
        // The foreign rows of the south cohort would read the south mean,
        // which the other side's rows computed.
        let s = with_others(patient_sources());
        let t = view_side(
            &s,
            "let (north, _) = patients |> split |k| k.cohort == \"north\"; \
             (north, others) |> union |> lookup cohort_mean |k, r| (.cohort = k.cohort)",
        );
        assert_eq!(only_split(&t).1, Touched::Both);
    }

    #[test]
    fn the_unsplit_root_joined_with_a_fitted_statistic_touches_both() {
        // The rows come from both sides, whatever the right side touches.
        let s = patient_sources();
        let t = view_side(
            &s,
            "let (train, _) = patients |> split |k| k.id < 500; \
             let fitted = train |> demote id |> assume { complete } \
             |> map_bags |k, b| (.total_age = bag.sum b.age); \
             patients |> lookup fitted |k, r| (.cohort = k.cohort)",
        );
        assert_eq!(only_split(&t).1, Touched::Both);
    }

    #[test]
    fn a_statistic_fitted_on_train_stays_confined_to_train() {
        // Reach survives `demote`, unlike lineage.
        let s = patient_sources();
        let prelude = "let (train, test) = patients |> split |k| k.id < 500; \
                       let fitted = train |> demote id |> assume { complete } \
                       |> map_bags |k, b| (.total_age = bag.sum b.age);";
        let fitted = view_side(&s, &format!("{prelude} fitted"));
        assert_eq!(fitted.qualifiers.lineage, Lineage::root());
        assert_eq!(only_split(&fitted).1, Touched::Left);
        // Applied to its own side, still confined.
        let train = view_side(
            &s,
            &format!("{prelude} train |> lookup fitted |k, r| (.cohort = k.cohort)"),
        );
        assert_eq!(only_split(&train).1, Touched::Left);
        // Applied to the other side, it touches both: which the demand of
        // decision 4 allows, since that is what a fitted model does.
        let test = view_side(
            &s,
            &format!("{prelude} test |> lookup fitted |k, r| (.cohort = k.cohort)"),
        );
        assert_eq!(only_split(&test).1, Touched::Both);
    }

    #[test]
    fn a_statistic_from_the_whole_applied_to_one_side_touches_both() {
        // Decision 3, the upstream-statistic rule.
        let s = patient_sources();
        let by_entity = view_side(
            &s,
            "let (train, _) = patients |> split |k| k.id < 500; \
             train |> lookup cohort_mean |k, r| (.cohort = k.cohort)",
        );
        assert_eq!(only_split(&by_entity).1, Touched::Both);
        // On a split aligned with the statistic's gather, the confinement
        // survives: the same theorem read from the other end.
        let by_cohort = view_side(
            &s,
            "let (north, _) = patients |> split |k| k.cohort == \"north\"; \
             north |> lookup cohort_mean |k, r| (.cohort = k.cohort)",
        );
        assert_eq!(only_split(&by_cohort).1, Touched::Left);
    }

    #[test]
    fn a_reused_key_name_is_not_the_gathered_field() {
        // Review fix: `demote cohort`, rewrite it, `promote cohort` reuses
        // the name for other values, so the split by it is not aligned
        // with the statistic gathered along the original `cohort`.
        let s = patient_sources();
        let (a, _) = pair_of(
            pipe_ty(
                &s,
                "patients |> demote cohort \
                 |> flat_map |k, r| (...r, .cohort = \"x\") \
                 |> promote cohort \
                 |> lookup cohort_mean |k, r| (.cohort = k.cohort) \
                 |> split |k| k.cohort == \"north\"",
            )
            .expect("ok"),
        );
        assert_eq!(a.qualifiers.reach.groups, BTreeSet::from([Group::Opaque]));
        assert_eq!(only_split(&a).1, Touched::Both);
    }

    #[test]
    fn rewriting_a_groups_field_makes_the_group_opaque() {
        // A `demote` alone keeps the field intact, so the group survives a
        // round trip; a stage that can rewrite the attribute ends it.
        let s = patient_sources();
        let group = |src: &str| {
            table_of(pipe_ty(&s, src).expect("ok"))
                .qualifiers
                .reach
                .groups
        };
        let joined = "patients |> lookup cohort_mean |k, r| (.cohort = k.cohort) |> demote cohort";
        assert_eq!(
            group(&format!("{joined} |> promote cohort")),
            BTreeSet::from([Group::Fields(BTreeSet::from(["cohort".to_string()]))])
        );
        assert_eq!(
            group(&format!(
                "{joined} |> flat_map |k, r| (...r, .cohort = \"x\")"
            )),
            BTreeSet::from([Group::Opaque])
        );
    }

    #[test]
    fn recombining_the_sides_touches_both() {
        let s = patient_sources();
        let t = table_of(pipe_ty(&s, "patients |> split |k| k.id < 500 |> union").expect("ok"));
        assert_eq!(only_split(&t).1, Touched::Both);
    }

    #[test]
    fn assume_confined_claims_what_the_split_cannot_derive() {
        let s = patient_sources();
        let (train, test) = pair_of(
            pipe_ty(
                &s,
                "patients |> lookup cohort_mean |k, r| (.cohort = k.cohort) \
                 |> split |k| k.id < 500 |> assume { confined }",
            )
            .expect("ok"),
        );
        assert_eq!(only_split(&train).1, Touched::Left);
        assert_eq!(only_split(&test).1, Touched::Right);
    }

    #[test]
    fn assume_confined_must_follow_the_split() {
        let s = patient_sources();
        let errs = pipe_ty(&s, "(patients, patients) |> assume { confined }")
            .expect_err("a tuple is not a split");
        assert!(errs[0].message.contains("follow the `split` directly"));
        let errs = pipe_ty(&s, "patients |> assume { confined }").expect_err("not a pair");
        assert!(errs[0].message.contains("before the pair is taken apart"));
        let errs = pipe_ty(&s, "patients |> split |k| k.id < 5 |> assume { complete }")
            .expect_err("only `confined` over a pair");
        assert!(errs[0].message.contains("accepts only `confined`"));
    }

    #[test]
    fn dense_over_a_computed_population_key_keeps_it_not_intact() {
        // Proof fix: a filled row takes its key from the population, here
        // a `machine_id` computed from `alias`, so a split by it names no
        // side of the fleet's rows.
        let fleet = TableType::from_store(&Schema {
            store: "fleet".to_string(),
            kind: StoreKind::Store,
            unit: "Unit".to_string(),
            columns: vec![
                scol("machine_id", ColumnType::String, ColumnRole::Key, false),
                scol("site", ColumnType::String, ColumnRole::Key, false),
                scol("alias", ColumnType::String, ColumnRole::Attr, false),
                scol("activated", ColumnType::Instant, ColumnRole::Attr, false),
            ],
            cardinality: Cardinality::Singletons,
            foreign_keys: Vec::new(),
            lateness: Vec::new(),
            span: Span::new(0, 0),
        });
        let s = windowed_sources(true).with("fleet", fleet);
        let grid = |pop: &str| {
            view_side(
                &s,
                &format!(
                    "let pop = {pop}; \
                     let (a, _) = readings \
                     |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                     |> demote taken_at |> closed \
                     |> map_bags |k, b| (.n = #b) \
                     |> dense w pop activated |> split |k| k.machine_id == \"m1\"; \
                     a"
                ),
            )
        };
        let computed = grid(
            "fleet |> demote machine_id \
             |> flat_map |k, r| (.machine_id = r.alias, .activated = r.activated) \
             |> promote machine_id |> demote site |> assume { complete } \
             |> map_bags |k, b| (.activated = bag.min b.activated)",
        );
        assert_eq!(only_split(&computed).1, Touched::Both);
        // A population keyed by a store's own column keeps it intact.
        let stored = grid("machines");
        assert_eq!(only_split(&stored).1, Touched::Left);
    }

    #[test]
    fn dense_takes_the_populations_reach() {
        let s = windowed_sources(true);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at \
                 |> closed \
                 |> map_bags |k, b| (.n = #b) \
                 |> dense w machines activated",
            )
            .expect("ok"),
        );
        assert_eq!(
            t.qualifiers.reach.roots,
            BTreeSet::from(["machines".to_string(), "readings".to_string()])
        );
        // A population from another store is fixed: no group.
        assert!(t.qualifiers.reach.groups.is_empty());
    }

    #[test]
    fn dense_through_a_reference_keeps_the_populations_side() {
        // The readings reach their machine through a reference, and the
        // population is one side of a split of `machines`: the filled grid
        // is confined to that side, and its rows are not all the side's.
        let schema = |store: &str, columns, lateness| Schema {
            store: store.to_string(),
            kind: StoreKind::Registry,
            unit: store.to_string(),
            columns,
            cardinality: Cardinality::Singletons,
            foreign_keys: Vec::new(),
            lateness,
            span: Span::new(0, 0),
        };
        let readings = schema(
            "readings",
            vec![
                scol(
                    "machine.machine_id",
                    ColumnType::String,
                    ColumnRole::Key,
                    false,
                ),
                scol("taken_at", ColumnType::Instant, ColumnRole::Key, false),
                scol("temperature", ColumnType::Real, ColumnRole::Attr, false),
            ],
            vec![crate::model::Lateness {
                column: "taken_at".to_string(),
                bound: 600_000,
                grain: vec!["machine.machine_id".to_string()],
                span: Span::new(0, 0),
            }],
        );
        let machines = schema(
            "machines",
            vec![
                scol("machine_id", ColumnType::String, ColumnRole::Key, false),
                scol("activated", ColumnType::Instant, ColumnRole::Attr, false),
            ],
            Vec::new(),
        );
        let s = Sources::new()
            .with("machines", TableType::from_store(&machines))
            .with_ambient(ambient_with_modules(&["bag", "si"]))
            .with_consts(BTreeMap::new(), modules_map(&["si"]));
        let (north, _) =
            pair_of(pipe_ty(&s, "machines |> split |k| k.machine_id == \"m1\"").expect("split"));
        let (id, _) = only_split(&north);
        let s = s
            .with("readings", TableType::from_store(&readings))
            .with("north", north);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at \
                 |> closed \
                 |> map_bags |k, b| (.n = #b) \
                 |> dense w north activated",
            )
            .expect("ok"),
        );
        let reach = &t.qualifiers.reach;
        assert_eq!(reach.confined_to(id), Some(Side::Left));
        assert_eq!(reach.splits[&id].supported, None);
        assert!(reach.groups.is_empty());
    }

    /// `cohorts`, keyed by `cohort`, and `pals`, patients who name a
    /// friend cohort: a lookup by the friend reads `cohorts` at a key no
    /// split of `pals` aligns with.
    fn pal_sources() -> Sources {
        let cohorts = from_cols(
            "cohorts",
            "Cohort",
            vec![
                scol("cohort", ColumnType::String, ColumnRole::Key, false),
                scol("size", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        let pals = from_cols(
            "pals",
            "Pal",
            vec![
                scol("cohort", ColumnType::String, ColumnRole::Key, false),
                scol("id", ColumnType::Int, ColumnRole::Key, false),
                scol("friend", ColumnType::String, ColumnRole::Attr, false),
            ],
        );
        sample_sources().with("cohorts", cohorts).with("pals", pals)
    }

    #[test]
    fn a_statistic_read_through_a_reference_is_not_gathered() {
        // Proof fix: `stat` at `north` sums the sizes of the pals' friend
        // cohorts, `south` among them, so the north side read a south row.
        let s = pal_sources();
        let stat = "pals |> lookup_total cohorts |k, r| (.cohort = r.friend) \
                    |> demote id |> assume { complete } \
                    |> map_bags |k, b| (.total = bag.sum b.size)";
        assert_eq!(
            table_of(pipe_ty(&s, stat).expect("ok"))
                .qualifiers
                .reach
                .gather,
            None
        );
        let t = view_side(
            &s,
            &format!(
                "let (north, _) = cohorts |> split |k| k.cohort == \"north\"; \
                 let stat = {stat}; \
                 north |> lookup stat |k, r| (.cohort = k.cohort)"
            ),
        );
        assert_eq!(only_split(&t).1, Touched::Both);
    }

    #[test]
    fn a_union_with_a_root_read_for_values_adds_an_opaque_group() {
        // Proof fix: the north pals read the size of their friend cohort,
        // whose row the union puts on the other side.
        let s = pal_sources();
        let (north, _) = pair_of(
            pipe_ty(
                &s,
                "(pals |> lookup_total cohorts |k, r| (.cohort = r.friend), \
                  cohorts |> flat_map |k, r| (.id = 0, .friend = \"x\", .size = r.size) \
                  |> promote id) \
                 |> union |> split |k| k.cohort == \"north\"",
            )
            .expect("ok"),
        );
        assert_eq!(
            north.qualifiers.reach.groups,
            BTreeSet::from([Group::Opaque])
        );
        assert_eq!(only_split(&north).1, Touched::Both);
        // Recombining a split's sides reads no root for values.
        let t = table_of(pipe_ty(&s, "pals |> split |k| k.id < 5 |> union").expect("ok"));
        assert!(t.qualifiers.reach.groups.is_empty());
    }
}
