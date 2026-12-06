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
    Left,
    Inner,
}

/// `lookup` / `lookup_total right |k, r| (.f = ...)` (section 6.4): join a fixed
/// right table by a key computed over the left row.  The right table has a
/// single key column; each of its rows at the key matches, so a bag right
/// table yields one output row per match.
pub(super) fn eval_join(
    env: &BTreeMap<String, TableVal>,
    input: SourceTable,
    args: &[&Expr],
    kind: JoinKind,
) -> Result<SourceTable, EvalError> {
    let [right_arg, key_arg] = args else {
        return internal("a join expects a right table and a key lambda");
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
    let (params, key_body) = lambda_parts(&[key_arg], 2)?;
    let mut rows = Vec::new();
    for row in &input.rows {
        let scope = row_scope(&input, params[0], params[1], row);
        let RtVal::Rec(record) = eval_key(&scope, key_body)? else {
            return internal("a join key is not a record");
        };
        let key = right
            .key
            .iter()
            .map(|c| match field_at(&record, &c.name) {
                Some(v) => key_of(v),
                None => internal(format!("the join key has no field `{}`", c.name)),
            })
            .collect::<Result<Vec<_>, _>>()?;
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
            (None, JoinKind::Inner) => {}
        }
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
