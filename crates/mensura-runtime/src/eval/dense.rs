//! `dense`: completing a window grid over a population.

use std::collections::{BTreeMap, BTreeSet};

use mensura_syntax::{Expr, ExprKind};
use mensura_types::ColumnType;

use crate::temporal;
use crate::value::Value;

use super::fold::identity_of;
use super::{Contracts, EvalError, KeyVal, SourceTable, TableVal, internal, key_of};

/// The first grid slot at or above a bound: the entity's **first full
/// window** (ADR 0038 decision 3).
///
/// The slot that merely *contains* the bound is excluded deliberately, since
/// part of it precedes the entity's history, and a zero filled into it would
/// read as silence where the truth is that the entity did not yet exist.
/// Euclidean division, so a pre-epoch bound aligns the same way.
pub(super) fn first_full_slot(bound: i64, stride: i64) -> i64 {
    let q = bound.div_euclid(stride);
    if q * stride == bound {
        bound
    } else {
        (q + 1) * stride
    }
}

/// The last closed slot: the largest grid multiple satisfying the same
/// predicate `closed` filters on, `slot + size + lateness <= effective`.
pub(super) fn last_closed_slot(effective: i64, size: i64, lateness: i64, stride: i64) -> i64 {
    (effective - size - lateness).div_euclid(stride) * stride
}

/// A stand-in value of a column's domain, for reading an identity off a
/// combiner when no row of that column exists to sample.
///
/// [`identity_of`] asks a value rather than a type, because a dimensioned
/// real is just a real at runtime; over an empty source there is no value to
/// ask, and this is where the column's declared domain steps in.
fn zero_of_domain(ty: &ColumnType) -> Option<Value> {
    match ty {
        ColumnType::Int => Some(Value::Int(0)),
        ColumnType::Real | ColumnType::Quantity(_) => Some(Value::Real(0.0)),
        ColumnType::Bool => Some(Value::Bool(false)),
        _ => None,
    }
}

