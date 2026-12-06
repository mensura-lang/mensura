//! `dense`: completing a window grid over a population.

use mensura_syntax::{Expr, ExprKind, Span};

use crate::expr_check::{TypeError, combiner_has_identity};
use crate::model::ColumnType;
use crate::suggest::suffix;
use crate::table::{Cardinality, Column, Completeness};

use crate::refs::table_name;

use super::{PipeTy, Sources, error, expect_table};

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
pub(super) fn op_dense(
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
pub(super) fn population_matches(population: &[Column], residual: &[&Column]) -> bool {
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
