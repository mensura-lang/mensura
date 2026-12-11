//! The numeric semantics of the `math` module's primitives (ADR 0061
//! decision 7), shared by the const folder and the runtime so that a
//! constant and a computed value agree to the bit.
//!
//! Each result is a value, undefined (no correct answer exists: the `!`
//! of ADR 0056), or unrepresentable (the answer exists outside the type's
//! range: ADR 0060).  `sqrt` is correctly rounded (IEEE 754); `exp` and
//! `ln` come from the pinned portable `libm`, so their bits are the same
//! on every platform (ADR 0061 decision 6).

/// The outcome of a scalar primitive.
#[derive(Clone, Debug, PartialEq)]
pub enum Outcome<T> {
    Value(T),
    /// No correct answer exists; the reason names the case.
    Undefined(String),
    /// The answer exists but its type cannot hold it.
    Unrepresentable(String),
}

pub fn abs_int(n: i64) -> Outcome<i64> {
    match n.checked_abs() {
        Some(a) => Outcome::Value(a),
        None => Outcome::Unrepresentable("integer overflow in `math.abs`".into()),
    }
}

/// Exact on every finite value.
pub fn abs_real(x: f64) -> f64 {
    x.abs()
}

pub fn sqrt(x: f64) -> Outcome<f64> {
    if x < 0.0 {
        Outcome::Undefined("`math.sqrt` of a negative number".into())
    } else {
        // `-0.0` has the root `-0.0`; a `real` has one zero.
        Outcome::Value(x.sqrt() + 0.0)
    }
}

pub fn exp(x: f64) -> Outcome<f64> {
    let y = libm::exp(x);
    if y.is_finite() {
        Outcome::Value(y)
    } else {
        Outcome::Unrepresentable("real overflow in `math.exp`".into())
    }
}

pub fn ln(x: f64) -> Outcome<f64> {
    if x <= 0.0 {
        Outcome::Undefined("`math.ln` of a number that is not positive".into())
    } else {
        Outcome::Value(libm::log(x))
    }
}

/// Floor division: the quotient rounded toward negative infinity, so that
/// `div a b * b + mod a b == a` with `mod` taking the divisor's sign.
pub fn div(a: i64, b: i64) -> Outcome<i64> {
    if b == 0 {
        return Outcome::Undefined("`math.div` by zero".into());
    }
    let Some(q) = a.checked_div(b) else {
        return Outcome::Unrepresentable("integer overflow in `math.div`".into());
    };
    if a % b != 0 && ((a < 0) != (b < 0)) {
        Outcome::Value(q - 1)
    } else {
        Outcome::Value(q)
    }
}

/// The remainder of floor division: zero or of the divisor's sign, so
/// `mod a b` is in `[0, b)` for a positive `b`.
pub fn modulo(a: i64, b: i64) -> Outcome<i64> {
    if b == 0 {
        return Outcome::Undefined("`math.mod` by zero".into());
    }
    // `i64::MIN % -1` overflows in the hardware, but its remainder is 0.
    let r = a.checked_rem(b).unwrap_or(0);
    if r != 0 && ((r < 0) != (b < 0)) {
        Outcome::Value(r + b)
    } else {
        Outcome::Value(r)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn floor_division_and_its_remainder() {
        for (a, b, q, r) in [
            (7, 2, 3, 1),
            (-7, 2, -4, 1),
            (7, -2, -4, -1),
            (-7, -2, 3, -1),
            (6, 3, 2, 0),
            (-6, 3, -2, 0),
            (i64::MIN, -1, 0, 0),
        ] {
            if a == i64::MIN {
                assert!(matches!(div(a, b), Outcome::Unrepresentable(_)));
            } else {
                assert_eq!(div(a, b), Outcome::Value(q), "{a} div {b}");
                assert_eq!(a, q * b + r);
            }
            assert_eq!(modulo(a, b), Outcome::Value(r), "{a} mod {b}");
        }
        assert!(matches!(div(1, 0), Outcome::Undefined(_)));
        assert!(matches!(modulo(1, 0), Outcome::Undefined(_)));
    }

    #[test]
    fn undefined_and_unrepresentable_are_told_apart() {
        assert_eq!(sqrt(2.25), Outcome::Value(1.5));
        assert_eq!(sqrt(-0.0), Outcome::Value(0.0));
        assert!(matches!(sqrt(-1.0), Outcome::Undefined(_)));
        assert!(matches!(ln(0.0), Outcome::Undefined(_)));
        assert_eq!(ln(1.0), Outcome::Value(0.0));
        assert_eq!(exp(0.0), Outcome::Value(1.0));
        assert_eq!(exp(-1000.0), Outcome::Value(0.0));
        assert!(matches!(exp(1000.0), Outcome::Unrepresentable(_)));
        assert!(matches!(abs_int(i64::MIN), Outcome::Unrepresentable(_)));
        assert_eq!(abs_int(-3), Outcome::Value(3));
    }
}
