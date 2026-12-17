//! `split` and `union`: dividing a table into a pair and joining a pair back.

use mensura_syntax::{Expr, Span};

use crate::expr_check::{Context, Optionality, Ty, TypeError, type_expr};
use crate::model::ColumnType;
use crate::table::{
    Arranged, Cardinality, Completeness, Exhaustive, Functional, Lineage, Qualifiers, Rectangles,
    Reductions, TableType, Windows,
};

use super::{PipeTy, Sources, error, expect_table, lambda_params, split_id};

/// `split |k| pred` (section 6.5, Tier A): route each key to one side of a pair
/// by a predicate over the key. Adds sibling lineage tags; content, cardinality,
/// and completeness are unchanged on both sides. `exhaustive` is destroyed on
/// both sides: the predicate reads the full key, so it can send two variants of
/// the same residual fiber to different sides (`split_not_exhaustive`,
/// ADR 0020 section 2).
pub(super) fn op_split(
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
            ..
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
/// lists them in the first table's order. A column is optional where either
/// input has it optional. Cardinality is `Singletons` iff both inputs are and their lineages
/// are disjoint, else `Bag`; completeness holds iff both inputs are complete;
/// `exhaustive` holds where both inputs carry it (a union of full fibers is
/// full, `bind_exhaustive`); the lineage tag-sets union.
pub(super) fn op_union(
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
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
            totality: a.qualifiers.totality.join(&b.qualifiers.totality),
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
pub(super) fn split_side(table: &TableType, lineage: Lineage) -> TableType {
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
