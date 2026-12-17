//! Casts between value domains.

use mensura_syntax::{Expr, ExprKind};

use crate::value::Value;

use super::{EvalError, internal};

/// The target domain of a `cast` (ADR 0053, Decision 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CastTarget {
    Real,
    Int,
}

/// How a `real` to `int` cast picks its integer (ADR 0053, Decision 3).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum CastMode {
    Floor,
    Ceil,
    Trunc,
    /// Nearest, ties away from zero: `2.5` is `3`, `-2.5` is `-3`.
    Round,
    /// Nearest, ties to even: `2.5` is `2`, `0.5` is `0`.
    RoundEven,
    /// The value itself when whole, invalid otherwise (`cast[int!, exact]`).
    Exact,
}

/// A checked `cast[T]` or `cast[T, mode]` head, read off its brackets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct CastSpec {
    pub(super) target: CastTarget,
    mode: Option<CastMode>,
}

/// Read a `cast` head (ADR 0053).  The checker has already admitted exactly
/// the table's rows, so this only decodes them; `None` for any other head.
pub(super) fn cast_spec(head: &Expr) -> Option<CastSpec> {
    let ExprKind::TypeApp { head, args } = &head.kind else {
        return None;
    };
    if head.name != "cast" {
        return None;
    }
    fn named(t: &mensura_syntax::TypeArg) -> Option<&str> {
        match &t.ty.kind {
            mensura_syntax::TypeKind::Named(id) => Some(id.name.as_str()),
            _ => None,
        }
    }
    let target = match named(args.first()?)? {
        "real" => CastTarget::Real,
        "int" => CastTarget::Int,
        _ => return None,
    };
    let mode = match args.get(1) {
        None => None,
        Some(m) => Some(match named(m)? {
            "floor" => CastMode::Floor,
            "ceil" => CastMode::Ceil,
            "trunc" => CastMode::Trunc,
            "round" => CastMode::Round,
            "round_even" => CastMode::RoundEven,
            "exact" => CastMode::Exact,
            _ => return None,
        }),
    };
    Some(CastSpec { target, mode })
}

/// Apply a cast to one value.  A missing value stays missing (ADR 0039).
pub(super) fn cast_value(spec: CastSpec, v: Value) -> Result<Value, EvalError> {
    match (spec.target, v) {
        (_, Value::Missing) => Ok(Value::Missing),
        (_, Value::Invalid) => Ok(Value::Invalid),
        (_, v @ Value::Unrepresentable(_)) => Ok(v),
        // Exact up to 2^53; beyond it the nearest representable real.
        (CastTarget::Real, Value::Int(i)) => Ok(Value::Real(i as f64)),
        // A cast to the value's own type is the identity (ADR 0074
        // decision 4); an `int` is whole under every mode.
        (CastTarget::Real, v @ Value::Real(_)) | (CastTarget::Int, v @ Value::Int(_)) => Ok(v),
        (CastTarget::Int, Value::Real(x)) => match spec.mode {
            Some(mode) => real_to_int(x, mode),
            None => internal("a `real` to `int` cast without a mode"),
        },
        _ => internal("`cast` on a value the checker should have rejected"),
    }
}

/// `real` to `int` under a mode (ADR 0053, Decision 3).  A rounded value
/// outside the `int` range is unrepresentable (ADR 0060 decision 1);
/// under `exact` anything that is not a whole, representable `int` is
/// invalid instead, since that cast is typed `int!` (ADR 0056).
pub(super) fn real_to_int(x: f64, mode: CastMode) -> Result<Value, EvalError> {
    // `i64` spans [-2^63, 2^63); both bounds are exact in `f64`.  A NaN
    // fails both comparisons.
    const LO: f64 = -9_223_372_036_854_775_808.0;
    const HI: f64 = 9_223_372_036_854_775_808.0;
    let in_range = |r: f64| (LO..HI).contains(&r);
    let r = match mode {
        CastMode::Floor => x.floor(),
        CastMode::Ceil => x.ceil(),
        CastMode::Trunc => x.trunc(),
        // `f64::round` rounds half away from zero.
        CastMode::Round => x.round(),
        CastMode::RoundEven => x.round_ties_even(),
        CastMode::Exact => {
            if x.fract() != 0.0 || !in_range(x) {
                return Ok(Value::Invalid);
            }
            x
        }
    };
    if !in_range(r) {
        return Ok(Value::unrepresentable(format!(
            "cannot cast {x} to int: it is outside the int range"
        )));
    }
    Ok(Value::Int(r as i64))
}
