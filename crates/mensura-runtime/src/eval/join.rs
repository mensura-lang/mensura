//! `lookup` and `lookup_total`: joining a table on a key it computes.

use std::collections::BTreeMap;

use mensura_syntax::{Expr, ExprKind, RecordItem};
use mensura_types::record::{Elaborated, elaborate};

use crate::value::Value;

use super::scalar::eval_scalar;
use super::{
    EvalError, KeyVal, RtVal, Scope, SourceTable, TableVal, internal, key_of, lambda_parts,
    row_scope,
};

#[derive(Clone, Copy)]
pub(super) enum JoinKind {
    /// `lookup`: an unmatched row is kept with the added columns missing.
    Left,
    /// `lookup_total`: an unmatched row fails the view (ADR 0065).
    Total,
}

/// `lookup` / `lookup_total right |k, r| (.f = ...)` (section 6.4): join a fixed
/// right table by a key computed over the left row.  Each right row at the
/// key matches, so a bag right table yields one output row per match.
pub(super) fn eval_join(
    env: &BTreeMap<String, TableVal>,
    input: SourceTable,
    args: &[&Expr],
    kind: JoinKind,
) -> Result<SourceTable, EvalError> {
    // A keyless right table takes no key lambda (ADR 0067 decision 4).
    let (right_arg, key_arg) = match args {
        [right] => (right, None),
        [right, key] => (right, Some(key)),
        _ => return internal("a join expects a right table and an optional key lambda"),
    };
    let ExprKind::Name(right_name) = &right_arg.kind else {
        return internal("a join's right side must be a source name");
    };
    let Some(TableVal::Table(right)) = env.get(right_name) else {
        return internal(format!("unknown join target `{right_name}`"));
    };
    // A bag right table holds several rows at a key; each one matches.
    let width = right.key_len();
    let mut by_key: BTreeMap<Vec<KeyVal>, Vec<&[Value]>> = BTreeMap::new();
    for row in &right.rows {
        let key = row[..width].iter().map(key_of).collect::<Result<_, _>>()?;
        by_key.entry(key).or_default().push(&row[width..]);
    }

    // The key is a record of the right key's fields (ADR 0051), read back
    // in the right key's column order.
    // With no lambda every row computes the empty key, the keyless table's
    // one fiber.
    let lambda = key_arg.map(|k| lambda_parts(&[k], 2)).transpose()?;
    let mut rows = Vec::new();
    // For `lookup_total`: the first key that found nothing, and how many
    // rows found nothing.
    let mut unmatched: Option<Vec<(String, String)>> = None;
    let mut unmatched_rows = 0usize;
    for row in &input.rows {
        let values = match &lambda {
            None => Vec::new(),
            Some((params, key_body)) => {
                let scope = row_scope(&input, params[0], params[1], row);
                let RtVal::Rec(record) = eval_key(&scope, key_body)? else {
                    return internal("a join key is not a record");
                };
                right
                    .key
                    .iter()
                    .map(|c| match field_at(&record, &c.name) {
                        Some(v) => Ok(v.clone()),
                        None => internal(format!("the join key has no field `{}`", c.name)),
                    })
                    .collect::<Result<Vec<_>, _>>()?
            }
        };
        let key = values.iter().map(key_of).collect::<Result<Vec<_>, _>>()?;
        match (by_key.get(&key), kind) {
            (Some(matches), _) => {
                for right_vals in matches {
                    let mut out = row.clone();
                    out.extend(right_vals.iter().cloned());
                    rows.push(out);
                }
            }
            (None, JoinKind::Left) => {
                let mut out = row.clone();
                out.extend(std::iter::repeat_n(Value::Missing, right.attrs.len()));
                rows.push(out);
            }
            (None, JoinKind::Total) => {
                unmatched_rows += 1;
                unmatched.get_or_insert_with(|| {
                    right
                        .key
                        .iter()
                        .zip(&values)
                        .map(|(c, v)| (c.name.clone(), v.grain_key()))
                        .collect()
                });
            }
        }
    }
    if let Some(key) = unmatched {
        // No single output carries the failure: a later stage may coarsen
        // the key or filter the row, so the view's output is dropped.
        let key: Vec<String> = key.iter().map(|(c, v)| format!("{c} = {v}")).collect();
        let others = match unmatched_rows - 1 {
            0 => String::new(),
            1 => " (and 1 more row)".to_string(),
            n => format!(" (and {n} more rows)"),
        };
        if lambda.is_none() {
            // The keyless table has no row (ADR 0067 decision 7).
            return Err(EvalError {
                message: format!(
                    "`lookup_total` found no row of `{right_name}`, which is empty; \
                     check which rows `{right_name}` is computed from; only if it \
                     may be empty, use `lookup` and handle the missing columns"
                ),
                drops_output: true,
            });
        }
        return Err(EvalError {
            message: format!(
                "`lookup_total` found no row of `{right_name}` at ({}){others}; \
                 check which rows `{right_name}` is computed from and how the \
                 key is built; only if these rows are meant to find nothing, \
                 use `lookup` and handle the missing columns",
                key.join(", ")
            ),
            drops_output: true,
        });
    }
    let mut attrs = input.attrs;
    attrs.extend(right.attrs.iter().cloned());
    Ok(SourceTable {
        key: input.key,
        attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

/// Evaluate a lookup key: a record literal field by field (nested literals
/// included, spreads by their dotted leaves), anything else as a value.
fn eval_key(scope: &Scope, expr: &Expr) -> Result<RtVal, EvalError> {
    if let ExprKind::Block(_) = &expr.kind {
        let (inner, tail) = super::scalar::bind_block(scope, expr)?;
        return eval_key(&inner, tail);
    }
    let ExprKind::Record(items) = &expr.kind else {
        return eval_scalar(scope, expr);
    };
    let mut spreads = Vec::new();
    for item in items {
        if let RecordItem::Spread { value, .. } = item {
            match eval_scalar(scope, value)? {
                RtVal::Rec(fields) => spreads.push(fields.into_iter().collect()),
                _ => return internal("a spread of a non-record (the checker rejects this)"),
            }
        }
    }
    let Ok(fields) = elaborate(items, spreads) else {
        return internal("a record field collision (the checker rejects this)");
    };
    let mut out = BTreeMap::new();
    for field in fields {
        match field {
            Elaborated::Field(f) => {
                out.insert(f.name.name.clone(), eval_key(scope, &f.value)?);
            }
            Elaborated::Spread { name, value } => {
                out.insert(name, value);
            }
        }
    }
    Ok(RtVal::Rec(out))
}

/// The value at a dotted path of a nested record (`sensor.plant`).
fn field_at<'a>(record: &'a BTreeMap<String, RtVal>, path: &str) -> Option<&'a Value> {
    match path.split_once('.') {
        None => match record.get(path)? {
            RtVal::V(v) => Some(v),
            _ => None,
        },
        Some((head, rest)) => match record.get(head)? {
            RtVal::Rec(sub) => field_at(sub, rest),
            _ => None,
        },
    }
}
