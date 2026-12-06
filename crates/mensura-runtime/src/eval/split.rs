//! `split` and `union`: dividing a table into a pair and joining a pair back.

use std::collections::BTreeMap;

use mensura_syntax::Expr;

use super::rows::unify_cols;
use super::scalar::eval_bool;
use super::{EvalError, Scope, SourceTable, TableVal, internal, lambda_parts, record};

/// `split |k| pred` (section 6.5): route each row by a predicate over its
/// key.  `true` goes left, `false` right; both sides keep the schema.
pub(super) fn eval_split(input: SourceTable, args: &[&Expr]) -> Result<TableVal, EvalError> {
    let (params, body) = lambda_parts(args, 1)?;
    let nkeys = input.key_len();
    let mut left_rows = Vec::new();
    let mut right_rows = Vec::new();
    for row in &input.rows {
        let mut scope = Scope::new();
        if params[0] != "_" {
            scope.insert(params[0].to_string(), record(&input.key, &row[..nkeys]));
        }
        if eval_bool(&scope, body)? {
            left_rows.push(row.clone());
        } else {
            right_rows.push(row.clone());
        }
    }
    let left = SourceTable {
        key: input.key.clone(),
        attrs: input.attrs.clone(),
        rows: left_rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    };
    let right = SourceTable {
        key: input.key,
        attrs: input.attrs,
        rows: right_rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    };
    Ok(TableVal::Pair(left, right))
}

/// `union` (section 6.5): the union of a pair of tables of the same schema,
/// left side first.
pub(super) fn eval_bind(input: TableVal) -> Result<SourceTable, EvalError> {
    let TableVal::Pair(a, b) = input else {
        return internal("`union` expects a pair of tables");
    };
    // The two sides may list the same columns in different orders (ADR 0043
    // decision 4): the result takes `a`'s, and `b`'s rows follow it.
    let key = unify_cols(a.key, b.key.clone())?;
    let attrs = unify_cols(a.attrs, b.attrs.clone())?;
    let mut rows = a.rows;
    rows.extend(b.rows_in_order(&key, &attrs)?);
    Ok(SourceTable {
        key,
        attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}