/// `dense w population bound` (ADR 0038): complete the window grid after the
/// reduction, one row per population entity per closed slot.
///
/// Three inputs and one anti-join.  The grid's step comes from the window
/// fact, its upper bound from the same watermark `closed` read (so the two
/// stages agree by construction rather than by coincidence), and its lower
/// bound per entity from the named column on the named population.  Slots
/// the reduction already produced a row for are left alone; the rest are
/// filled, from the combiner's identity where the column has one and with
/// absence where it does not.
pub(super) fn eval_dense(
    env: &BTreeMap<String, TableVal>,
    contracts: &Contracts,
    mut table: SourceTable,
    args: &[&Expr],
) -> Result<SourceTable, EvalError> {
    let [w_arg, pop_arg, bound_arg] = args else {
        return internal("`dense` expects a window column, a population, and a bound");
    };
    let (ExprKind::Name(w), ExprKind::Name(pop_name), ExprKind::Name(bound)) =
        (&w_arg.kind, &pop_arg.kind, &bound_arg.kind)
    else {
        return internal("`dense` expects column and source names");
    };

    let Some(at) = table.key.iter().position(|c| &c.name == w) else {
        return internal("`dense` on a column the checker did not put in the key");
    };
    let Some(info) = table.windows.get(w).cloned() else {
        return internal("`dense` without the window fact the checker required");
    };
    let Some(origin) = table.origin.clone() else {
        return internal("`dense` on a table with no source the checker required");
    };
    let Some((contract, watermarks)) = contracts
        .get(&origin)
        .and_then(|cs| cs.iter().find(|(c, _)| c.column == info.point))
    else {
        return internal("`dense` without the intake contract the checker required");
    };
    let Some(TableVal::Table(population)) = env.get(pop_name) else {
        return internal(format!("unknown population `{pop_name}`"));
    };

    // The population is keyed like the windowed rows without the window
    // column (the checker's demand), so its key columns line up positionally
    // with the residual key, and the grain columns are found among them.
    let pop_nkeys = population.key_len();
    let Some(bound_at) = population
        .key
        .iter()
        .position(|c| &c.name == bound)
        .or_else(|| {
            population
                .attrs
                .iter()
                .position(|c| &c.name == bound)
                .map(|i| pop_nkeys + i)
        })
    else {
        return internal(format!("`{pop_name}` has no column `{bound}`"));
    };
    // The grain columns are named as the windowed rows name them, which is
    // not how the population names them when it is reached through a unit
    // reference (`sensor.plant` against `plant`, ADR 0049 decision 4), so
    // each is found in the residual key and read at the same position of
    // the population's.
    let residual_names: Vec<&str> = table
        .key
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != at)
        .map(|(_, c)| c.name.as_str())
        .collect();
    let grain_at: Vec<usize> = contract
        .grain
        .iter()
        .filter_map(|g| residual_names.iter().position(|n| n == g))
        .filter(|&i| i < pop_nkeys)
        .collect();
    if grain_at.len() != contract.grain.len() {
        return internal("`dense` without the watermark grain the checker required");
    }

    // The fill, per attribute column: the combiner's identity where the
    // column is a single fold at one that has an identity, absence
    // otherwise.  The checker has already typed the second kind optional, so
    // absence here is the type's own value rather than a widening
    // (ADR 0038 decision 2).
    let nkeys = table.key.len();
    let mut fill: Vec<Value> = Vec::with_capacity(table.attrs.len());
    for (i, c) in table.attrs.iter().enumerate() {
        let Some(op) = table.reductions.get(&c.name) else {
            fill.push(Value::Missing);
            continue;
        };
        let sample = table
            .rows
            .iter()
            .map(|row| &row[nkeys + i])
            .find(|v| **v != Value::Missing)
            .cloned()
            .or_else(|| c.ty.as_ref().and_then(zero_of_domain));
        match sample {
            Some(sample) => fill.push(identity_of(op, &sample)?),
            // Nothing reduced this column anywhere and its domain did not
            // survive to here, so there is no value to write.  Absence is
            // the conservative answer and the checker typed the column
            // optional only when the combiner had no identity, so say so
            // rather than guessing.
            None => {
                return internal(format!(
                    "`dense` cannot fill `{}`: no row of it exists to read its \
                     domain from",
                    c.name
                ));
            }
        }
    }

    // The anti-join, against the whole key.
    let mut present: BTreeSet<Vec<KeyVal>> = BTreeSet::new();
    for row in &table.rows {
        present.insert(row[..nkeys].iter().map(key_of).collect::<Result<_, _>>()?);
    }

    let window_ty = table.key[at].ty.clone();
    let to_grain = |v: &Value| -> Result<i64, EvalError> {
        match v {
            Value::Instant(s) => {
                temporal::instant_to_ms(s).map_err(|message| EvalError { message })
            }
            Value::Int(n) => Ok(*n),
            _ => internal("`dense` on a bound that is not a point"),
        }
    };
    let from_grain = |g: i64| -> Result<Value, EvalError> {
        match window_ty {
            Some(ColumnType::Instant) => temporal::ms_to_instant(g)
                .map(Value::Instant)
                .map_err(|message| EvalError { message }),
            _ => Ok(Value::Int(g)),
        }
    };

    let mut filled = Vec::new();
    for prow in &population.rows {
        let grain: Vec<String> = grain_at.iter().map(|&i| prow[i].grain_key()).collect();
        // No watermark at all (nothing accepted in this grain and no
        // declared floor) means no slot of this entity is closed, so there
        // is nothing to fill.  With a floor, this is exactly the machine
        // that never reported and still gets its silent slots
        // (ADR 0041 decision 3).
        let Some(effective) = watermarks.effective(&grain) else {
            continue;
        };
        let bound_value = &prow[bound_at];
        if *bound_value == Value::Missing {
            return internal(format!("`dense` on a missing `{bound}`"));
        }
        let first = first_full_slot(to_grain(bound_value)?, info.stride);
        let last = last_closed_slot(effective, info.size, contract.bound, info.stride);
        let mut slot = first;
        while slot <= last {
            let start = from_grain(slot)?;
            let mut key: Vec<Value> = Vec::with_capacity(nkeys);
            let mut residual = prow[..pop_nkeys].iter();
            for i in 0..nkeys {
                if i == at {
                    key.push(start.clone());
                } else {
                    match residual.next() {
                        Some(v) => key.push(v.clone()),
                        None => return internal("`dense` population key shorter than the key"),
                    }
                }
            }
            let probe: Vec<KeyVal> = key.iter().map(key_of).collect::<Result<_, _>>()?;
            if !present.contains(&probe) {
                let mut row = key;
                row.extend(fill.iter().cloned());
                filled.push(row);
            }
            slot += info.stride;
        }
    }
    table.rows.extend(filled);
    Ok(table)
}
