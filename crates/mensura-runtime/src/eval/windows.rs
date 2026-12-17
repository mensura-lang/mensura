//! The window operations: `window`, `last`, and `closed`.

use std::collections::BTreeMap;

use mensura_syntax::{Expr, ExprKind};
use mensura_types::ColumnType;

use crate::temporal;
use crate::value::{Row, Value};

use super::fold::{OrderKey, compare_keys};
use super::scalar::eval_scalar;
use super::{
    Contracts, EvalError, KeyVal, RtVal, Scope, SourceTable, WindowInfo, col, internal, key_of,
};

// `window w p size stride` (ADR 0037 decision 1): replicate each row into
// every window that contains its point, adding the window's start as a
// fresh key column.  Specified as a replicating `flat_map` followed by
// `promote w`, but evaluated natively, because `eval_flat_map` fixes the
// key and this operation extends it.

/// The window starts containing `point`, in the point's storage grain: the
/// multiples of `stride` in the half-open interval `(point - size, point]`.
///
/// The grid is anchored at the domain's zero (the epoch for an `instant`,
/// ADR 0036 decision 5), so placement is deterministic with no declaration
/// and no data dependence.  Arithmetic is `div_euclid`, not `/`: a
/// pre-epoch point is negative, and truncation toward zero would shift its
/// grid by a whole stride.  This mirrors `Mensura.Units.Instant.windowStarts`
/// in `formal/Mensura/Window/Defs.lean`, whose `mem_windowStarts` proves the
/// interval test `w <= p < w + size`.
pub(super) fn window_starts(point: i64, size: i64, stride: i64) -> Vec<i64> {
    let last = point.div_euclid(stride);
    let first = (point - size).div_euclid(stride) + 1;
    (first..=last).map(|n| n * stride).collect()
}

pub(super) fn eval_window(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let [w_arg, p_arg, size_arg, stride_arg] = args else {
        return internal("`window` expects a window column, a point, a size, and a stride");
    };
    let (ExprKind::Name(w), ExprKind::Name(p)) = (&w_arg.kind, &p_arg.kind) else {
        return internal("`window` expects column names");
    };

    // The point may be a key column or an attribute: ADR 0037 decision 2
    // leaves it where it was.
    let nkeys = input.key.len();
    let (point_at, point_ty) = match input.key.iter().position(|c| &c.name == p) {
        Some(i) => (i, input.key[i].ty.clone()),
        None => match input.attrs.iter().position(|c| &c.name == p) {
            Some(i) => (nkeys + i, input.attrs[i].ty.clone()),
            None => return internal("`window` on a column the checker did not find"),
        },
    };

    // The extents are const expressions the checker has already validated;
    // lowering substituted their const names, so they evaluate in an empty
    // scope.  Both sides convert through `whole_milliseconds`, the one
    // exact-or-error predicate (ADR 0036 decision 6).
    let extent = |arg: &Expr, what: &str| -> Result<i64, EvalError> {
        match eval_scalar(&Scope::new(), arg)? {
            RtVal::V(Value::Real(seconds)) => {
                temporal::whole_milliseconds(seconds).map_err(EvalError::from)
            }
            RtVal::V(Value::Int(n)) => Ok(n),
            _ => internal(format!("`window`'s {what} is not a const extent")),
        }
    };
    let size = extent(size_arg, "size")?;
    let stride = extent(stride_arg, "stride")?;
    if stride <= 0 || size <= 0 {
        return internal("`window` extents must be positive");
    }

    // The point in its storage grain, and the inverse for the emitted key.
    let to_grain = |v: &Value| -> Result<i64, EvalError> {
        match v {
            Value::Instant(s) => temporal::instant_to_ms(s).map_err(EvalError::from),
            Value::Int(n) => Ok(*n),
            _ => internal("`window` on a value that is not a point"),
        }
    };
    let from_grain = |g: i64| -> Result<Value, EvalError> {
        match point_ty {
            Some(ColumnType::Instant) => temporal::ms_to_instant(g)
                .map(Value::Instant)
                .map_err(EvalError::from),
            _ => Ok(Value::Int(g)),
        }
    };

    let mut rows = Vec::new();
    for row in &input.rows {
        let point = to_grain(&row[point_at])?;
        for start in window_starts(point, size, stride) {
            // The key grows by one column, so the window start is spliced
            // in at the end of the key block and the attributes follow.
            let mut out: Row = row[..nkeys].to_vec();
            out.push(from_grain(start)?);
            out.extend_from_slice(&row[nkeys..]);
            rows.push(out);
        }
    }
    let mut key = input.key;
    key.push(col(w.clone(), point_ty));
    let mut windows = input.windows;
    windows.insert(
        w.clone(),
        WindowInfo {
            point: p.clone(),
            size,
            stride,
        },
    );
    Ok(SourceTable {
        key,
        attrs: input.attrs,
        rows,
        origin: input.origin,
        windows,
        reductions: input.reductions,
    })
}

