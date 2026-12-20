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
    let (m, e) = binary_parts(x.abs());
    // `|x| = m * 2^e` with `m` odd has `-e` decimal places, or none when
    // `e` is not negative, so a count at least that leaves it as it is.
    let places = (-e).max(0);
    if m == 0 || digits >= places {
        return Outcome::Value(x + 0.0);
    }
    let y = round_by_integers(digits, m, e, ties)
        .unwrap_or_else(|| round_by_digits(digits, x.abs(), places as usize, ties));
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

/// `|x|` as `m * 2^e` with `m` odd, or `m` zero for a zero.
fn binary_parts(a: f64) -> (u64, i64) {
    let bits = a.to_bits();
    let field = ((bits >> 52) & 0x7ff) as i64;
    let mut m = bits & ((1 << 52) - 1);
    let e = if field == 0 {
        -1074
    } else {
        m |= 1 << 52;
        field - 1075
    };
    if m == 0 {
        return (0, 0);
    }
    let tz = m.trailing_zeros();
    (m >> tz, e + i64::from(tz))
}

/// The rounding in integer arithmetic, for counts in `-22..=22` and values
/// whose scaled form fits in a `u128`; `None` sends the rest to
/// [`round_by_digits`].
///
/// `m * 2^e * 10^digits` is split exactly into a quotient `q` and the
/// remainder's comparison with one half, which decides the tie.  The result
/// is then `q / 10^digits` (or `q * 10^-digits`), one IEEE operation on
/// two exact operands while `q < 2^53` and `10^|digits| <= 10^22`, so it is
/// correctly rounded.
fn round_by_integers(digits: i64, m: u64, e: i64, ties: Ties) -> Option<f64> {
    use std::cmp::Ordering;
    const EXACT_POW10: i64 = 22;
    if !(-EXACT_POW10..=EXACT_POW10).contains(&digits) {
        return None;
    }
    let five = 5u128.pow(digits.unsigned_abs() as u32);
    let m = u128::from(m);
    // The value scaled to the rounding unit is `num / den`.
    let (num, den) = if digits >= 0 {
        // `e + digits < 0` here, else nothing would need rounding.
        let k = -(e + digits);
        if k >= 127 {
            // Below one 2^126th of a unit: no tie, so it rounds to zero.
            return Some(0.0);
        }
        (m * five, 1u128 << k)
    } else {
        // `m * 2^s / 5^|digits|`, with `m < 2^53` and `5^22 < 2^52`.
        let s = e + digits;
        match s {
            0..=74 => (m << s, five),
            75.. => return None,
            -74..0 => (m, five << -s),
            // Below `2^-21` of a unit: no tie, so it rounds to zero.
            _ => return Some(0.0),
        }
    };
    let (mut q, rem) = (num / den, num % den);
    let up = match (2 * rem).cmp(&den) {
        Ordering::Greater => true,
        Ordering::Equal => ties == Ties::AwayFromZero || q % 2 == 1,
        Ordering::Less => false,
    };
    q += u128::from(up);
    if q >= 1 << 53 {
        return None;
    }
    let pow10 = 10f64.powi(digits.unsigned_abs() as i32);
    Some(if digits >= 0 {
        q as f64 / pow10
    } else {
        q as f64 * pow10
    })
}

/// The rounding on the exact decimal expansion, for what the integer path
/// cannot hold: a count past `22` either way, or a value far from the
/// rounding unit.  The standard library's formatting and parsing are its
/// exact conversions between binary and decimal.  `frac` is the number of
/// decimal places of `a`'s expansion.
fn round_by_digits(digits: i64, a: f64, frac: usize, ties: Ties) -> f64 {
    let text = format!("{a:.frac$}");
    let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
    let all: Vec<u8> = whole.bytes().chain(fraction.bytes()).collect();
    // How many leading digits the rounded value keeps.
    let keep = (whole.len() as i64).saturating_add(digits);
    if keep < 0 {
        return 0.0;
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
        return 0.0;
    }
    let mantissa = std::str::from_utf8(&kept).expect("ASCII digits");
    format!("{mantissa}e{}", -digits)
        .parse()
        .expect("a decimal in scientific notation")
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

    /// Values to round: arbitrary bits over a wide range of magnitudes,
    /// short decimals, and binary halves, which are the exact ties.
    fn samples() -> Vec<f64> {
        let mut state = 0x9e37_79b9_7f4a_7c15_u64;
        let mut next = move || {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            state
        };
        let mut xs = Vec::new();
        for _ in 0..4000 {
            // A finite value with an exponent between about 2^-80 and 2^80.
            let exp = 1023 - 80 + next() % 161;
            xs.push(f64::from_bits((exp << 52) | (next() & ((1 << 52) - 1))));
            xs.push((next() % 2_000_000) as f64 / 1000.0);
            xs.push((2 * (next() % 100_000) + 1) as f64 / 2f64.powi((next() % 12) as i32));
        }
        xs
    }

    #[test]
    fn the_integer_path_agrees_with_the_digit_path() {
        let (mut fast_hits, mut ties_hit) = (0, 0);
        for x in samples() {
            let (m, e) = binary_parts(x);
            let places = (-e).max(0);
            for digits in -22..=22 {
                if digits >= places {
                    continue;
                }
                for ties in [Ties::AwayFromZero, Ties::ToEven] {
                    if let Some(fast) = round_by_integers(digits, m, e, ties) {
                        let slow = round_by_digits(digits, x, places as usize, ties);
                        assert_eq!(fast, slow, "{digits} {x:e} {ties:?}");
                        fast_hits += 1;
                        let other = round_by_integers(digits, m, e, Ties::ToEven);
                        if ties == Ties::AwayFromZero && other != Some(fast) {
                            ties_hit += 1;
                        }
                    }
                }
            }
        }
        // The samples reach the integer path, exact ties included.
        assert!(fast_hits > 100_000, "{fast_hits}");
        assert!(ties_hit > 1_000, "{ties_hit}");
    }

    #[test]
    fn round_even_agrees_with_the_formatter() {
        // `format!` writes a value correctly rounded, ties to even, as
        // `format "{:.Nf}"` does.
        for x in samples() {
            for digits in 0..=20_usize {
                let printed: f64 = format!("{x:.digits$}").parse().expect("a number");
                assert_eq!(
                    round(digits as i64, x, Ties::ToEven),
                    Outcome::Value(printed),
                    "{digits} {x:e}"
                );
            }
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
