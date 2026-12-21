//! `map_bags`: reducing each bag of a table to one record.

use mensura_syntax::{Expr, ExprKind, RecordItem, Span};

use crate::expr_check::{
    Context, Ty, TypeError, completeness_remedy, field_reduction, peel_block, type_expr,
};
use crate::record::Elaborated;
use crate::table::{
    Arranged, Cardinality, Column, Completeness, Content, Functional, Qualifiers, Rectangles,
    Reductions, TableType, Totality,
};

use super::rows::{KeyHit, elaborate_record, key_column_errors, names_key_column};
use super::{PipeTy, Sources, column_of, error, expect_table, failing_column, lambda_params, te};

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
pub(super) fn op_map_bags(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let table = expect_table(input, span)?;
    let (params, body) = lambda_params(args, "map_bags", 2, span)?;
    let keyless_store = sources.keyless_store(&table);
    let mut ctx = Context::bag(&sources.ambient, params[0], params[1], &table);
    ctx.mark_keyless_store(keyless_store.clone());
    // A block body is read through to its result (ADR 0072).
    let (inner, body) = peel_block(&ctx, body)?;
    let ctx = inner.unwrap_or(ctx);
    let (columns, totality, cardinality, reductions) =
        bag_record_content(&ctx, body, &table.content.key)?;
    if cardinality == Cardinality::Singletons
        && table.qualifiers.cardinality == Cardinality::Bag
        && table.qualifiers.completeness != Completeness::Complete
    {
        return Err(error(
            format!(
                "a reducing `map_bags` needs completeness over the current key \
                 (a fold over a partial bag is silently wrong); {}",
                completeness_remedy(keyless_store.as_deref())
            ),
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
            // Both shapes run over whole groups and emit nothing for an
            // absent one, so a fact at a coarser key survives (ADR 0083,
            // `Mensura.demote_fiberMap_fiberCompleteWrt`).
            complete_at: table.qualifiers.complete_at,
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
    // `()` has no fields: one row per present key, the distinct keys
    // (ADR 0082 decision 1), an aggregate like any other.
    let fields = elaborate_record(ctx, items)?;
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
    let mut hits = Vec::new();
    for field in fields {
        let (name, span, spread) = match &field {
            Elaborated::Field(f) => (f.name.name.clone(), f.name.span, false),
            Elaborated::Spread {
                name,
                value: (_, span),
            } => (name.clone(), *span, true),
        };
        // The key is preserved, so the record may not set it: without this
        // an explicit `.machine = k.machine` (or a `...k`) duplicated the
        // key column.
        if names_key_column(key, &name) {
            hits.push(KeyHit { name, span, spread });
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
    errs.extend(key_column_errors("a `map_bags` record", hits, false));
    let mut columns = Vec::new();
    let mut totality = Totality::all_total();
    let mut reductions = Reductions::new();
    let mut saw_aggregate = false;
    let mut saw_window = false;
    for (name, ty, span, value) in leaves {
        match ty {
            Ty::Bag { domain, opt } => {
                saw_window = true;
                errs.extend(failing_column(ctx, &name, opt, span, value));
                if opt.may_be_missing() {
                    totality.mark_optional(name.clone());
                }
                columns.push(Column { name, domain });
            }
            ty => match column_of(&ty) {
                Some((domain, opt)) => {
                    saw_aggregate = true;
                    errs.extend(failing_column(ctx, &name, opt, span, value));
                    if opt.may_be_missing() {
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
                None if matches!(ty, Ty::Lex(_)) => errs.push(te(
                    format!(
                        "field `{name}` is an order key `( ... )`, which orders \
                         a scan or `last` and is never stored; store each \
                         component as its own field"
                    ),
                    span,
                )),
                None => errs.push(te(
                    format!(
                        "field `{name}` is not a value or a bag{}",
                        value
                            .map(crate::expr_check::under_applied_hint)
                            .unwrap_or_default()
                    ),
                    span,
                )),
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
/// becomes its dotted columns, in map order as `rows::flatten_row_fields` does.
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