/// `last p` (ADR 0037 decision 7): keep, per fiber, the row with the
/// maximal point `p`.
///
/// A reduction rather than a window, so it is fiber-to-row: one output row
/// per present key.  The argmax is `getLast` of the arrangement the scans
/// use, taken here in one pass, since the intermediate positions a scan
/// scatters back to their rows are not wanted.
///
/// Ties resolve to the earlier row, matching the `>>` combiner, which takes
/// the later operand only on a strict comparison.  The checker has already
/// demanded tie-freedom, so a tie means the program claimed
/// `assume { arranged }` over data that had one, and the rule is the same
/// one the rest of the ordered vocabulary follows.
///
/// A `desc`-marked point (`last (desc p)`) takes the argmin instead: one
/// comparison flip, which is the same operation over the dual order, and the
/// tie rule is that same rule there (still the earlier row, `<<` where the
/// ascending form is `>>`).  A sequence point (`last (temperature,
/// taken_at)`, ADR 0078) compares component by component, each in its own
/// direction.  The direction is read off the syntax for the reason
/// `eval_key` gives: an order marker must never reach a runtime value, let
/// alone storage.
pub(super) fn eval_last(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let [p_arg] = args else {
        return internal("`last` expects one point column");
    };
    let mut points = Vec::new();
    point_components(p_arg, false, &mut points)?;
    let nkeys = input.key_len();
    let mut at = Vec::with_capacity(points.len());
    for (p, desc) in points {
        let Some(i) = input.attr_position(p) else {
            return internal("`last` on a column the checker did not find");
        };
        at.push((nkeys + i, desc));
    }
    // The point of a row, as an order key compared component by component.
    let point = |row: &[Value]| -> OrderKey {
        at.iter().map(|&(i, desc)| (row[i].clone(), desc)).collect()
    };

    // Group by key, keeping the argmax of each fiber; a strictly greater
    // point displaces the held row.  `BTreeMap` orders the output by key,
    // which is what every other reducing stage produces.
    let mut best: BTreeMap<Vec<KeyVal>, usize> = BTreeMap::new();
    for (i, row) in input.rows.iter().enumerate() {
        let key: Vec<KeyVal> = row[..nkeys].iter().map(key_of).collect::<Result<_, _>>()?;
        match best.get(&key) {
            Some(&held) => {
                if compare_keys(&point(row), &point(&input.rows[held]))?.is_gt() {
                    best.insert(key, i);
                }
            }
            None => {
                best.insert(key, i);
            }
        }
    }
    let rows = best.values().map(|&i| input.rows[i].clone()).collect();
    Ok(SourceTable {
        key: input.key,
        attrs: input.attrs,
        rows,
        // A reduction, so neither the source's contract nor a window grid
        // describes the result any more.
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

/// The columns of a `last` point in order, each with its direction: `desc`
/// flips, and a sequence flattens.
fn point_components<'e>(
    arg: &'e Expr,
    desc: bool,
    out: &mut Vec<(&'e str, bool)>,
) -> Result<(), EvalError> {
    match &arg.kind {
        ExprKind::Name(p) => {
            out.push((p.as_str(), desc));
            Ok(())
        }
        ExprKind::App(head, inner) if matches!(&head.kind, ExprKind::Name(n) if n == "desc") => {
            point_components(inner, !desc, out)
        }
        ExprKind::Tuple(items) => {
            for item in items {
                point_components(item, desc, out)?;
            }
            Ok(())
        }
        _ => internal("`last` expects a column name"),
    }
}

/// `closed` (ADR 0037 decision 4): drop every window that can still receive
/// a row, and keep the rest.
///
/// The predicate is `w + size + lateness <= effective`, per row, against the
/// watermark of *that row's grain* (ADR 0041 decision 2): a slow producer is
/// measured against itself.  A row whose grain has no watermark at all
/// (nothing accepted, no floor) is dropped, because nothing licenses calling
/// any of its windows closed.
///
/// This runs before any grouping, since `demote` is a column-role move and
/// the fibers are not formed until `map_bags`; the stage is therefore a
/// cheap per-row filter rather than a regrouping.
pub(super) fn eval_closed(
    mut table: SourceTable,
    contracts: &Contracts,
) -> Result<SourceTable, EvalError> {
    let nkeys = table.key.len();
    let Some((at, window, point, size)) = table.key.iter().enumerate().find_map(|(i, c)| {
        table
            .windows
            .get(&c.name)
            .map(|info| (i, c.name.clone(), info.point.clone(), info.size))
    }) else {
        return internal("`closed` without a window column the checker required");
    };
    let Some(origin) = table.origin.clone() else {
        return internal("`closed` on a table with no source the checker required");
    };
    let Some((contract, watermarks)) = contracts
        .get(&origin)
        .and_then(|cs| cs.iter().find(|(c, _)| c.column == point))
    else {
        return internal("`closed` without the intake contract the checker required");
    };

    // The grain columns sit in the key, which is what the checker demands so
    // that each row can name the producer it came from.
    let grain_at: Vec<usize> = contract
        .grain
        .iter()
        .filter_map(|g| table.key.iter().position(|c| &c.name == g))
        .collect();
    if grain_at.len() != contract.grain.len() {
        return internal("`closed` without the watermark grain the checker required");
    }

    let mut kept = Vec::new();
    for row in table.rows {
        let start = match &row[at] {
            Value::Instant(s) => temporal::instant_to_ms(s).map_err(EvalError::from)?,
            Value::Int(n) => *n,
            _ => return internal("a window column holding something that is not a point"),
        };
        let grain: Vec<String> = grain_at.iter().map(|&i| row[i].grain_key()).collect();
        let Some(effective) = watermarks.effective(&grain) else {
            continue;
        };
        // The window is final once nothing it could hold may still arrive.
        // An open window is not an error: it is a window whose answer does
        // not exist yet, and its absence is the honest representation.
        if start + size + contract.bound <= effective {
            kept.push(row);
        }
    }
    table.rows = kept;
    let _ = (window, nkeys);
    Ok(table)
}
