//! `flat_map`: typing a row lambda's record or collection of records into
//! the output's row schema.

use std::collections::BTreeMap;

use mensura_syntax::{Expr, ExprKind, RecordItem, Span};

use crate::expr_check::{Context, Optionality, Ty, TypeError, peel_block, type_expr};
use crate::model::ColumnType;
use crate::record::{Clash, Elaborated, elaborate, spread_path};
use crate::table::{
    Arranged, Cardinality, Column, Content, Exhaustive, Functional, Qualifiers, Rectangles,
    Reductions, TableType, Totality, Windows,
};

use super::{
    PipeTy, Sources, column_of, error, expect_table, is_group_prefix, lambda_params,
    require_known_bool, te,
};

/// `flat_map |k, r| collection` (section 6.1, Tier A, ADR 0015): the formal row
/// multiset. The body yields a collection of value rows (a bare row keeps,
/// `(a, b)` expands, an `if` branches). The non-key columns are the
/// collection's row schema; the key is preserved; cardinality is the maximum
/// collection size (`1` keeps the input bound, `>= 2` is a `Bag`). No body
/// yields zero rows, since `()` is the empty record (ADR 0082 decision 3), so
/// every key stays present and `exhaustive` carries (`flatMap_exhaustive`,
/// ADR 0020 section 2).
pub(super) fn op_flat_map(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let table = expect_table(input, span)?;
    let (params, body) = lambda_params(args, "flat_map", 2, span)?;
    let ctx = Context::row(&sources.ambient, params[0], params[1], &table);
    let (schema, max) = row_collection(&ctx, body, &table)?;
    let (columns, totality) = schema_to_content(schema);
    let cardinality = if max <= 1 {
        table.qualifiers.cardinality
    } else {
        Cardinality::Bag
    };
    let exhaustive = table.qualifiers.exhaustive;
    Ok(PipeTy::Table(TableType {
        content: Content {
            key: table.content.key,
            columns,
        },
        qualifiers: Qualifiers {
            cardinality,
            totality,
            completeness: table.qualifiers.completeness,
            // Row-wise, so coarse facts survive (ADR 0083,
            // `Mensura.demote_flatMap_fiberCompleteWrt`).
            complete_at: table.qualifiers.complete_at.clone(),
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

/// `filter |k, r| predicate` (ADR 0082 decision 2): keep the rows whose
/// predicate is `true`.  The formal `filter`, a `flatMap` whose body yields
/// the row or nothing, so it is typed as that body would be: content and
/// cardinality carry, a column the predicate guards comes out total (ADR
/// 0059 decision 4), completeness carries (a complete fiber filtered is
/// still the whole of what is kept), and the rectangle does not, since a
/// filter can empty one name of a fiber.  The other facts reset as they
/// do for a `flat_map`.
pub(super) fn op_filter(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let table = expect_table(input, span)?;
    let (params, pred) = lambda_params(args, "filter", 2, span)?;
    let ctx = Context::row(&sources.ambient, params[0], params[1], &table);
    let errs = require_known_bool(&ctx, pred, "a `filter` predicate");
    if !errs.is_empty() {
        return Err(errs);
    }
    // The kept rows are the input's, read where the predicate holds.
    let mut totality = table.qualifiers.totality.clone();
    if params[1] != "_"
        && let Some(kept) = ctx.narrowed(pred, true)
    {
        let row = Expr {
            kind: ExprKind::Name(params[1].to_string()),
            span: pred.span,
        };
        if let Ok(Ty::Record(fields)) = type_expr(&kept, &row) {
            let mut schema = Vec::new();
            flatten_row_fields(String::new(), fields, &mut schema);
            totality = Totality::all_total();
            for c in schema.into_iter().filter(|c| c.opt.may_be_missing()) {
                totality.mark_optional(c.name);
            }
        }
    }
    Ok(PipeTy::Table(TableType {
        content: table.content,
        qualifiers: Qualifiers {
            cardinality: table.qualifiers.cardinality,
            totality,
            completeness: table.qualifiers.completeness,
            // Row-wise, so coarse facts survive (ADR 0083,
            // `Mensura.demote_flatMap_fiberCompleteWrt`).
            complete_at: table.qualifiers.complete_at.clone(),
            exhaustive: Exhaustive::new(),
            functional: Functional::new(),
            arranged: Arranged::Unclaimed,
            windows: Windows::none(),
            rectangles: Rectangles::new(),
            reductions: Reductions::new(),
            contracts: Vec::new(),
            lineage: table.qualifiers.lineage,
            reach: table.qualifiers.reach,
        },
    }))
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
/// shared row schema and the most rows one input row yields.  `(a, b, ...)`
/// expands (n), an `if` branches (the larger), and any other body is a single
/// row (1), `()` included: it is the row with no attributes (ADR 0082).
fn row_collection(
    ctx: &Context,
    body: &Expr,
    input: &TableType,
) -> Result<(RowSchema, usize), Vec<TypeError>> {
    match &body.kind {
        // Read through to the result, with the bindings in scope (ADR 0072).
        ExprKind::Block(_) => {
            let (inner, tail) = peel_block(ctx, body)?;
            row_collection(inner.as_ref().unwrap_or(ctx), tail, input)
        }
        ExprKind::Tuple(items) => {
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
            let schema = schema.expect("a tuple has two or more elements");
            Ok((schema, items.len()))
        }
        ExprKind::If { cond, then, els } => {
            let mut errs = require_known_bool(ctx, cond, "an `if` condition");
            // A forwarded row carries the narrowed fields, so a guarded
            // column comes out total (ADR 0059 decision 4).
            let then_ctx = ctx.narrowed(cond, true);
            let els_ctx = ctx.narrowed(cond, false);
            let then_rc = row_collection(then_ctx.as_ref().unwrap_or(ctx), then, input);
            let els_rc = row_collection(els_ctx.as_ref().unwrap_or(ctx), els, input);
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
            let (Some((then_schema, then_max)), Some((els_schema, els_max))) = (then_rc, els_rc)
            else {
                return Err(errs);
            };
            if !errs.is_empty() {
                return Err(errs);
            }
            if then_schema.is_empty() && els_schema.is_empty() && then_max == 1 && els_max == 1 {
                // The old filter idiom over a key-only table, where the row
                // `r` is `()` itself: it keeps every row (ADR 0082).
                return Err(error(
                    "both branches yield the row with no attributes, so this `if` \
                     keeps every row whatever its condition; to keep only the rows \
                     that meet it, use `filter |k, r| condition`",
                    body.span,
                ));
            }
            if then_schema.is_empty() != els_schema.is_empty() {
                return Err(error(
                    "one branch yields a row with no attributes and the other a row \
                     with some, and a `flat_map` collection's rows must share one \
                     schema: `()` is the row with no attributes, not a dropped row; \
                     to drop rows, use `filter |k, r| condition` before the `flat_map`",
                    body.span,
                ));
            }
            let schema = unify_row_schema(&then_schema, &els_schema, body.span)?;
            Ok((schema, then_max.max(els_max)))
        }
        _ => Ok((single_row_schema(ctx, body, input)?, 1)),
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
        // A binding that names a path spreads as the path (ADR 0072).
        if ctx.follow(value).is_none_or(|p| spread_path(&p).is_none()) {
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
pub(super) fn elaborate_record<'a>(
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
pub(super) fn names_key_column(key: &[Column], name: &str) -> bool {
    key.iter().any(|c| c.name == name) || is_group_prefix(key, name)
}

/// A record entry that sets a key column: its name, its span, and whether
/// it came from a spread (`...k`), whose columns share the spread's span.
pub(super) struct KeyHit {
    pub name: String,
    pub span: Span,
    pub spread: bool,
}

/// The errors for record entries that set key columns, in `what` (a
/// `flat_map` row, a `map_bags` record).  Every row keeps its key, so the
/// fix is to leave the entry out: one error per field, and one per spread
/// however many key columns it carries.  `only_keys`: the record sets
/// nothing else, so leaving them out leaves `()`, the row with only its key
/// (ADR 0082).
pub(super) fn key_column_errors(what: &str, hits: Vec<KeyHit>, only_keys: bool) -> Vec<TypeError> {
    let keep = if only_keys {
        "; to keep only the key, return `()`, the row with no attributes"
    } else {
        ""
    };
    let mut errs = Vec::new();
    let mut spreads: Vec<(Span, Vec<String>)> = Vec::new();
    for hit in hits {
        if hit.spread {
            match spreads.iter_mut().find(|(s, _)| *s == hit.span) {
                Some((_, names)) => names.push(hit.name),
                None => spreads.push((hit.span, vec![hit.name])),
            }
        } else {
            errs.push(te(
                format!(
                    "{what} may not set the key column `{}`: every row keeps its \
                     key, so leave the field out (to change the key, use `demote` \
                     and `promote`){keep}",
                    hit.name
                ),
                hit.span,
            ));
        }
    }
    for (span, names) in spreads {
        let list = names
            .iter()
            .map(|n| format!("`{n}`"))
            .collect::<Vec<_>>()
            .join(", ");
        let noun = if names.len() == 1 {
            "column"
        } else {
            "columns"
        };
        errs.push(te(
            format!(
                "{what} may not set the key {noun} {list}, which this spread \
                 carries: every row keeps its key, so leave the key out{keep}"
            ),
            span,
        ));
    }
    errs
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
        ExprKind::Block(_) => {
            let (inner, tail) = peel_block(ctx, expr)?;
            single_row_schema(inner.as_ref().unwrap_or(ctx), tail, input)
        }
        ExprKind::Record(items) => {
            let fields = elaborate_record(ctx, items)?;
            let mut schema = Vec::new();
            let mut errs = Vec::new();
            let mut hits = Vec::new();
            let total = fields.len();
            for field in fields {
                let (name, span, spread) = match &field {
                    Elaborated::Field(f) => (f.name.name.clone(), f.name.span, false),
                    Elaborated::Spread {
                        name,
                        value: (_, span),
                    } => (name.clone(), *span, true),
                };
                if names_key_column(&input.content.key, &name) {
                    hits.push(KeyHit { name, span, spread });
                    continue;
                }
                let (ty, value_span, value) = match field {
                    Elaborated::Field(f) => match type_expr(ctx, &f.value) {
                        Err(e) => {
                            errs.extend(e);
                            continue;
                        }
                        Ok(ty) => (ty, f.value.span, Some(&f.value)),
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
                    } => (ty, span, None),
                };
                match column_of(&ty) {
                    Some((domain, opt)) => {
                        errs.extend(super::failing_column(ctx, &name, opt, value_span, value));
                        schema.push(RowColumn { name, domain, opt })
                    }
                    None => errs.push(te(
                        format!("field `{name}` is not a single value"),
                        value_span,
                    )),
                }
            }
            let only_keys = hits.len() == total;
            errs.extend(key_column_errors("a `flat_map` row", hits, only_keys));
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
                // A row value carries the same rule as a record literal: it
                // may not set a key column.  Returning the key `k` did, and
                // the key column was then stored twice.
                let keys: Vec<String> = schema
                    .iter()
                    .filter(|c| names_key_column(&input.content.key, &c.name))
                    .map(|c| format!("`{}`", c.name))
                    .collect();
                if !keys.is_empty() {
                    let noun = if keys.len() == 1 { "column" } else { "columns" };
                    return Err(error(
                        format!(
                            "a `flat_map` row may not set the key {noun} {}: every row \
                             keeps its key, so a row is its attributes, as the row \
                             parameter is; to keep only the key, return `()`, the row \
                             with no attributes",
                            keys.join(", ")
                        ),
                        expr.span,
                    ));
                }
                Ok(schema)
            }
            _ => Err(error(
                "a `flat_map` body must yield rows: a record `(.a = ...)`, the value \
                 row `r`, `()` for the key alone, or `(a, b)` to expand; to drop \
                 rows, use `filter`",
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
        let opt = ca.opt.join(cb.opt);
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
        if c.opt.may_be_missing() {
            totality.mark_optional(c.name.clone());
        }
        columns.push(Column {
            name: c.name,
            domain: c.domain,
        });
    }
    (columns, totality)
}
