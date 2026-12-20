//! `flat_map`: evaluating a row lambda's collection of records into output
//! rows.

use std::collections::BTreeMap;

use mensura_syntax::{Expr, ExprKind, RecordItem, Stmt};
use mensura_types::ColumnType;
use mensura_types::record::{Elaborated, elaborate, spread_path};

use crate::value::Row;

use super::scalar::{bind_block, eval_bool, eval_scalar};
use super::{
    Col, EvalError, NamedRow, RtVal, Scope, SourceTable, col, flatten_rec, internal, lambda_parts,
    row_scope,
};

/// `flat_map |k, r| collection` (ADR 0015): evaluate the body once per input row;
/// each yielded value row becomes one output row under the same key.  A body
/// yields at least one row (ADR 0082).
pub(super) fn eval_flat_map(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let (params, body) = lambda_parts(args, 2)?;
    let schema = flat_map_row_schema(&input, params[0], params[1], body)?;
    let mut rows = Vec::new();
    for row in &input.rows {
        let scope = row_scope(&input, params[0], params[1], row);
        for named in eval_rows(&scope, body)? {
            if named.len() != schema.len()
                || named.iter().zip(&schema).any(|((n, _), c)| *n != c.name)
            {
                return internal("`flat_map` rows with differing schemas");
            }
            let mut out: Row = row[..input.key_len()].to_vec();
            out.extend(named.into_iter().map(|(_, v)| v));
            rows.push(out);
        }
    }
    Ok(SourceTable {
        key: input.key,
        attrs: schema,
        rows,
        // The body computes a fresh row, so a window's point is gone and
        // the grid with it; the checker resets the same facts here.
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

/// `filter |k, r| predicate` (ADR 0082): keep the rows whose predicate is
/// `true`, unchanged.  The checker resets the facts a `flat_map` resets, and
/// so does this.
pub(super) fn eval_filter(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let (params, pred) = lambda_parts(args, 2)?;
    let mut rows = Vec::new();
    for row in &input.rows {
        let scope = row_scope(&input, params[0], params[1], row);
        if eval_bool(&scope, pred)? {
            rows.push(row.clone());
        }
    }
    Ok(SourceTable {
        key: input.key,
        attrs: input.attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

/// The output columns of a `flat_map` body, derived statically so they are known
/// even when the input holds no rows.  Mirrors the checker's
/// `row_collection` on names; domains are carried where a field copies a
/// column, and dropped (`None`) where it computes.
fn flat_map_row_schema(
    input: &SourceTable,
    kname: &str,
    rname: &str,
    body: &Expr,
) -> Result<Vec<Col>, EvalError> {
    match &body.kind {
        ExprKind::Block(_) => flat_map_row_schema(input, kname, rname, block_result(body)?),
        ExprKind::Tuple(items) => {
            let mut schema: Option<Vec<Col>> = None;
            for item in items {
                let s = flat_map_single_row(input, kname, rname, item)?;
                schema = Some(match schema {
                    None => s,
                    Some(prev) => unify_cols(prev, s)?,
                });
            }
            match schema {
                Some(schema) => Ok(schema),
                None => internal("a tuple with no elements"),
            }
        }
        ExprKind::If { then, els, .. } => {
            let a = flat_map_row_schema(input, kname, rname, then)?;
            let b = flat_map_row_schema(input, kname, rname, els)?;
            unify_cols(a, b)
        }
        _ => flat_map_single_row(input, kname, rname, body),
    }
}

fn flat_map_single_row(
    input: &SourceTable,
    kname: &str,
    rname: &str,
    expr: &Expr,
) -> Result<Vec<Col>, EvalError> {
    match &expr.kind {
        ExprKind::Block(_) => flat_map_single_row(input, kname, rname, block_result(expr)?),
        ExprKind::Record(items) => {
            let roots = [(kname, &input.key[..]), (rname, &input.attrs[..])];
            Ok(static_record(items, &roots)?
                .into_iter()
                .flat_map(|f| match f {
                    Elaborated::Field(f) => vec![col(
                        f.name.name.clone(),
                        static_domain(input, kname, rname, &f.value),
                    )],
                    Elaborated::Spread { value, .. } => value,
                })
                .collect())
        }
        // A whole-row body: the checker reads the row record's fields off a
        // sorted map, so the output columns are alphabetical.
        ExprKind::Name(n) if n == rname => Ok(sorted_cols(&input.attrs)),
        ExprKind::Name(n) if n == kname => Ok(sorted_cols(&input.key)),
        ExprKind::If { then, els, .. } => {
            let a = flat_map_single_row(input, kname, rname, then)?;
            let b = flat_map_single_row(input, kname, rname, els)?;
            unify_cols(a, b)
        }
        _ => internal("a `flat_map` row form the checker should have rejected"),
    }
}

/// The result expression of a block, through nested blocks (ADR 0072): what
/// a stage reads for its output columns, which the bindings do not change.
pub(super) fn block_result(expr: &Expr) -> Result<&Expr, EvalError> {
    let mut e = expr;
    while let ExprKind::Block(block) = &e.kind {
        let Some(Stmt::Expr(tail)) = block.stmts.last() else {
            return internal("a block with no result (the checker rejects this)");
        };
        e = tail;
    }
    Ok(e)
}

/// Elaborate a record body without a row (ADR 0043), for the output
/// columns of a stage that may see no input.  A spread operand is a path
/// into one of the `roots` (the lambda parameters and the columns they
/// bind), so its fields are the matching columns, grouped by top-level
/// field in map order: the same order the checker reads off the record
/// type, and the one [`eval_record`] meets at run time.
pub(super) fn static_record<'a>(
    items: &'a [RecordItem],
    roots: &[(&str, &[Col])],
) -> Result<Vec<Elaborated<'a, Vec<Col>>>, EvalError> {
    let mut spreads = Vec::new();
    for item in items {
        let RecordItem::Spread { value, .. } = item else {
            continue;
        };
        let Some((root, steps)) = spread_path(value) else {
            return internal("a spread of a non-path (the checker rejects this)");
        };
        let Some((_, cols)) = roots.iter().find(|(n, _)| *n == root && *n != "_") else {
            return internal(format!("a spread of an unbound name `{root}`"));
        };
        let prefix: String = steps.iter().map(|s| format!("{s}.")).collect();
        let mut groups: BTreeMap<String, Vec<Col>> = BTreeMap::new();
        for c in cols.iter() {
            if let Some(rel) = c.name.strip_prefix(&prefix) {
                let top = rel.split('.').next().unwrap_or(rel);
                groups
                    .entry(top.to_string())
                    .or_default()
                    .push(col(rel, c.ty.clone()));
            }
        }
        for g in groups.values_mut() {
            g.sort_by(|a, b| a.name.cmp(&b.name));
        }
        spreads.push(groups.into_iter().collect());
    }
    match elaborate(items, spreads) {
        Ok(fields) => Ok(fields),
        Err(_) => internal("a record field collision (the checker rejects this)"),
    }
}

/// Evaluate a record body to its named leaves in output order (ADR 0043):
/// each spread operand is evaluated to its record, the fields are
/// elaborated, and a unit-reference group forwarded by a spread flattens
/// back to its dotted columns.  A leaf is a single value in a row body and
/// a value or a bag in a `map_bags` body.
pub(super) fn eval_record(
    scope: &Scope,
    items: &[RecordItem],
) -> Result<Vec<(String, RtVal)>, EvalError> {
    let mut spreads = Vec::new();
    for item in items {
        if let RecordItem::Spread { value, .. } = item {
            match eval_scalar(scope, value)? {
                RtVal::Rec(fields) => spreads.push(fields.into_iter().collect()),
                _ => return internal("a spread of a non-record (the checker rejects this)"),
            }
        }
    }
    let fields = match elaborate(items, spreads) {
        Ok(fields) => fields,
        Err(_) => return internal("a record field collision (the checker rejects this)"),
    };
    let mut out = Vec::new();
    for field in fields {
        match field {
            Elaborated::Field(f) => out.push((f.name.name.clone(), eval_scalar(scope, &f.value)?)),
            Elaborated::Spread { name, value } => flatten_leaves(name, value, &mut out),
        }
    }
    Ok(out)
}

/// Flatten a nested record into its dotted leaves, in map order.
fn flatten_leaves(name: String, v: RtVal, out: &mut Vec<(String, RtVal)>) {
    match v {
        RtVal::Rec(sub) => {
            for (field, v) in sub {
                flatten_leaves(format!("{name}.{field}"), v, out);
            }
        }
        leaf => out.push((name, leaf)),
    }
}

fn sorted_cols(cols: &[Col]) -> Vec<Col> {
    let mut out: Vec<Col> = cols.to_vec();
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

/// Unify two column lists: the names must agree, in any order (the checker
/// enforced it, ADR 0043 decision 4); the result is in `a`'s order, and a
/// domain survives only where both sides agree on it.
pub(super) fn unify_cols(a: Vec<Col>, b: Vec<Col>) -> Result<Vec<Col>, EvalError> {
    if a.len() != b.len() {
        return internal("tables or rows with differing schemas");
    }
    let mut out = Vec::with_capacity(a.len());
    for x in a {
        let Some(y) = b.iter().find(|y| y.name == x.name) else {
            return internal("tables or rows with differing schemas");
        };
        let ty = if x.ty == y.ty { x.ty } else { None };
        out.push(Col { name: x.name, ty });
    }
    Ok(out)
}

/// The statically known domain of a scalar expression: a copied column keeps
/// its domain, a literal has its own, and anything computed is `None` (only
/// a later `pivot` would care).
fn static_domain(input: &SourceTable, kname: &str, rname: &str, expr: &Expr) -> Option<ColumnType> {
    match &expr.kind {
        ExprKind::Int(_) => Some(ColumnType::Int),
        ExprKind::Float(_) => Some(ColumnType::Real),
        ExprKind::Str(_) => Some(ColumnType::Text),
        ExprKind::Bool(_) => Some(ColumnType::Bool),
        ExprKind::Member(base, field) => match &base.kind {
            ExprKind::Name(n) if n == rname => input
                .attrs
                .iter()
                .find(|c| c.name == field.name)
                .and_then(|c| c.ty.clone()),
            ExprKind::Name(n) if n == kname => input
                .key
                .iter()
                .find(|c| c.name == field.name)
                .and_then(|c| c.ty.clone()),
            _ => None,
        },
        ExprKind::If { then, els, .. } => {
            let a = static_domain(input, kname, rname, then);
            let b = static_domain(input, kname, rname, els);
            if a == b { a } else { None }
        }
        _ => None,
    }
}

/// Evaluate a `flat_map` body as a collection of value rows (ADR 0015): `( )` is
/// empty, `(a, b)` expands, an `if` filters or branches, and any other body
/// is a single row.
fn eval_rows(scope: &Scope, body: &Expr) -> Result<Vec<NamedRow>, EvalError> {
    match &body.kind {
        ExprKind::Block(_) => {
            let (inner, tail) = bind_block(scope, body)?;
            eval_rows(&inner, tail)
        }
        ExprKind::Tuple(items) => {
            let mut rows = Vec::with_capacity(items.len());
            for item in items {
                rows.push(eval_row(scope, item)?);
            }
            Ok(rows)
        }
        ExprKind::If { cond, then, els } => {
            if eval_bool(scope, cond)? {
                eval_rows(scope, then)
            } else {
                eval_rows(scope, els)
            }
        }
        _ => Ok(vec![eval_row(scope, body)?]),
    }
}

/// Evaluate one value row: a record literal or a record value (for example
/// the row parameter `r`), in canonical order either way (ADR 0043
/// decision 4).
fn eval_row(scope: &Scope, expr: &Expr) -> Result<NamedRow, EvalError> {
    match &expr.kind {
        ExprKind::Block(_) => {
            let (inner, tail) = bind_block(scope, expr)?;
            eval_row(&inner, tail)
        }
        ExprKind::Record(items) => {
            let mut row = Vec::new();
            for (name, v) in eval_record(scope, items)? {
                match v {
                    RtVal::V(v) => row.push((name, v)),
                    _ => return internal("a `flat_map` row field is not a single value"),
                }
            }
            Ok(row)
        }
        _ => match eval_scalar(scope, expr)? {
            RtVal::Rec(fields) => {
                // A unit-reference group forwarded whole flattens back to
                // its dotted columns (ADR 0032).
                let mut row = Vec::new();
                flatten_rec("", fields, &mut row)?;
                Ok(row)
            }
            _ => internal("a `flat_map` body row is not a record"),
        },
    }
}
