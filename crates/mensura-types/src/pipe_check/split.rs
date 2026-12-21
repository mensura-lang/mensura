//! `split` and `union`: dividing a table into a pair and joining a pair back.

use mensura_syntax::{Expr, Span};

use crate::expr_check::{Context, Optionality, Ty, TypeError, domain_name, type_expr};
use crate::model::ColumnType;
use crate::table::{
    Arranged, Cardinality, Completeness, Content, Exhaustive, Functional, Lineage, Qualifiers,
    Rectangles, Reductions, TableType, Windows,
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
            format!(
                "`union` requires both tables to have the same schema: {}",
                first_difference(&a.content, &b.content)
            ),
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
            complete_at: Default::default(),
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

/// The first way two contents differ, key columns first, then attributes,
/// each by name: a column on one side only, a column that is a key on one
/// side and an attribute on the other, or a column whose domain differs.
fn first_difference(a: &Content, b: &Content) -> String {
    let find = |c: &Content, name: &str| -> Option<(bool, ColumnType)> {
        c.key
            .iter()
            .map(|col| (true, col))
            .chain(c.columns.iter().map(|col| (false, col)))
            .find(|(_, col)| col.name == name)
            .map(|(is_key, col)| (is_key, col.domain.clone()))
    };
    let mut names: Vec<(bool, &str)> = Vec::new();
    for c in [a, b] {
        names.extend(c.key.iter().map(|col| (false, col.name.as_str())));
        names.extend(c.columns.iter().map(|col| (true, col.name.as_str())));
    }
    names.sort();
    names.dedup();
    let role = |is_key: bool| {
        if is_key {
            "a key column"
        } else {
            "an attribute"
        }
    };
    for (_, name) in names {
        match (find(a, name), find(b, name)) {
            (Some((ka, _)), None) => {
                return format!("`{name}` is {} of the first table only", role(ka));
            }
            (None, Some((kb, _))) => {
                return format!("`{name}` is {} of the second table only", role(kb));
            }
            (Some((ka, _)), Some((kb, _))) if ka != kb => {
                return format!(
                    "`{name}` is {} of the first table but {} of the second",
                    role(ka),
                    role(kb)
                );
            }
            (Some((_, da)), Some((_, db))) if da != db => {
                return format!(
                    "`{name}` is {} in the first table but {} in the second",
                    domain_name(&da),
                    domain_name(&db)
                );
            }
            _ => {}
        }
    }
    "their columns differ".to_string()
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
            complete_at: Default::default(),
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
