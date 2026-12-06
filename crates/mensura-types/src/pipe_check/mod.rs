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

use mensura_syntax::{BinOp, Expr, ExprKind, Span};

use crate::expr_check::{Context, Optionality, Ty, TypeError, type_expr};
use crate::model::ColumnType;
use crate::suggest::suffix;
use crate::table::{Column, Side, SplitId, TableType};

mod assume;
mod bags;
mod dense;
mod join;
mod keys;
mod partition;
mod propagate;
mod rows;
mod split;
mod view;
mod windows;

use assume::{op_assume, op_completeness_check};
use bags::op_map_bags;
use dense::op_dense;
use join::{JoinKind, op_join};
use keys::{op_demote, op_pivot, op_promote, op_unpivot};
pub use partition::{CheckedPartition, type_partition, view_demands};
use propagate::propagate_reach;
use rows::op_flat_map;
use split::{op_split, op_union};
pub use view::{rename_part_refs, table_references, type_view, type_view_body};
use windows::{op_closed, op_last, op_window};

// The names the tests reach through `use super::*`.
#[cfg(test)]
use crate::table::{Completeness, Lineage};
#[cfg(test)]
use dense::population_matches;
#[cfg(test)]
use mensura_syntax::Block;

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
    /// The checked partitions, by name, for a view's demands (ADR 0050).
    /// Their parts are bound in `bound` as `name.part`.
    partitions: BTreeMap<String, PartitionInfo>,
}

/// What a view's demands need to know of a checked partition (ADR 0050):
/// its identity as a split, its parts in order (the first is the split's
/// left side), and its flow.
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
            const OPS: [&str; 16] = [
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
        "promote" | "demote" | "assume" | "completeness_check" | "window" | "closed" => result,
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
        "map_bags" | "assume" | "completeness_check" | "dense" | "demote" => result,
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

/// Whether `name` is a unit-reference group prefix among `cols` (ADR 0032):
/// some flattened column continues it past a `.`.
fn is_group_prefix(cols: &[Column], name: &str) -> bool {
    cols.iter().any(|c| {
        c.name.len() > name.len()
            && c.name.starts_with(name)
            && c.name.as_bytes()[name.len()] == b'.'
    })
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
