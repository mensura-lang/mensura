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

/// How `math.round` and `math.round_even` break an exact tie, as the
/// `cast` modes of the same names do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ties {
    AwayFromZero,
    ToEven,
}

/// `x` rounded to `digits` decimal digits after the point (tens, hundreds,
/// and so on for a negative count), an exact tie broken by `ties`.  The
/// decision is taken once, on the exact binary value, and the decimal
/// result is then read as the nearest `real`.
pub fn round(digits: i64, x: f64, ties: Ties) -> Outcome<f64> {
    let frac = exact_fraction_digits(x);
    if digits >= frac as i64 {
        return Outcome::Value(x + 0.0);
    }
    // Every digit of `|x|`, exact: the expansion ends at `frac` places.
    let text = format!("{:.frac$}", x.abs());
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let all: Vec<u8> = whole.bytes().chain(fraction.bytes()).collect();
    // How many leading digits the rounded value keeps.
    let keep = (whole.len() as i64).saturating_add(digits);
    if keep < 0 {
        return Outcome::Value(0.0);
    }
    let keep = keep as usize;
    let mut kept = all[..keep].to_vec();
    let up = match all[keep] {
        b'6'..=b'9' => true,
        b'5' if all[keep + 1..].iter().any(|&d| d != b'0') => true,
        // An exact half.
        b'5' => match ties {
            Ties::AwayFromZero => true,
            Ties::ToEven => kept.last().is_some_and(|d| (d - b'0') % 2 == 1),
        },
        _ => false,
    };
    if up {
        let mut i = kept.len();
        loop {
            if i == 0 {
                kept.insert(0, b'1');
                break;
            }
            i -= 1;
            if kept[i] == b'9' {
                kept[i] = b'0';
            } else {
                kept[i] += 1;
                break;
            }
        }
    }
    if kept.is_empty() {
        return Outcome::Value(0.0);
    }
    let mantissa = std::str::from_utf8(&kept).expect("ASCII digits");
    let y: f64 = format!("{mantissa}e{}", -digits)
        .parse()
        .expect("a decimal in scientific notation");
    if !y.is_finite() {
        let name = match ties {
            Ties::AwayFromZero => "math.round",
            Ties::ToEven => "math.round_even",
        };
        return Outcome::Unrepresentable(format!("real overflow in `{name}`"));
    }
    // A `real` has one zero.
    Outcome::Value(if x < 0.0 { -y } else { y } + 0.0)
}

/// How many decimal places the exact expansion of `x` has: `m * 2^e` with
/// `m` odd has `-e` of them when `e` is negative, and none otherwise.
fn exact_fraction_digits(x: f64) -> usize {
    let bits = x.to_bits();
    let field = ((bits >> 52) & 0x7ff) as i64;
    let mut mantissa = bits & ((1 << 52) - 1);
    let exponent = if field == 0 {
        -1074
    } else {
        mantissa |= 1 << 52;
        field - 1075
    };
    if mantissa == 0 {
        return 0;
    }
    (-(exponent + i64::from(mantissa.trailing_zeros()))).max(0) as usize
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn round_to_decimal_digits() {
        use Ties::{AwayFromZero as Away, ToEven as Even};
        // (digits, x, away from zero, to even)
        for (digits, x, away, even) in [
            (2, 1.23456, 1.23, 1.23),
            (2, -1.23656, -1.24, -1.24),
            (0, 2.5, 3.0, 2.0),
            (0, -2.5, -3.0, -2.0),
            (0, 3.5, 4.0, 4.0),
            (0, 0.5, 1.0, 0.0),
            (0, 0.49999999999999994, 0.0, 0.0),
            // Held as 2.67499999..., so it is no tie and rounds down.
            (2, 2.675, 2.67, 2.67),
            // Exact binary halves.
            (1, 0.25, 0.3, 0.2),
            (2, 0.125, 0.13, 0.12),
            (2, -0.375, -0.38, -0.38),
            (1, 9.96, 10.0, 10.0),
            (-2, 1234.5, 1200.0, 1200.0),
            (-2, 1250.0, 1300.0, 1200.0),
            (-2, 1350.0, 1400.0, 1400.0),
            (-4, 1234.5, 0.0, 0.0),
            (-3, 500.0, 1000.0, 0.0),
            (3, 1.0, 1.0, 1.0),
            (400, 0.1, 0.1, 0.1),
            (2, -0.001, 0.0, 0.0),
            (2, 0.0, 0.0, 0.0),
            (i64::MIN, 5.0, 0.0, 0.0),
            (i64::MAX, 5.0, 5.0, 5.0),
            (2, 1e300, 1e300, 1e300),
            (
                0,
                4503599627370495.5,
                4503599627370496.0,
                4503599627370496.0,
            ),
            (310, 5e-324, 0.0, 0.0),
            (324, 5e-324, 5e-324, 5e-324),
        ] {
            assert_eq!(
                round(digits, x, Away),
                Outcome::Value(away),
                "round {digits} {x}"
            );
            assert_eq!(
                round(digits, x, Even),
                Outcome::Value(even),
                "round_even {digits} {x}"
            );
        }
        for ties in [Away, Even] {
            let Outcome::Value(z) = round(2, -0.001, ties) else {
                panic!("a value")
            };
            assert!(z.is_sign_positive(), "one zero");
            assert!(matches!(
                round(-308, f64::MAX, ties),
                Outcome::Unrepresentable(_)
            ));
        }
    }

    #[test]
    fn round_at_zero_digits_agrees_with_the_cast() {
        // `f64::round` is half away from zero and `round_ties_even` half to
        // even, the cast's `round` and `round_even` modes.
        for x in [0.5_f64, 1.5, 2.5, -0.5, -1.5, 2.4999, 1e15 + 0.5, -7.75] {
            assert_eq!(
                round(0, x, Ties::AwayFromZero),
                Outcome::Value(x.round() + 0.0),
                "{x}"
            );
            assert_eq!(
                round(0, x, Ties::ToEven),
                Outcome::Value(x.round_ties_even() + 0.0),
                "{x}"
            );
        }
    }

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
