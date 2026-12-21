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

use mensura_syntax::{BinOp, Expr, ExprKind, Span, flatten_app};

use crate::expr_check::{
    CompletenessRemedy, Context, Note, Optionality, Ty, TypeError, failure_origin, type_expr,
};
use crate::model::ColumnType;
use crate::refs::table_name;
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
pub mod trace;
mod view;
mod windows;

use assume::op_assume;
use bags::op_map_bags;
use dense::op_dense;
use join::{JoinKind, op_join};
pub use keys::{KeyMove, RekeyError, rekey_move};
use keys::{group_message, op_demote, op_pivot, op_promote, op_unpivot, rekey_error, rekey_target};
pub use partition::{CheckedPartition, type_partition, view_demands};
use propagate::propagate_reach;
use rows::{op_filter, op_flat_map};
use split::{op_split, op_union};
use trace::{Checked, Fact, Stage, StageKind, Status, Trace};
pub use view::{trace_view, type_view, type_view_body};
use windows::{closing_window, op_closed, op_last, op_window};

// The names the tests reach through `use super::*`.
#[cfg(test)]
use crate::refs::table_references;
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
    /// For each `let` name of the view body being checked, the stages of
    /// its [`Trace`] that computed it.
    origins: BTreeMap<String, Vec<usize>>,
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
    /// The source's key fields, for the confinement diagnostic only.
    pub source_key: BTreeSet<String>,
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
    fn bind(&mut self, name: &str, pipe: PipeTy, from: Vec<usize>) {
        self.bound.insert(name.to_string(), pipe);
        self.origins.insert(name.to_string(), from);
    }

    fn get(&self, name: &str) -> Option<&PipeTy> {
        self.bound.get(name)
    }

    /// Why a stage head the program binds (a top-level `let`, or an
    /// imported module) is not a stage: a stage is a built-in table
    /// operation, and a binding is a value.
    fn binding_not_stage(&self, name: &str) -> Option<String> {
        if let Some(value) = self.consts.get(name) {
            let what = if matches!(value, crate::consts::ConstValue::Closure(_)) {
                "a function the program defines"
            } else {
                "a value the program defines"
            };
            return Some(not_a_stage(name, what, Some(value)));
        }
        if self.modules.contains_key(name) {
            return Some(not_a_stage(name, "a module", None));
        }
        None
    }

    /// The same for a stage head `m.x` naming a member of an imported
    /// module, as in `|> series.lag`.
    fn member_not_stage(&self, head: &Expr) -> Option<String> {
        let ExprKind::Member(base, member) = &head.kind else {
            return None;
        };
        let ExprKind::Name(module) = &base.kind else {
            return None;
        };
        let env = self.modules.get(module.as_str())?;
        let name = format!("{module}.{}", member.name);
        let value = env.values.get(&member.name);
        let what = format!("a member of the module `{module}`");
        Some(not_a_stage(&name, &what, value))
    }

    fn origin(&self, name: &str) -> Option<&[usize]> {
        self.origins.get(name).map(Vec::as_slice)
    }

    /// The keyless `store` whose rows `table` is, when it is keyless and
    /// has exactly one, where `registry` is the better fix for a reducer's
    /// missing completeness (ADR 0076).  A keyed source demoted to no key
    /// is not one: a registry's fact would not survive the `demote`
    /// (ADR 0035).
    fn keyless_store(&self, table: &TableType) -> Option<String> {
        let roots = &table.qualifiers.reach.row_roots;
        let [root] = roots.iter().collect::<Vec<_>>()[..] else {
            return None;
        };
        let source = self.table(root)?;
        (table.content.key.is_empty()
            && source.content.key.is_empty()
            && source.qualifiers.completeness == crate::table::Completeness::Incomplete
            && source.qualifiers.reach.row_roots == *roots)
            .then(|| root.clone())
    }

    /// How `table`'s missing completeness is best established at a stage
    /// that demands it: a mechanism when one would discharge the demand
    /// there, `assume { complete }` otherwise.
    pub(crate) fn completeness_remedy(&self, table: &TableType) -> CompletenessRemedy {
        if let Some(store) = self.keyless_store(table) {
            return CompletenessRemedy::Registry(store);
        }
        match closing_window(table) {
            Some(window) => CompletenessRemedy::Closed(window),
            None => CompletenessRemedy::Assume,
        }
    }

    /// The part, as `partition.part`, every row of `table` lies in, when
    /// some partition's split carries it (ADR 0050).
    pub fn part_of(&self, table: &TableType) -> Option<String> {
        self.partitions.iter().find_map(|(name, info)| {
            let side = table.qualifiers.reach.splits.get(&info.id)?.supported?;
            Some(format!("{name}.{}", info.part_at(side)))
        })
    }

    /// Each bound partition's split, with its name and parts.
    pub fn partition_splits(&self) -> Vec<(SplitId, String, Vec<String>)> {
        self.partitions
            .iter()
            .map(|(name, info)| (info.id, name.clone(), info.parts.clone()))
            .collect()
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
    TypeError::new(message, span)
}

fn error(message: impl Into<String>, span: Span) -> Vec<TypeError> {
    vec![te(message, span)]
}

/// Type a pipeline expression, collecting all diagnostics.
pub fn type_pipeline(sources: &Sources, expr: &Expr) -> Result<PipeTy, Vec<TypeError>> {
    let checked = check_pipeline(sources, expr, &mut Trace::default());
    match checked.out {
        Some(out) if checked.errs.is_empty() => Ok(out),
        _ => Err(checked.errs),
    }
}

/// Type a pipeline expression, recording its stages in `trace`.  The
/// result's type is kept past a stage that fails only for want of a fact
/// (see [`trace`]), with that stage's error among the result's errors.
fn check_pipeline(sources: &Sources, expr: &Expr, trace: &mut Trace) -> Checked {
    let read = |name: &str, trace: &mut Trace| -> Checked {
        let Some(pipe) = sources.get(name) else {
            let message = if sources.ambient.contains_key(name) {
                format!("`{name}` is a constant, not a table")
            } else {
                sources.unknown(name)
            };
            return Checked::failed(error(message, expr.span));
        };
        // A `let` name continues the stages that computed it.
        let from = match sources.origin(name) {
            Some(from) => from.to_vec(),
            None => vec![trace.push(Stage {
                kind: StageKind::Source(name.to_string()),
                span: expr.span,
                inputs: Vec::new(),
                output: Some(pipe.clone()),
                status: Status::Checked,
            })],
        };
        Checked {
            out: Some(pipe.clone()),
            from,
            errs: Vec::new(),
        }
    };
    match &expr.kind {
        ExprKind::Name(name) => read(name, trace),
        // A part of a partition, `by_patient.train` (ADR 0050).
        ExprKind::Member(..) if table_name(expr).is_some() => {
            let name = table_name(expr).unwrap_or_default();
            if sources.get(&name).is_none() {
                return Checked::failed(error(sources.unknown(&name), expr.span));
            }
            read(&name, trace)
        }
        ExprKind::Tuple(items) if items.len() == 2 => {
            let mut errs = Vec::new();
            let mut from = Vec::new();
            let mut sides = Vec::new();
            for item in items {
                let side = check_pipeline(sources, item, trace);
                errs.extend(side.errs);
                from.extend(side.from);
                sides.push(side.out.and_then(|p| match expect_table(p, item.span) {
                    Ok(t) => Some(t),
                    Err(e) => {
                        errs.extend(e);
                        None
                    }
                }));
            }
            let out = match (sides.remove(0), sides.remove(0)) {
                (Some(a), Some(b)) => Some(PipeTy::Pair(a, b)),
                _ => None,
            };
            Checked { out, from, errs }
        }
        ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
            let input = check_pipeline(sources, lhs, trace);
            apply_application(sources, rhs, Some(input), trace)
        }
        ExprKind::App(..) => apply_application(sources, expr, None, trace),
        _ => Checked::failed(error("not a pipeline expression", expr.span)),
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

fn clear_complete_at(output: PipeTy) -> PipeTy {
    match output {
        PipeTy::Table(mut t) => {
            t.qualifiers.complete_at.clear();
            PipeTy::Table(t)
        }
        PipeTy::Pair(mut a, mut b) => {
            a.qualifiers.complete_at.clear();
            b.qualifiers.complete_at.clear();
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
    piped: Option<Checked>,
    trace: &mut Trace,
) -> Checked {
    let (head, mut args) = flatten_app(op_expr);
    let ExprKind::Name(op) = &head.kind else {
        let mut errs = piped.map(|p| p.errs).unwrap_or_default();
        let message = sources
            .member_not_stage(head)
            .unwrap_or_else(|| "expected a pipeline operation".to_string());
        errs.extend(error(message, op_expr.span));
        return Checked::failed(errs);
    };
    let input = match piped {
        Some(input) => input,
        None => {
            // Bare application: the piped input is the trailing argument.
            // Peeling it is sound only for a saturated stage; an unsaturated
            // form is partial application (ADR 0018, open question 2), not yet
            // supported.
            let Some(last) = args.pop() else {
                return Checked::failed(error("a pipeline operation needs an input", head.span));
            };
            check_pipeline(sources, last, trace)
        }
    };
    let span = Span::new(
        head.span.start,
        args.last().map_or(head.span.end, |a| a.span.end),
    );
    let Checked {
        out: input,
        from,
        mut errs,
    } = input;
    let stage = |output, status| Stage {
        kind: StageKind::Op(op.clone()),
        span,
        inputs: from.clone(),
        output,
        status,
    };
    let Some(input) = input else {
        let at = trace.push(stage(None, Status::NotChecked));
        return Checked {
            out: None,
            from: vec![at],
            errs,
        };
    };
    let (out, status) = match dispatch_op(sources, op, &args, input.clone(), head.span) {
        Ok(out) => (Some(out), Status::Checked),
        Err(mut stage_errs) => {
            // The facts that would let the stage through: the fewest of
            // those its input lacks.
            let lacking: Vec<Fact> = Fact::ALL
                .into_iter()
                .filter(|f| !f.holds_on(&input))
                .collect();
            let mut tries: Vec<Vec<Fact>> = lacking.iter().map(|f| vec![*f]).collect();
            if lacking.len() > 1 {
                tries.push(lacking.clone());
            }
            let granted = tries.into_iter().find_map(|facts| {
                let mut granted = input.clone();
                for f in &facts {
                    f.grant_on(&mut granted);
                }
                dispatch_op(sources, op, &args, granted, head.span)
                    .ok()
                    .map(|out| (facts, out))
            });
            let missing = granted.as_ref().map_or(&[][..], |(f, _)| &f[..]);
            if let Some(first) = stage_errs.first_mut() {
                first.notes.extend(trace.notes(op, &from, &input, missing));
            }
            errs.extend(stage_errs);
            match granted {
                Some((facts, out)) => (Some(out), Status::Unmet(facts)),
                None => (None, Status::Failed),
            }
        }
    };
    let at = trace.push(stage(out.clone(), status));
    Checked {
        out,
        from: vec![at],
        errs,
    }
}

/// Dispatch a resolved pipeline operation to its handler.  Shared by the pipe
/// and bare-application forms via [`apply_application`].
/// The diagnostic for a stage head that names a binding: what the name
/// is, that only built-in operations are stages, and where a function of
/// the program can be used instead.
fn not_a_stage(name: &str, what: &str, value: Option<&crate::consts::ConstValue>) -> String {
    let instead = if matches!(value, Some(crate::consts::ConstValue::Closure(_))) {
        "; apply it to values in the expressions inside a stage, such as a \
         `flat_map` row or a `map_bags` bag"
    } else {
        "; use it in the expressions inside a stage"
    };
    format!(
        "`{name}` is {what}, not a table operation: a pipeline stage is one of the \
         built-in operations (`flat_map`, `filter`, `map_bags`, `lookup`, ...){instead}"
    )
}

fn dispatch_op(
    sources: &Sources,
    op: &str,
    args: &[&Expr],
    input: PipeTy,
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    if op == "rekey" {
        return rekey(sources, args, input, span);
    }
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
        "filter" => op_filter(sources, input, args, span),
        "map_bags" => op_map_bags(sources, input, args, span),
        "split" => op_split(sources, input, args, span),
        "union" => op_union(input, args, span),
        "lookup" => op_join(sources, input, args, span, JoinKind::Left),
        "lookup_total" => op_join(sources, input, args, span, JoinKind::Total),
        "unpivot" => op_unpivot(input, args, span),
        "pivot" => op_pivot(input, args, span),
        "assume" => op_assume(input, args, span),
        "window" => op_window(sources, input, args, span),
        "closed" => op_closed(input, args, span),
        "last" => op_last(sources, input, args, span),
        "dense" => op_dense(sources, input, args, span),
        other => {
            // TODO(ADR-0025): `map` is a deliberately vacant name. Give it a
            // pointed diagnostic ("no `map` in Mensura: `flat_map` receives a
            // row, `map_bags` receives the bag") instead of the generic
            // edit-distance suggestion below.
            const OPS: [&str; 17] = [
                "promote",
                "demote",
                "rekey",
                "flat_map",
                "filter",
                "map_bags",
                "split",
                "union",
                "lookup",
                "lookup_total",
                "unpivot",
                "pivot",
                "assume",
                "window",
                "closed",
                "last",
                "dense",
            ];
            // A name the program binds is a value, never a stage: say so
            // before guessing at a built-in it might have meant.
            if let Some(message) = sources.binding_not_stage(other) {
                return Err(error(message, span));
            }
            // A name from SQL or a dataframe library points at the lookups,
            // which attach a table by its own key (issue #243).
            let hint = if matches!(other, "join" | "merge" | "left_join") {
                "; to attach columns from a table by its key, use `lookup` \
                 (a row with no match gets missing values) or `lookup_total` \
                 (every row must match)"
                    .to_string()
            } else if matches!(other, "group_by" | "groupby" | "group") {
                // A grouping name points at `rekey` (ADR 0084).
                "; to make columns the table's key, use `rekey` with the \
                 columns of the new key (`rekey ()` for none); a reducing \
                 `map_bags` then reduces each key's bag"
                    .to_string()
            } else {
                suffix(other, OPS.iter().map(|s| s.to_string()))
            };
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
        "promote" | "demote" | "assume" | "window" | "closed" => result,
        // `dense` adds rows at fresh keys of the key it already has, so
        // every grading it was handed still holds (ADR 0038 decision 4's
        // fact is about the window column, and the gradings are what let
        // the subsequent `demote` re-derive its cardinality).
        "dense" => result,
        _ => sync_functional(result),
    };
    // Completeness at a coarser key (ADR 0083) survives only the stages a
    // lemma backs: the key moves, `assume`, and the key-preserving strict
    // fiber maps (`Mensura.demote_fiberMap_fiberCompleteWrt`): the reducers
    // `map_bags` and `last`, and the row-wise `flat_map`, `filter`,
    // `closed`, and the lookups (which apply their own right-side
    // condition).  Every other stage keeps what its own rules derive at its
    // output key.
    let result = match op {
        "promote" | "demote" | "assume" | "map_bags" | "last" | "flat_map" | "filter"
        | "closed" | "lookup" | "lookup_total" => result,
        _ => clear_complete_at(result),
    };
    // The two grid facts of ADR 0038 each have one producer and one
    // consumer, one stage apart, so they are cleared centrally rather than
    // at each site: `map_bags` records which columns a single combiner
    // produced, `dense` reads them and records the completed grid, and
    // `demote` consumes that grid and clears it itself.  The
    // content-identity stages carry both, having changed nothing either
    // fact speaks about.
    Ok(match op {
        "map_bags" | "assume" | "dense" | "demote" => result,
        _ => clear_grid_facts(result),
    })
}

/// `rekey cols` (ADR 0084): a derived form, checked as the `demote`,
/// the `promote`, or both in that order, that its target implies from the
/// input's key, so every rule of those stages (reach, gradings,
/// completeness) runs as its own.
fn rekey(
    sources: &Sources,
    args: &[&Expr],
    input: PipeTy,
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let target = rekey_target(args, span)?;
    let PipeTy::Table(table) = &input else {
        return Err(error("expected a single table, found a pair", span));
    };
    let key = key_columns(table);
    let attrs: Vec<&str> = table
        .content
        .columns
        .iter()
        .map(|c| c.name.as_str())
        .collect();
    let names: Vec<&str> = target.iter().map(|(n, _)| *n).collect();
    let key_refs: Vec<&str> = key.iter().map(String::as_str).collect();
    let moves: Vec<(&str, Vec<String>)> = match rekey_move(&key_refs, &attrs, &names) {
        Ok(KeyMove::Demote(cols)) => vec![("demote", cols)],
        Ok(KeyMove::Promote(cols)) => vec![("promote", cols)],
        Ok(KeyMove::Both { demote, promote }) => vec![("demote", demote), ("promote", promote)],
        Err(e) => return Err(vec![rekey_error(table, &target, e, span)]),
    };
    // A flattened compound component moves only with its group, which
    // the key moves defer (ADR 0032).
    if let Some(col) = moves.iter().flat_map(|(_, m)| m).find(|c| c.contains('.')) {
        let group = col.split('.').next().unwrap_or(col);
        return Err(error(group_message(group), span));
    }
    // A promoted column is written, so its diagnostics point at it; a
    // demoted one is not, so they point at the operation.
    let at = |col: &str| {
        target
            .iter()
            .find(|(n, _)| *n == col)
            .map_or(span, |(_, s)| *s)
    };
    // A mixed target is the demote, then the promote, each checked as
    // its own stage would be.  Their errors name the derived stage, so a
    // note says which one this `rekey` is.
    let derived = moves
        .iter()
        .map(|(op, cols)| format!("{op} {}", cols.join(" ")))
        .collect::<Vec<_>>()
        .join(" |> ");
    let mut out = input;
    for (inner, moved) in &moves {
        let exprs: Vec<Expr> = moved
            .iter()
            .map(|c| Expr {
                kind: ExprKind::Name(c.clone()),
                span: at(c),
            })
            .collect();
        let refs: Vec<&Expr> = exprs.iter().collect();
        out = dispatch_op(sources, inner, &refs, out, span).map_err(|mut errs| {
            for e in &mut errs {
                e.notes.push(Note {
                    message: format!("this `rekey` is checked as `{derived}`"),
                    span,
                });
            }
            errs
        })?;
    }
    Ok(out)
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

/// Require an expression to be a *total* boolean (an `if` condition or a
/// `filter` predicate, named by `what`): the branching boundary of ADR 0039
/// decision 3, so a missing value never decides a row (ADR 0082).
fn require_known_bool(ctx: &Context, cond: &Expr, what: &str) -> Vec<TypeError> {
    match type_expr(ctx, cond) {
        Err(e) => e,
        Ok(Ty::Value {
            domain: ColumnType::Bool,
            opt: Optionality::Total,
            ..
        }) => Vec::new(),
        // ADR 0056 decision 5.
        Ok(Ty::Value {
            domain: ColumnType::Bool,
            opt,
            ..
        }) if opt.may_fail() => error(
            format!(
                "{what} may be invalid; state what a failure decides \
                 with `!! true` or `!! false`"
            ),
            cond.span,
        ),
        Ok(Ty::Value {
            domain: ColumnType::Bool,
            opt: Optionality::Optional,
            ..
        }) => error(
            // ADR 0039.
            format!(
                "{what} may be missing; state the absent-row policy \
                 with `?? true` or `?? false`"
            ),
            cond.span,
        ),
        Ok(_) => error(format!("{what} must be a known boolean"), cond.span),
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
        Ty::Value { domain, opt, .. } => Some((domain.clone(), *opt)),
        Ty::Bag { .. }
        | Ty::Rows(_)
        | Ty::Record(_)
        | Ty::Desc(_)
        | Ty::Lex(_)
        | Ty::Fn(_)
        | Ty::Builtin(_) => None,
    }
}

/// The storage boundary of the failure marker (ADR 0056 decision 5): a
/// value that may have failed is no column of any table, at any stage.
/// With the field's value at hand, the diagnostic points at the operation
/// that may produce the invalid value.
fn failing_column(
    ctx: &Context,
    name: &str,
    opt: Optionality,
    span: Span,
    value: Option<&Expr>,
) -> Option<TypeError> {
    opt.may_fail().then(|| {
        te(
            format!(
                "`{name}` may be invalid, and a failure is never a column; \
                 write `!! missing` after the operation that may fail, to keep \
                 the row and mark the value missing; `!! d` with a default `d` \
                 is a deliberate choice, for when an invalid input means `d`"
            ),
            value.map_or(span, |v| failure_origin(ctx, v)),
        )
    })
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
                scol("machine", ColumnType::Text, ColumnRole::Attr, false),
                scol("temperature", ColumnType::Real, ColumnRole::Attr, false),
                scol("taken_at", ColumnType::Date, ColumnRole::Attr, false),
                scol("peak", ColumnType::Real, ColumnRole::Attr, true),
                scol("flag", ColumnType::Bool, ColumnRole::Attr, false),
                scol("note", ColumnType::Text, ColumnRole::Attr, true),
            ],
        );
        let machines = from_cols(
            "machines",
            "Machine",
            vec![
                scol("machine", ColumnType::Text, ColumnRole::Key, false),
                scol("vendor", ColumnType::Text, ColumnRole::Attr, false),
            ],
        );
        Sources::new()
            .with("readings", readings)
            .with("machines", machines)
            .with_ambient(ambient_with_modules(&["bag", "series", "unicode"]))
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
            ambient.insert((*name).to_string(), env.record());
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
                scol("machine_id", ColumnType::Text, ColumnRole::Key, false),
                scol("taken_at", ColumnType::Instant, ColumnRole::Key, false),
                scol("temperature", ColumnType::Real, ColumnRole::Attr, false),
                scol("seq", ColumnType::Int, ColumnRole::Attr, false),
                scol("day", ColumnType::Date, ColumnRole::Attr, false),
                scol("clock", ColumnType::DateTime, ColumnRole::Attr, false),
                scol("peak", ColumnType::Real, ColumnRole::Attr, true),
                scol("note", ColumnType::Text, ColumnRole::Attr, true),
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
                scol("machine_id", ColumnType::Text, ColumnRole::Key, false),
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

    /// Asserts that `src` is rejected with a diagnostic containing `needle`.
    fn assert_rejects(s: &Sources, src: &str, needle: &str) {
        let errs = pipe_ty(s, src).expect_err(src);
        assert!(
            errs.iter().any(|e| e.message.contains(needle)),
            "`{needle}` not found for `{src}`: {:?}",
            errs.iter().map(|e| &e.message).collect::<Vec<_>>()
        );
    }

    // ADR 0072: where a stage reads a record, it reads a block's result,
    // and every record rule holds there unchanged.
    #[test]
    fn a_stage_reads_a_block_through_to_its_result() {
        let s = sample_sources();
        for src in [
            "readings |> flat_map |k, r| { let t = r.temperature; (.t = t, .u = t * 2.0) }",
            "readings |> flat_map |k, r| { let t = r.temperature; \
             if t > 1.0 then { let u = t * 2.0; (.u = u) } else (.u = 0.0) }",
            "readings |> flat_map |k, r| { let t = r.temperature; ((.u = t), (.u = t + 1.0)) }",
            "readings |> map_bags |k, b| { let n = #b; (.n = n, .m = n + 1) }",
            "readings |> lookup machines |_, r| { let m = r.machine; (.machine = m) }",
            "readings |> flat_map |k, r| { let row = r; (...row, .u = 1.0) }",
        ] {
            assert!(pipe_ty(&s, src).is_ok(), "{src}: {:?}", pipe_ty(&s, src));
        }
        for (src, needle) in [
            (
                "readings |> map_bags |k, b| { let n = #b; n }",
                "`map_bags`'s lambda must return a record",
            ),
            (
                "readings |> map_bags |k, b| { let n = #b; (.ts = n) }",
                "may not set the key column `ts`",
            ),
            (
                "readings |> flat_map |k, r| { let t = k.ts; (.ts = t) }",
                "may not set the key column `ts`",
            ),
            // Every row keeps its key: the fix is to leave it out, and a row
            // of nothing but its key is `()` (ADR 0082).
            (
                "readings |> flat_map |k, r| (.ts = k.ts, .t = r.temperature)",
                "leave the field out",
            ),
            ("readings |> flat_map |k, r| (.ts = k.ts)", "return `()`"),
            // A row value obeys the same rule: returning the key `k` set
            // the key column, which was then stored twice.
            (
                "readings |> flat_map |k, r| k",
                "may not set the key column `ts`",
            ),
            ("readings |> flat_map |k, r| k", "return `()`"),
            (
                "readings |> flat_map |k, r| { let x = k; (x, r) }",
                "may not set the key column `ts`",
            ),
            (
                "readings |> lookup machines |_, r| { let m = r.machine; (.vendor = m) }",
                "machine",
            ),
            (
                "readings |> flat_map |k, r| { let p = parse[.a: int!] \"{.a}\" r.machine; \
                 (...p, .u = 1.0) }",
                "a spread takes a path to a record",
            ),
        ] {
            assert_rejects(&s, src, needle);
        }
    }

    #[test]
    fn a_spread_of_the_key_is_one_error() {
        // `...k` over a two-column key names both columns at the spread.
        let s = sample_sources();
        for op in ["flat_map |k, r|", "map_bags |k, b|"] {
            let src = format!("readings |> promote machine |> {op} (...k, .n = 1)");
            let errs = pipe_ty(&s, &src).expect_err(&src);
            assert_eq!(errs.len(), 1, "{src}: {errs:?}");
            assert!(errs[0].message.contains("`machine`, `ts`"), "{errs:?}");
        }
    }

    // ADR 0056 decision 5: no stage's rows hold a failure, and none passes
    // a decision.  Discharged, the same value is a column.
    #[test]
    fn a_failure_is_no_column_key_or_condition() {
        let s = sample_sources();
        let failing = "cast[int!, exact] r.temperature";
        for (src, needle) in [
            (
                format!("readings |> flat_map |k, r| (.n = {failing})"),
                "`n` may be invalid",
            ),
            // Not only the last stage: no table has such a column.
            (
                format!("readings |> flat_map |k, r| (.n = {failing}) |> promote n"),
                "`n` may be invalid",
            ),
            // The hint leads with keeping the row, the value marked missing.
            (
                format!("readings |> flat_map |k, r| (.n = {failing})"),
                "write `!! missing` after the operation that may fail",
            ),
            (
                format!("readings |> flat_map |k, r| (.n = {failing})"),
                "is a deliberate choice",
            ),
            (
                "readings |> flat_map |k, r| (.n = if r.flag then k.ts else invalid \"late\")"
                    .to_string(),
                "`n` may be invalid",
            ),
            (
                "readings |> map_bags |k, b| (.n = cast[int!, exact] (bag.sum b.temperature))"
                    .to_string(),
                "`n` may be invalid",
            ),
            (
                "readings |> map_bags |k, b| (.n = cast[int!, exact] b.temperature)".to_string(),
                "`n` may be invalid",
            ),
            (
                format!("readings |> filter |k, r| {failing} > 2"),
                "`!! true` or `!! false`",
            ),
            (
                "readings |> lookup machines |_, r| \
                 (.machine = if r.flag then r.machine else invalid \"unknown\")"
                    .to_string(),
                "a failure is no key",
            ),
        ] {
            assert_rejects(&s, &src, needle);
        }
        for src in [
            format!("readings |> flat_map |k, r| (.n = {failing} !! 0)"),
            format!("readings |> flat_map |k, r| (.n = {failing} !! missing)"),
            format!("readings |> filter |k, r| not (({failing}) is invalid)"),
        ] {
            assert!(pipe_ty(&s, &src).is_ok(), "{src}");
        }
    }

    // A failing column is reported at the operation that may fail, not at
    // the whole field that carries its result.
    #[test]
    fn a_failing_column_points_at_the_operation_that_may_fail() {
        let s = sample_sources();
        for (src, origin) in [
            (
                "readings |> flat_map |k, r| (.n = 1 + cast[int!, exact] r.temperature)",
                "cast[",
            ),
            (
                "readings |> flat_map |k, r| (.n = if r.flag then 0 else invalid \"flagged\")",
                "invalid",
            ),
            (
                "readings |> map_bags |k, b| (.n = 2 * cast[int!, exact] (bag.sum b.temperature))",
                "cast[",
            ),
        ] {
            let errs = pipe_ty(&s, src).expect_err(src);
            let at = src.find(origin).expect("the origin is in the source");
            assert!(
                errs.iter()
                    .any(|e| e.message.contains("may be invalid") && e.span.start == at),
                "not reported at `{origin}` in `{src}`: {errs:?}"
            );
        }
    }

    #[test]
    fn basic_rejections_name_their_rule() {
        let s = sample_sources();
        for (src, needle) in [
            // Names, with an edit-distance hint for a typo.
            ("ghost", "unknown source `ghost`"),
            ("readngs", "did you mean `readings`?"),
            ("readings |> demot machine", "did you mean `demote`?"),
            // No partial application (ADR 0018): the trailing argument is
            // always the input, so `machine` is read as a source.
            ("promote machine", "unknown source `machine`"),
            // `promote` needs a total, key-eligible column (ADR 0014).
            ("readings |> promote note", "to be total"),
            ("readings |> promote temperature", "key-eligible"),
            (
                "readings |> promote temperature",
                "cast[int, round] r.temperature",
            ),
            ("readings |> promote bogus", "unknown column `bogus`"),
            // `peak` is `real?`: optionality lifts (ADR 0039), the domain
            // rule still rejects.
            (
                "readings |> flat_map |k, r| (.x = r.peak + k.ts)",
                "same type",
            ),
            ("readings |> flat_map |k, r| (.ts = 1)", "key column `ts`"),
            (
                "readings |> map_bags |k, b| (.ts = k.ts, .n = #b)",
                "key column `ts`",
            ),
            // `bag.sum` is a fold at `+`, which folds a numeric domain
            // (ADR 0031, Decision 6).
            (
                "readings |> map_bags |k, b| (.m = bag.sum b.machine)",
                "folds a numeric domain",
            ),
            (
                "readings |> map_bags |k, b| (.m = bag.sum b.temperature, .t = b.temperature)",
                "not a mix",
            ),
            // A descending marker orders a key and is not a value
            // (ADR 0031, Decision 7).
            ("readings |> map_bags |k, b| (.d = desc 1)", "desc"),
            ("readings |> split |k| k.ts", "must be a known boolean"),
            // The predicate sees only the key.
            (
                "readings |> split |k| k.machine == \"m1\"",
                "unknown column `machine`",
            ),
            ("readings |> union", "expects a pair"),
            // A column optional on either side is optional in the union,
            // whichever side comes first: the other side's rows keep their
            // missing values.
            (
                "(readings |> flat_map |k, r| (...r, .note = r.note ?? \"\"), readings) \
                 |> union |> promote note",
                "to be total",
            ),
            (
                "(readings, readings |> flat_map |k, r| (...r, .note = r.note ?? \"\")) \
                 |> union |> promote note",
                "to be total",
            ),
            // A schema mismatch names its first difference.
            (
                "(readings, readings |> demote ts) |> union",
                "`ts` is a key column of the first table but an attribute of the second",
            ),
            (
                "(readings, readings |> flat_map |k, r| (.extra = 1, ...r)) |> union",
                "`extra` is an attribute of the second table only",
            ),
            (
                "(readings |> flat_map |k, r| (.x = r.machine), \
                  readings |> flat_map |k, r| (.x = r.temperature)) |> union",
                "`x` is text in the first table but real in the second",
            ),
            ("readings |> demote bogus", "not a key column `bogus`"),
            (
                "readings |> promote machine |> demote machine machine",
                "more than once",
            ),
            ("readings |> assume { whatever }", "assume"),
            // `rekey` states the target key (ADR 0084).
            ("readings |> rekey", "needs the target key"),
            ("readings |> rekey ts", "nothing moves"),
            ("readings |> rekey bogus", "unknown column `bogus`"),
            ("readings |> rekey ts machine machine", "more than once"),
            (
                "readings |> rekey (ts + 1)",
                "compute it as a column in a `flat_map`",
            ),
            // The derived stage's own rules and diagnostics apply, to
            // both halves of a mixed target.
            ("readings |> rekey ts note", "to be total"),
            ("readings |> rekey note", "to be total"),
        ] {
            assert_rejects(&s, src, needle);
        }
    }

    // ADR 0084, as amended: a mixed target types as its `demote`, then
    // its `promote`.
    #[test]
    fn a_mixed_rekey_is_the_demote_then_the_promote() {
        let s = sample_sources();
        for (mixed, explicit) in [
            (
                "readings |> rekey machine",
                "readings |> demote ts |> promote machine",
            ),
            (
                "readings |> rekey flag machine",
                "readings |> demote ts |> promote flag machine",
            ),
        ] {
            let mixed = table_of(pipe_ty(&s, mixed).expect(mixed));
            let explicit = table_of(pipe_ty(&s, explicit).expect(explicit));
            assert_eq!(mixed, explicit);
        }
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

    // ADR 0082: `filter` keeps the rows and their content, and `()` is the
    // row with only its key.
    #[test]
    fn filter_keeps_rows_and_unit_keeps_the_key() {
        let s = sample_sources();
        let t = table_of(pipe_ty(&s, "readings |> filter |_, r| r.flag").expect("ok"));
        assert!(t.content.columns.iter().any(|c| c.name == "temperature"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
        assert!(t.qualifiers.totality.is_optional("peak"));
        // A column the predicate guards is total on the kept rows.
        let kept =
            table_of(pipe_ty(&s, "readings |> filter |_, r| not (r.peak is missing)").expect("ok"));
        assert!(!kept.qualifiers.totality.is_optional("peak"));
        assert!(kept.qualifiers.totality.is_optional("note"));
        let keys = table_of(pipe_ty(&s, "readings |> flat_map |_, r| ()").expect("ok"));
        assert!(keys.content.columns.is_empty());
        assert!(!keys.content.key.is_empty());
        let distinct = table_of(
            pipe_ty(
                &s,
                "readings |> demote ts |> assume { complete } |> map_bags |_, b| ()",
            )
            .expect("ok"),
        );
        assert!(distinct.content.columns.is_empty());
        assert_eq!(distinct.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn a_filter_predicate_is_a_known_boolean() {
        let s = sample_sources();
        for (src, needle) in [
            (
                "readings |> filter |_, r| r.temperature",
                "a `filter` predicate must be",
            ),
            (
                "readings |> filter |_, r| r.peak > 1.0",
                "`?? true` or `?? false`",
            ),
            ("readings |> filter |r| r.flag", "takes 2 parameter"),
            (
                "readings |> flat_map |_, r| if r.flag then r else ()",
                "use `filter",
            ),
            (
                "readings |> flat_map |_, r| if r.flag then () else ()",
                "keeps every row",
            ),
        ] {
            assert_rejects(&s, src, needle);
        }
    }

    #[test]
    fn map_expands_to_a_bag() {
        let s = sample_sources();
        // A two-row collection expands each input row: cardinality becomes `Bag`.
        let t = table_of(pipe_ty(&s, "readings |> flat_map |k, r| (r, r)").expect("ok"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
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
    fn bind_of_overlapping_inputs_is_a_bag() {
        let s = sample_sources();
        let t = table_of(pipe_ty(&s, "(readings, readings) |> union").expect("ok"));
        assert_eq!(t.qualifiers.cardinality, Cardinality::Bag);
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
                scol("machine", ColumnType::Text, ColumnRole::Key, false),
                scol("vendor", ColumnType::Text, ColumnRole::Attr, false),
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
        // `ts` is a number, but `machines` is keyed by text.
        let errs = pipe_ty(&s, "readings |> lookup machines |k, r| (.machine = k.ts)")
            .expect_err("domain");
        assert!(
            errs[0].message.contains("`text` key field"),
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
                scol("cohort", ColumnType::Text, ColumnRole::Key, false),
                scol("id", ColumnType::Int, ColumnRole::Key, false),
                scol("score", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        let admissions = from_cols(
            "admissions",
            "Admission",
            vec![
                scol("cohort", ColumnType::Text, ColumnRole::Key, false),
                scol("patient_id", ColumnType::Int, ColumnRole::Key, false),
                scol("ward", ColumnType::Text, ColumnRole::Attr, true),
            ],
        );
        let sites = from_cols(
            "sites",
            "Site",
            vec![
                scol("code", ColumnType::Text, ColumnRole::Key, false),
                scol("region", ColumnType::Text, ColumnRole::Attr, false),
            ],
        );
        let homes = from_cols(
            "homes",
            "Home",
            vec![
                scol("id", ColumnType::Int, ColumnRole::Key, false),
                scol("home.code", ColumnType::Text, ColumnRole::Attr, false),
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
    fn an_unlabelled_unit_key_names_its_group() {
        // A table keyed by a unit reference holds it under a group, so the
        // reference itself must be labelled with the group's name.
        let by_home = from_cols(
            "by_home",
            "Home",
            vec![
                scol("home.code", ColumnType::Text, ColumnRole::Key, false),
                scol("n", ColumnType::Int, ColumnRole::Attr, false),
            ],
        );
        let s = record_key_sources().with("by_home", by_home);
        for (src, needle) in [
            (
                "homes |> lookup by_home |_, r| r.home",
                "write `(.home = r.home)`",
            ),
            (
                "homes |> lookup by_home |_, r| { let h = r.home; h }",
                "write `(.home = h)`",
            ),
        ] {
            assert_rejects(&s, src, needle);
        }
        pipe_ty(&s, "homes |> lookup by_home |_, r| (.home = r.home)").expect("labelled");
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
    fn a_key_record_is_aligned_along_the_fields_it_carries() {
        // A statistic at the full `(cohort, id)` key, read back with a
        // record: it is aligned along the labels `.f = k.f` that carry an
        // intact left field (ADR 0066), so a split reading only those
        // fields confines each side, and one reading a computed label does
        // not.
        let s = patient_sources();
        let side = |key: &str, pred: &str| {
            view_side(
                &s,
                &format!(
                    "let stat = patients |> assume {{ complete }} \
                     |> map_bags |k, b| (.total_age = bag.sum b.age); \
                     let (north, _) = patients \
                     |> lookup stat |k, _| {key} \
                     |> split |k| {pred}; \
                     north"
                ),
            )
        };
        let both = "(.cohort = k.cohort, .id = k.id)";
        let north = side(both, "k.cohort == \"north\"");
        assert_eq!(
            north.qualifiers.reach.groups,
            BTreeSet::from([Group::Fields(BTreeSet::from([
                "cohort".to_string(),
                "id".to_string()
            ]))])
        );
        assert_eq!(only_split(&north).1, Touched::Left);
        let computed = "(.cohort = k.cohort, .id = k.id + 0)";
        assert_eq!(
            only_split(&side(computed, "k.cohort == \"north\"")).1,
            Touched::Left
        );
        assert_eq!(only_split(&side(computed, "k.id < 500")).1, Touched::Both);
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
    fn unpivot_and_pivot_rejections_name_their_rule() {
        let (wide, obs, readings) = (wide_source(false), enum_source(), sample_sources());
        for (s, src, needle) in [
            // ADR 0016's list form is gone: the fold is total.
            (
                &wide,
                "wide |> unpivot metric reading (lo, hi)",
                "folds all attribute columns",
            ),
            // Real, bool, and text attributes share no domain.
            (
                &readings,
                "readings |> unpivot metric reading",
                "share one domain",
            ),
            (
                &wide,
                "wide |> unpivot ts reading",
                "would duplicate column `ts`",
            ),
            (&wide, "wide |> unpivot x x", "must differ"),
            (&obs, "obs |> pivot metric metric", "must differ"),
            // `metric` is an attribute: the long form is reachable by
            // composition, so the rejection points at `promote`.
            (&obs, "obs |> pivot metric reading", "promote"),
            (
                &wide,
                "wide |> unpivot metric reading |> flat_map |k, r| (r, r) \
                 |> pivot metric reading",
                "singletons",
            ),
            // `int` is not finite-enumerable.
            (
                &readings,
                "readings |> promote machine |> pivot ts machine",
                "finite-enumerable",
            ),
            (
                &wide,
                "wide |> unpivot metric reading \
                 |> flat_map |_, r| (.reading = r.reading, .extra = 1) \
                 |> pivot metric reading",
                "only attribute",
            ),
        ] {
            assert_rejects(s, src, needle);
        }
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
                scol("tag", ColumnType::Text, ColumnRole::Attr, false),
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
    fn pivot_by_the_whole_key_is_keyless_and_unpivot_inverts_it() {
        // ADR 0067 decision 3: a long table keyed by the name axis alone
        // pivots to one wide row at the empty key, and `unpivot` of that
        // keyless table is keyed by the name column alone.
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
        let wide = table_of(pipe_ty(&s, "long |> pivot metric reading").expect("keyless"));
        assert!(wide.content.key.is_empty());
        assert_eq!(wide.qualifiers.cardinality, Cardinality::Singletons);
        assert_eq!(wide.content.columns.len(), 2);
        let back = table_of(
            pipe_ty(&s, "long |> pivot metric reading |> unpivot metric reading").expect("back"),
        );
        assert_eq!(back.key_names(), ["metric".to_string()].into());
        assert_eq!(back.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn demote_of_the_whole_key_is_a_keyless_bag() {
        // ADR 0067 decisions 2 and 6: the coarsest `demote` rises to a bag at
        // the empty key and clears completeness, so a reducer needs
        // `assume { complete }` after it; the reduced table is one row at
        // most, complete as every `singletons` table is.
        let s = sample_sources();
        let bag = table_of(pipe_ty(&s, "readings |> demote ts").expect("keyless"));
        assert!(bag.content.key.is_empty());
        assert_eq!(bag.qualifiers.cardinality, Cardinality::Bag);
        assert_eq!(bag.qualifiers.completeness, Completeness::Incomplete);
        assert_rejects(
            &s,
            "readings |> demote ts |> map_bags |_, b| (.n = #b)",
            "needs completeness",
        );
        let stat = table_of(
            pipe_ty(
                &s,
                "readings |> demote ts |> assume { complete } \
                 |> map_bags |_, b| (.mean = bag.sum b.temperature / cast[real] #b)",
            )
            .expect("statistic"),
        );
        assert!(stat.content.key.is_empty());
        assert_eq!(stat.qualifiers.cardinality, Cardinality::Singletons);
        assert_eq!(stat.qualifiers.completeness, Completeness::Complete);
    }

    /// `readings` beside two keyless tables: a one-row statistic and a bag.
    fn keyless_sources() -> Sources {
        let s = sample_sources();
        let stat = table_of(
            pipe_ty(
                &s,
                "readings |> demote ts |> assume { complete } \
                 |> map_bags |_, b| (.mean = bag.sum b.temperature / cast[real] #b)",
            )
            .expect("statistic"),
        );
        let bag = table_of(
            pipe_ty(
                &s,
                "machines |> demote machine |> flat_map |_, r| (.other = r.vendor)",
            )
            .expect("bag"),
        );
        s.with("stat", stat).with("vendors", bag)
    }

    #[test]
    fn a_keyless_lookup_takes_the_table_alone() {
        // ADR 0067 decision 4: every left row gets the one row's columns;
        // `lookup` makes them optional, `lookup_total` keeps them total, and
        // a keyless bag raises the bound to `bag`.
        let s = keyless_sources();
        let left = table_of(pipe_ty(&s, "readings |> lookup stat").expect("lookup"));
        assert!(left.qualifiers.totality.is_optional("mean"));
        assert_eq!(left.qualifiers.cardinality, Cardinality::Singletons);
        let total = table_of(pipe_ty(&s, "readings |> lookup_total stat").expect("total"));
        assert!(total.qualifiers.totality.is_total("mean"));
        let bare = table_of(pipe_ty(&s, "lookup_total stat readings").expect("bare"));
        assert!(bare.qualifiers.totality.is_total("mean"));
        let many = table_of(pipe_ty(&s, "readings |> lookup vendors").expect("bag"));
        assert_eq!(many.qualifiers.cardinality, Cardinality::Bag);
    }

    #[test]
    fn lookup_arity_follows_the_right_key() {
        let s = keyless_sources();
        for (src, needle) in [
            (
                "readings |> lookup machines",
                "write `|k, r| (.machine = ...)`",
            ),
            (
                "readings |> lookup_total stat |_, r| (.machine = r.machine)",
                "`stat` has no key",
            ),
        ] {
            assert_rejects(&s, src, needle);
        }
    }

    #[test]
    fn a_reducer_over_a_keyless_store_suggests_a_registry() {
        let batch = TableType::from_store(&Schema {
            store: "batch".to_string(),
            kind: StoreKind::Store,
            unit: "Row".to_string(),
            columns: vec![scol("x", ColumnType::Real, ColumnRole::Attr, false)],
            cardinality: Cardinality::Bag,
            foreign_keys: Vec::new(),
            lateness: Vec::new(),
            span: Span::new(0, 0),
        });
        let s = sample_sources().with("batch", batch);
        let registry = "`batch` is a keyless `store`, so declare it a `registry`";
        for (src, needle) in [
            ("batch |> map_bags |_, b| (.m = bag.sum b.x)", registry),
            (
                "batch |> flat_map |_, r| (.x = r.x) |> map_bags |_, b| (.m = bag.sum b.x)",
                registry,
            ),
            // A keyed source demoted to no key keeps the usual remedy.
            (
                "readings |> demote ts |> map_bags |_, b| (.m = bag.sum b.temperature)",
                "after any `demote`",
            ),
        ] {
            assert_rejects(&s, src, needle);
        }
        let errs = pipe_ty(
            &s,
            "readings |> demote ts |> map_bags |_, b| (.m = bag.sum b.temperature)",
        )
        .expect_err("keyed");
        assert!(errs.iter().all(|e| !e.message.contains("registry")));
    }

    #[test]
    fn a_duplicate_lookup_column_names_its_table_and_cause() {
        let s = sample_sources();
        // `ts` left the key of `per_machine` with no reducer after it.
        let per_machine =
            table_of(pipe_ty(&s, "readings |> promote machine |> demote ts").expect("demoted"));
        let s = s.with("per_machine", per_machine);
        for (src, needle) in [
            (
                "readings |> lookup per_machine |_, r| (.machine = r.machine)",
                "`per_machine` demotes `ts` without reducing its bags",
            ),
            (
                "readings |> lookup per_machine |_, r| (.machine = r.machine)",
                "would duplicate columns `temperature`, `taken_at`",
            ),
            (
                "readings |> flat_map |_, r| (.vendor = r.machine, .machine = r.machine) \
                 |> lookup machines |_, r| (.machine = r.machine)",
                "the lookup into `machines` would duplicate column `vendor`",
            ),
        ] {
            assert_rejects(&s, src, needle);
        }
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
                    scol("slot", ColumnType::Text, ColumnRole::Key, false),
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
                    scol("slot", ColumnType::Text, ColumnRole::Key, false),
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
                 |> filter |k, r| k.sensor == \"internal\" \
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

    /// A fact at a coarser key survives a `promote`, a reducer, and the
    /// `demote` back to it (ADR 0083); these are the ways it does not.
    #[test]
    fn coarse_completeness_rejections_name_their_rule() {
        let s = sample_sources();
        let by_machine = "readings |> promote machine |> demote ts";
        // A bag keyed by machine that nothing claims whole.
        let partial = table_of(
            pipe_ty(
                &s,
                &format!("{by_machine} |> flat_map |_, r| (.temp = r.temperature)"),
            )
            .expect("a bag"),
        );
        let s = s.with("partial", partial);
        for (src, needle) in [
            // Claimed at the finer key only: a whole `(machine, flag)`
            // group may be absent, and the `demote` merges the gap in.
            (
                format!(
                    "{by_machine} |> promote flag |> assume {{ complete }} \
                     |> map_bags |_, b| (.n = #b) |> demote flag \
                     |> map_bags |_, b| (.m = #b)"
                ),
                "needs completeness",
            ),
            // A lookup into a bag nothing claims whole changes how many rows
            // each row becomes, so it clears the coarse fact.
            (
                format!(
                    "{by_machine} |> assume {{ complete }} |> promote flag \
                     |> map_bags |_, b| (.n = #b) \
                     |> lookup partial |k, _| (.machine = k.machine) \
                     |> demote flag |> map_bags |_, b| (.m = #b)"
                ),
                "needs completeness",
            ),
            // A stage with no lemma behind it clears the coarse fact:
            // `union` merges two tables' groups.
            (
                format!(
                    "{by_machine} |> assume {{ complete }} |> promote flag \
                     |> split |k| k.flag |> union \
                     |> demote flag |> map_bags |_, b| (.m = #b)"
                ),
                "needs completeness",
            ),
            // Demoting a column of the recorded key drops the fact.
            (
                format!(
                    "{by_machine} |> assume {{ complete }} |> promote flag \
                     |> map_bags |_, b| (.n = #b) |> demote machine \
                     |> map_bags |_, b| (.m = #b)"
                ),
                "needs completeness",
            ),
        ] {
            assert_rejects(&s, &src, needle);
        }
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
                scol("machine", ColumnType::Text, machine_role, false),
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
                scol("machine", ColumnType::Text, ColumnRole::Key, false),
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
        // ride through `assume`, so the round trip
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
        // `demote ts` is a genuine coarsening: the input is an incomplete bag.
        let bag = table_of(pipe_ty(&s, "readings |> promote machine |> demote ts").expect("ok"));
        assert_eq!(bag.qualifiers.cardinality, Cardinality::Bag);
        assert_eq!(bag.qualifiers.completeness, Completeness::Incomplete);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> promote machine |> demote ts \
                 |> map_bags |k, b| (.temps = b.temperature)",
            )
            .expect("no completeness needed"),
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
                 |> filter |_, r| r.reading > 0.0",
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
                scol("lo", ColumnType::Text, ColumnRole::Attr, false),
                scol("hi", ColumnType::Text, ColumnRole::Attr, false),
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
                scol("lo", ColumnType::Text, ColumnRole::Attr, false),
                scol("hi", ColumnType::Text, ColumnRole::Attr, false),
            ],
        );
        let machines = from_cols(
            "machines",
            "Machine",
            vec![
                scol("machine", ColumnType::Text, ColumnRole::Key, false),
                scol("vendor", ColumnType::Text, ColumnRole::Attr, false),
            ],
        );
        let s = Sources::new()
            .with("wide", wide)
            .with("machines", machines)
            .with_ambient(ambient_with_bag());
        // `lookup` keeps every row (`lookup_exhaustive`); `lookup_total`
        // keeps the facts of the filter the formal model proves, so it
        // does not carry the axis (ADR 0065 decision 4).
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
        assert_eq!(column_names(&t), vec!["temp_max", "temp_mean"]);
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
    fn view_body_rejections_name_their_rule() {
        let s = sample_sources();
        for (src, needle) in [
            (
                "view bad { readings |> split |k| k.ts > 100 }",
                "single table",
            ),
            ("view v { let (a, b) = readings; a }", "destructures a pair"),
            (
                "view v { let (a, a) = readings |> split |k| k.ts > 100; a }",
                "names both sides",
            ),
            // `assert` in a view body is deferred.
            ("view bad { assert true; readings }", "assert"),
        ] {
            let errs = type_view(&s, &view_body(src)).expect_err(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {:?}",
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn a_failed_let_fails_its_readers_silently() {
        // The `let`'s own error is the only one: its readers, direct or
        // through another `let`, are not reported as unknown sources.
        let s = sample_sources();
        for src in [
            "view v { let a = readings |> promote ghost; a }",
            "view v { let a = readings |> promote ghost; let b = a; b |> union }",
            "view v { let (a, b) = readings |> promote ghost; (a, b) |> union }",
        ] {
            let errs = type_view(&s, &view_body(src)).expect_err(src);
            assert_eq!(errs.len(), 1, "{src}: {errs:?}");
        }
    }

    /// Every error's message, followed by its notes' messages.
    fn messages(errs: &[TypeError]) -> Vec<String> {
        errs.iter()
            .flat_map(|e| {
                std::iter::once(e.message.clone()).chain(e.notes.iter().map(|n| n.message.clone()))
            })
            .collect()
    }

    // docs/toolkit/09-mcp.md, "Partway types": a stage error carries the
    // table its stage received and, for completeness, where it was lost;
    // a stage short of a fact still has an output, which the stages after
    // it are checked against.
    #[test]
    fn stage_errors_show_the_table_they_received() {
        let s = sample_sources();
        let by_machine = "readings |> promote machine |> demote ts";
        let partial = table_of(
            pipe_ty(
                &s,
                &format!("{by_machine} |> flat_map |_, r| (.temp = r.temperature)"),
            )
            .expect("a bag"),
        );
        let s = s.with("partial", partial);
        for (src, needle) in [
            (
                "readings |> flat_map |_, r| (.x = r.nope)",
                "`flat_map` receives this table: key (ts: int), columns (",
            ),
            ("readings |> flat_map |_, r| (.x = r.nope)", "note: text?"),
            (
                "readings |> flat_map |_, r| (.x = r.nope)",
                "one row per key",
            ),
            (
                &format!("{by_machine} |> map_bags |_, b| (.n = #b)"),
                "a bag per key, not complete; it stopped being complete at this stage",
            ),
            // Lost a stage earlier than the one that received it.
            (
                &format!(
                    "{by_machine} |> flat_map |_, r| (.t = r.temperature) \
                     |> map_bags |_, b| (.n = #b)"
                ),
                "the table stopped being complete at this stage",
            ),
            (
                "partial |> map_bags |_, b| (.n = #b)",
                "`partial` is not known to be complete at its key",
            ),
            // A stage that lost it by moving key columns out says so.
            (
                "readings |> rekey machine |> map_bags |_, b| (.n = #b)",
                "`rekey` moved `ts` out of the key",
            ),
            (
                &format!(
                    "{by_machine} |> flat_map |_, r| (.t = r.temperature) \
                     |> map_bags |_, b| (.n = #b)"
                ),
                "`demote` moved `ts` out of the key",
            ),
            // An error of a derived stage names the `rekey`'s moves.
            (
                "readings |> rekey note",
                "checked as `demote ts |> promote note`",
            ),
            // The stage after a missing fact is checked too.
            (
                &format!(
                    "{by_machine} |> map_bags |_, b| (.n = #b) |> flat_map |_, r| (.m = r.nope)"
                ),
                "needs completeness",
            ),
            (
                &format!(
                    "{by_machine} |> map_bags |_, b| (.n = #b) |> flat_map |_, r| (.m = r.nope)"
                ),
                "unknown column `nope`",
            ),
            (
                &format!(
                    "{by_machine} |> map_bags |_, b| (.n = #b) |> flat_map |_, r| (.m = r.nope)"
                ),
                "`flat_map` receives this table: key (machine: text), columns (n: int)",
            ),
        ] {
            let errs = pipe_ty(&s, src).expect_err(src);
            let all = messages(&errs);
            assert!(
                all.iter().any(|m| m.contains(needle)),
                "`{needle}` not found for `{src}`: {all:?}"
            );
        }
    }

    #[test]
    fn a_view_keeps_its_stage_types_when_it_fails() {
        use trace::{StageKind, Status};
        let s = sample_sources();
        let body = view_body(
            "view v { let m = readings |> promote machine |> demote ts \
             |> map_bags |_, b| (.n = #b); \
             m |> flat_map |_, r| (.x = r.nope) |> demote machine }",
        );
        let (typed, trace) = trace_view(&s, &body);
        assert!(typed.is_err());
        let stages: Vec<_> = trace
            .stages
            .iter()
            .map(|st| {
                let name = match &st.kind {
                    StageKind::Source(n) | StageKind::Op(n) => n.clone(),
                };
                (name, st.status.clone(), st.output.is_some())
            })
            .collect();
        assert_eq!(
            stages,
            vec![
                ("readings".to_string(), Status::Checked, true),
                ("promote".to_string(), Status::Checked, true),
                ("demote".to_string(), Status::Checked, true),
                (
                    "map_bags".to_string(),
                    Status::Unmet(vec![trace::Fact::Complete]),
                    true
                ),
                ("flat_map".to_string(), Status::Failed, false),
                ("demote".to_string(), Status::NotChecked, false),
            ]
        );
        // The `let` name continues the stages that computed it.
        assert_eq!(trace.stages[4].inputs, vec![3]);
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
    fn let_pair_names_are_local_not_references() {
        let body = view_body("view v { let (a, b) = readings |> split |k| k.ts > 100; a }");
        let refs: Vec<String> = table_references(&body)
            .into_iter()
            .map(|(n, _)| n)
            .collect();
        assert_eq!(refs, vec!["readings".to_string()]);
    }

    // ADR 0018: `data |> op args` and `op args data` are one application, checked
    // identically. The result type carries no source spans, so the two spellings
    // produce an equal `PipeTy` (`docs/toolkit/01-application-checking.md`).

    #[test]
    fn application_equals_pipe() {
        let s = sample_sources();
        for (bare, piped) in [
            ("promote machine readings", "readings |> promote machine"),
            // A lambda that is not the last argument keeps its parentheses.
            (
                "flat_map (|k, r| r) readings",
                "readings |> flat_map |k, r| r",
            ),
            (
                "lookup machines (|_, r| (.machine = r.machine)) readings",
                "readings |> lookup machines |_, r| (.machine = r.machine)",
            ),
            // The pair is the input in both spellings.
            (
                "union (readings, readings)",
                "(readings, readings) |> union",
            ),
        ] {
            assert_eq!(
                pipe_ty(&s, bare),
                pipe_ty(&s, piped),
                "`{bare}` vs `{piped}`"
            );
        }
    }

    #[test]
    fn a_dataframe_join_name_points_at_lookup() {
        let s = sample_sources();
        for (src, needle) in [
            ("readings |> join machines", "use `lookup`"),
            ("readings |> join machines", "`lookup_total`"),
            ("readings |> merge machines", "use `lookup`"),
            ("readings |> left_join machines", "use `lookup`"),
            ("readings |> group_by machine", "use `rekey`"),
            ("readings |> groupby machine", "use `rekey`"),
        ] {
            assert_rejects(&s, src, needle);
        }
    }

    // A stage is a built-in operation; a name the program binds (a `let`,
    // a module, a module's member) is a value, whatever it is called.
    #[test]
    fn a_bound_name_is_not_a_stage() {
        let modules = modules_map(&["series"]);
        let lag = modules["series"].values["lag"].clone();
        let consts = BTreeMap::from([
            ("join".to_string(), lag),
            ("limit".to_string(), crate::consts::ConstValue::Int(5)),
        ]);
        let s = sample_sources().with_consts(consts, modules);
        for (src, needle) in [
            (
                "readings |> join machines",
                "a function the program defines",
            ),
            ("readings |> limit", "a value the program defines"),
            ("readings |> series", "is a module"),
            ("readings |> series.lag", "a member of the module `series`"),
            ("readings |> join machines", "not a table operation"),
        ] {
            assert_rejects(&s, src, needle);
        }
        // Without a binding, the dataframe name still points at the lookups.
        assert_rejects(&s, "readings |> merge machines", "use `lookup`");
    }

    #[test]
    fn application_and_pipe_share_their_diagnostics() {
        let s = sample_sources();
        // The spans differ, but the resolution and message are identical.
        for (bare, piped, needle) in [
            (
                "nope readings",
                "readings |> nope",
                "unsupported operation `nope`",
            ),
            ("flat_map readings", "readings |> flat_map", "lambda"),
        ] {
            let b = pipe_ty(&s, bare).expect_err(bare);
            let p = pipe_ty(&s, piped).expect_err(piped);
            assert_eq!(b[0].message, p[0].message, "`{bare}` vs `{piped}`");
            assert!(b[0].message.contains(needle), "`{needle}` for `{bare}`");
        }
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
        // Demote the point and scan inside the window fiber with no
        // `assume { arranged }`.  The scan also demands completeness
        // (ADR 0037 decision 5), which `assume` states here.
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
                "already applied",
            ),
            (
                "readings |> demote taken_at |> assume { complete } \
                 |> last (temperature + 1.0)",
                "must be a column name",
            ),
            // A sequence point (ADR 0078): each component obeys the point's
            // rules, and the union must reach the row's identity, which the
            // diagnostic names before the claim.
            (
                "readings |> demote taken_at |> assume { complete } \
                 |> last (temperature, note)",
                "orderable domain",
            ),
            (
                "readings |> demote taken_at |> assume { complete } \
                 |> last (temperature, peak)",
                "needs `peak` total",
            ),
            (
                "readings |> demote taken_at |> assume { complete } \
                 |> last (temperature, desc seq)",
                "end the order in the columns that identify the row, here `taken_at`",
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
            col("plant", ColumnType::Text),
            col("sensor", ColumnType::Int),
        ];
        let check = |residual: &[Column]| {
            population_matches(&population, &residual.iter().collect::<Vec<_>>())
        };
        assert!(check(&population));
        assert!(check(&[
            col("sensor.plant", ColumnType::Text),
            col("sensor.sensor", ColumnType::Int),
        ]));
        // Two prefixes are two references, not one.
        assert!(!check(&[
            col("sensor.plant", ColumnType::Text),
            col("probe.sensor", ColumnType::Int),
        ]));
        // Out of order, a different domain, or a column beside the reference.
        assert!(!check(&[
            col("sensor.sensor", ColumnType::Int),
            col("sensor.plant", ColumnType::Text),
        ]));
        assert!(!check(&[
            col("sensor.plant", ColumnType::Text),
            col("sensor.sensor", ColumnType::Text),
        ]));
        assert!(!check(&[
            col("sensor.plant", ColumnType::Text),
            col("sensor.sensor", ColumnType::Int),
            col("channel", ColumnType::Int),
        ]));
        // A prefix that is only a prefix of the name, not a field.
        assert!(!check(&[
            col("sensorx.plant", ColumnType::Text),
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

    /// `fold_by` (ADR 0069) is a reducer: one total value per group, the
    /// reducing shape, at a table operator or at a function, and the key
    /// demoted out of the key is tie-free with no claim.
    #[test]
    fn fold_by_reduces_in_the_keys_order() {
        let s = sample_sources();
        for body in [
            "fold_by (unicode.join \", \") (|r| format \"{}\" r.ts) (|r| r.ts) b",
            "fold_by (unicode.join \", \") (|r| format \"{}\" r.ts) (|r| desc r.ts) b",
            "fold_by (|acc| |x| 0.5 * acc + 0.5 * x) (|r| r.temperature) (|r| r.ts) b",
            "fold_by `:>` (|r| r.temperature) (|r| r.ts) b",
            "fold_by `+` (|r| r.temperature) (|r| r.ts) b",
        ] {
            let t = table_of(
                pipe_ty(
                    &s,
                    &format!(
                        "readings |> promote machine |> demote ts |> assume {{ complete }} \
                         |> map_bags |k, b| (.x = {body})"
                    ),
                )
                .unwrap_or_else(|e| panic!("{body}: {e:?}")),
            );
            assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons, "{body}");
            assert!(t.qualifiers.totality.is_total("x"), "{body}");
        }
    }

    /// `dense` fills only a single `fold` from its identity; a `fold_by`
    /// column is optional on a filled row, at `+` too (ADR 0069 decision 4).
    #[test]
    fn dense_leaves_a_fold_by_column_optional() {
        let s = windowed_sources(true);
        let t = table_of(
            pipe_ty(
                &s,
                "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute) \
                 |> demote taken_at \
                 |> closed \
                 |> map_bags |k, b| (.n = #b, \
                      .total = fold_by `+` (|r| r.temperature) (|r| r.taken_at) b) \
                 |> dense w machines activated",
            )
            .expect("dense over a fold_by column"),
        );
        assert!(t.qualifiers.totality.is_total("n"));
        assert!(t.qualifiers.totality.is_optional("total"));
    }

    #[test]
    fn fold_by_rejections_name_their_rule() {
        let s = sample_sources();
        let fiber = "readings |> promote machine |> demote ts |> assume { complete } \
                     |> map_bags |k, b| ";
        for (body, needle) in [
            // The combiner: curried, two arguments, returning exactly `T`.
            (
                "fold_by (|acc, x| acc + x) (|r| r.temperature) (|r| r.ts) b",
                "takes one pair",
            ),
            (
                "fold_by (|acc| acc) (|r| r.temperature) (|r| r.ts) b",
                "takes two arguments",
            ),
            (
                "fold_by (|acc| |x| 1) (|r| r.temperature) (|r| r.ts) b",
                "must return the type it folds",
            ),
            (
                "fold_by (|acc| |x| acc * x) (|r| r.temperature * meter) (|r| r.ts) b",
                "must return the type it folds",
            ),
            (
                "fold_by (|acc| |x| parse[real!] \"{}\" (format \"{}\" x)) \
                 (|r| r.temperature) (|r| r.ts) b",
                "may produce an invalid value",
            ),
            (
                "fold_by `*` (|r| r.temperature * meter) (|r| r.ts) b",
                "dimensionless",
            ),
            (
                "fold_by (unicode.join \", \") (|r| r.temperature) (|r| r.ts) b",
                "unicode.join",
            ),
            // The values entering the fold are total.
            (
                "fold_by `+` (|r| r.peak) (|r| r.ts) b",
                "may produce a missing value",
            ),
            // The key: orderable, and tie-free.
            (
                "fold_by (unicode.join \", \") (|r| format \"{}\" r.ts) \
                 (|r| format \"{}\" r.ts) b",
                "orderable domain",
            ),
            (
                "fold_by `+` (|r| r.temperature) (|r| r.temperature) b",
                "may have ties",
            ),
            // The named partial applications inherit it (ADR 0080): the
            // value at a maximum that can tie is not determined.
            (
                "bag.last_by (|r| r.ts) (|r| r.temperature) b",
                "may have ties",
            ),
            // A function combiner is `fold_by`'s alone.
            (
                "fold (|acc| |x| acc) (|v| v) b.temperature",
                "an order with `fold_by`",
            ),
            (
                "scan (|acc| |x| acc) (|r| r.temperature) (|r| r.ts) b",
                "backticked combiner",
            ),
        ] {
            assert_rejects(&s, &format!("{fiber}(.x = {body})"), needle);
        }
        // A reducer: completeness is demanded at every combiner.
        assert_rejects(
            &s,
            "readings |> promote machine |> demote ts \
             |> map_bags |k, b| (.x = fold_by `:>` (|r| r.temperature) (|r| r.ts) b)",
            "needs completeness",
        );
    }

    /// `map_ranked` (ADR 0071) is `map`'s window shape over the fiber, one
    /// output per row, and needs no tie discharge: `temperature` is not
    /// graded, yet no `arranged` is claimed.  Over a projection, folded, it
    /// is a reducer.
    #[test]
    fn map_ranked_ranks_ties_with_no_claim() {
        let s = sample_sources();
        let fiber = "readings |> promote machine |> demote ts |> assume { complete } \
                     |> map_bags |k, b| ";
        for body in [
            "map_ranked (|_| 1) (|below| |_| |_| below + 1) (|r| desc r.temperature) b",
            "map_ranked (|r| r.temperature) (|_| |through| |r| through - r.temperature) \
             (|r| r.taken_at) b",
            "map_ranked (|_| 1) (|below| |through| |_| cast[real] (below + 1 + through) / 2.0) \
             (|r| r.temperature) b",
        ] {
            let t = table_of(
                pipe_ty(&s, &format!("{fiber}(.x = {body})"))
                    .unwrap_or_else(|e| panic!("{body}: {e:?}")),
            );
            assert_eq!(t.qualifiers.cardinality, Cardinality::Bag, "{body}");
            assert!(t.qualifiers.totality.is_total("x"), "{body}");
        }
        let t = table_of(
            pipe_ty(
                &s,
                &format!(
                    "{fiber}(.x = fold `<<` (|v| v) (map_ranked (|_| 1) \
                     (|_| |through| |v| if through >= 2 then v else 0.0) (|v| v) b.temperature))"
                ),
            )
            .expect("an order statistic"),
        );
        assert_eq!(t.qualifiers.cardinality, Cardinality::Singletons);
    }

    #[test]
    fn map_ranked_rejections_name_their_rule() {
        let s = sample_sources();
        let fiber = "readings |> promote machine |> demote ts |> assume { complete } \
                     |> map_bags |k, b| ";
        for (body, needle) in [
            // The key: orderable and total, as a scan's.
            (
                "map_ranked (|_| 1) (|b| |_| |_| b) (|r| r.peak) b",
                "may produce a missing value",
            ),
            (
                "map_ranked (|_| 1) (|b| |_| |_| b) (|r| format \"{}\" r.ts) b",
                "orderable domain",
            ),
            // The weight: numeric, total.
            (
                "map_ranked (|r| r.flag) (|b| |_| |_| b) (|r| r.ts) b",
                "numeric domain",
            ),
            (
                "map_ranked (|r| r.peak) (|b| |_| |_| b) (|r| r.ts) b",
                "may produce a missing value",
            ),
            // The mapper: curried, three arguments.
            (
                "map_ranked (|_| 1) (|b, t, r| b) (|r| r.ts) b",
                "takes one tuple",
            ),
            (
                "map_ranked (|_| 1) (|b| |t| b) (|r| r.ts) b",
                "takes three arguments",
            ),
        ] {
            assert_rejects(&s, &format!("{fiber}(.x = {body})"), needle);
        }
        // Every output counts the whole bag: completeness is demanded.
        assert_rejects(
            &s,
            "readings |> promote machine |> demote ts \
             |> map_bags |k, b| (.x = map_ranked (|_| 1) (|b| |_| |_| b) (|r| r.ts) b)",
            "needs completeness",
        );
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

    /// A completeness demand over an open window grid leads with `closed`
    /// exactly when inserting it before the demanding stage would check;
    /// otherwise the hint stays `assume { complete }` and never names a
    /// stage that would then fail.
    #[test]
    fn a_completeness_demand_suggests_closed_only_where_it_checks() {
        let contracted = windowed_sources(true);
        let bare = windowed_sources(false);
        let grid = "readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute)";
        let closed = "insert `closed` before this stage";
        let assume = "after any `demote`";
        for (s, rest, needle) in [
            (
                &contracted,
                "|> demote taken_at |> map_bags |k, b| (.peak = bag.max b.temperature)",
                closed,
            ),
            (&contracted, "|> demote taken_at |> last taken_at", closed),
            // A demand inside the body carries the same remedy.
            (
                &contracted,
                "|> demote taken_at |> map_bags |k, b| \
                 (.run = series.running_max (|r| r.temperature) (|r| r.taken_at) b)",
                closed,
            ),
            // No contract: `closed` would be rejected.
            (
                &bare,
                "|> demote taken_at |> map_bags |k, b| (.peak = bag.max b.temperature)",
                assume,
            ),
            // The watermark grain left the key: `closed` would be rejected.
            (
                &contracted,
                "|> demote taken_at machine_id |> map_bags |k, b| (.peak = bag.max b.temperature)",
                assume,
            ),
            // Closed, then coarsened: closing twice is rejected.
            (
                &contracted,
                "|> demote taken_at |> closed |> demote w \
                 |> map_bags |k, b| (.peak = bag.max b.temperature)",
                assume,
            ),
        ] {
            let src = format!("{grid} {rest}");
            let errs = pipe_ty(s, &src).expect_err(&src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found for `{src}`: {:?}",
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
            if needle == closed {
                let fixed = src.replacen("|> demote taken_at", "|> demote taken_at |> closed", 1);
                pipe_ty(s, &fixed).unwrap_or_else(|e| panic!("`{fixed}` checks: {e:?}"));
            } else {
                assert!(errs.iter().all(|e| !e.message.contains(closed)), "{src}");
            }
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
            // A wall clock has none at all (ADR 0073).
            (
                "readings |> window w clock (15.0 * si.minute) (5.0 * si.minute)",
                "calendar.instant_in",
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
                scol("cohort", ColumnType::Text, ColumnRole::Key, false),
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
    fn a_store_touches_no_split() {
        let s = patient_sources();
        let t = table_of(pipe_ty(&s, "patients").expect("ok"));
        let r = &t.qualifiers.reach;
        assert!(r.splits.is_empty() && r.groups.is_empty());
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
                scol("cohort", ColumnType::Text, ColumnRole::Key, false),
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
                scol("machine_id", ColumnType::Text, ColumnRole::Key, false),
                scol("site", ColumnType::Text, ColumnRole::Key, false),
                scol("alias", ColumnType::Text, ColumnRole::Attr, false),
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
                    ColumnType::Text,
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
                scol("machine_id", ColumnType::Text, ColumnRole::Key, false),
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
                scol("cohort", ColumnType::Text, ColumnRole::Key, false),
                scol("size", ColumnType::Real, ColumnRole::Attr, false),
            ],
        );
        let pals = from_cols(
            "pals",
            "Pal",
            vec![
                scol("cohort", ColumnType::Text, ColumnRole::Key, false),
                scol("id", ColumnType::Int, ColumnRole::Key, false),
                scol("friend", ColumnType::Text, ColumnRole::Attr, false),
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
