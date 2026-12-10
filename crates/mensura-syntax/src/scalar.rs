//! The scalar grammar: which text is a value of each scalar type.
//!
//! Defined once and shared by the lexer and by every reader of data
//! (ADR 0057 decision 4).  Numbers and booleans are here; dates and
//! instants are in [`crate::temporal`] and re-exported, so this module is
//! the one entry point.  A `text` is any NFC text ([`crate::unicode`]), and
//! an enum needs its declaration, which the runtime's reader supplies.
//!
//! Unsigned, a number is `(0|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?`; it
//! is a `real` when it has a fraction or an exponent.  A program writes the
//! sign as negation, so only the whole-text readers accept a leading `-`.

pub use crate::temporal::{normalize_instant, validate_date};

/// What a number's spelling says it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberKind {
    Int,
    Real,
}

/// Why a text is not a number of the asked type.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NumberError {
    /// The text is outside the grammar.
    Malformed,
    /// The text is in the grammar, but no value of the type holds it.
    OutOfRange,
}

/// The longest prefix of `s` that is an unsigned number, as its byte
/// length and kind.  `None` when `s` does not start with a digit.
pub fn scan_number(s: &str) -> Option<(usize, NumberKind)> {
    let b = s.as_bytes();
    let digits = |from: usize| {
        b.get(from..).map_or(0, |rest| {
            rest.iter().take_while(|c| c.is_ascii_digit()).count()
        })
    };
    let mut end = match b.first() {
        // A leading zero stands alone: `007` is `0` followed by more text.
        Some(b'0') => 1,
        Some(c) if c.is_ascii_digit() => digits(0),
        _ => return None,
    };
    let mut kind = NumberKind::Int;
    // A fraction or an exponent counts only when its digits follow, so the
    // dot of `1.id` and the `e` of `1em` are left to the caller.
    if b.get(end) == Some(&b'.') {
        let n = digits(end + 1);
        if n > 0 {
            end += 1 + n;
            kind = NumberKind::Real;
        }
    }
    if matches!(b.get(end), Some(b'e' | b'E')) {
        let sign = usize::from(matches!(b.get(end + 1), Some(b'+' | b'-')));
        let n = digits(end + 1 + sign);
        if n > 0 {
            end += 1 + sign + n;
            kind = NumberKind::Real;
        }
    }
    Some((end, kind))
}

/// The kind of `s` when the whole of it is a number, with an optional
/// leading `-`.
fn whole(s: &str) -> Option<NumberKind> {
    let body = s.strip_prefix('-').unwrap_or(s);
    match scan_number(body) {
        Some((len, kind)) if len == body.len() => Some(kind),
        _ => None,
    }
}

/// Read a whole text as an `int`: `0`, or an optional `-` and digits with
/// no leading zero.  There is one text per value, so `-0` is not one.
pub fn parse_int(s: &str) -> Result<i64, NumberError> {
    if whole(s) != Some(NumberKind::Int) || s == "-0" {
        return Err(NumberError::Malformed);
    }
    s.parse().map_err(|_| NumberError::OutOfRange)
}

/// Read a whole text as a `real`, rounding to the nearest value.  An
/// integer spelling is a real here: the caller names the type, so the
/// spelling need not.  A `real` is always finite.
pub fn parse_real(s: &str) -> Result<f64, NumberError> {
    if whole(s).is_none() {
        return Err(NumberError::Malformed);
    }
    match s.parse::<f64>() {
        Ok(x) if x.is_finite() => Ok(x),
        _ => Err(NumberError::OutOfRange),
    }
}

/// The canonical text of a `real`, what `format "{}"` writes: the shortest
/// digits that read back to the same value, in plain notation for
/// magnitudes in `[1e-6, 1e21)` and for zero, and in scientific notation
/// outside.  Negative zero writes `0`.  [`parse_real`] reads every text
/// this writes back to `x`.
pub fn format_real(x: f64) -> String {
    debug_assert!(x.is_finite(), "a `real` is always finite");
    if x == 0.0 {
        "0".to_string()
    } else if (1e-6..1e21).contains(&x.abs()) {
        format!("{x}")
    } else {
        format!("{x:e}")
    }
}

/// Read a whole text as a `bool`: exactly `true` or `false`, the words a
/// program writes.
pub fn parse_bool(s: &str) -> Option<bool> {
    match s {
        "true" => Some(true),
        "false" => Some(false),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_bool_is_one_of_two_words() {
        assert_eq!(parse_bool("true"), Some(true));
        assert_eq!(parse_bool("false"), Some(false));
        for src in ["True", "1", "yes", " true", ""] {
            assert_eq!(parse_bool(src), None, "{src:?}");
        }
    }

    #[test]
    fn the_longest_prefix_is_scanned_and_classified() {
        use NumberKind::{Int, Real};
        for (src, expected) in [
            ("0", Some((1, Int))),
            ("42", Some((2, Int))),
            ("42 rest", Some((2, Int))),
            ("1.5", Some((3, Real))),
            ("1e5", Some((3, Real))),
            ("1.5e-3", Some((6, Real))),
            ("2E+10x", Some((5, Real))),
            // A leading zero stands alone.
            ("007", Some((1, Int))),
            ("0.5", Some((3, Real))),
            // A dot or an `e` without digits is not part of the number.
            ("1.id", Some((1, Int))),
            ("1.", Some((1, Int))),
            ("1em", Some((1, Int))),
            ("1e+", Some((1, Int))),
            ("1.5e", Some((3, Real))),
            (".5", None),
            ("-1", None),
            ("x", None),
            ("", None),
        ] {
            assert_eq!(scan_number(src), expected, "{src:?}");
        }
    }

    #[test]
    fn a_whole_text_reads_as_an_int() {
        use NumberError::{Malformed, OutOfRange};
        for (src, expected) in [
            ("0", Ok(0)),
            ("300", Ok(300)),
            ("-7", Ok(-7)),
            ("-9223372036854775808", Ok(i64::MIN)),
            ("9223372036854775808", Err(OutOfRange)),
            ("-0", Err(Malformed)),
            ("007", Err(Malformed)),
            ("+7", Err(Malformed)),
            ("3.0", Err(Malformed)),
            ("3e2", Err(Malformed)),
            (" 3", Err(Malformed)),
            ("3 ", Err(Malformed)),
            ("", Err(Malformed)),
        ] {
            assert_eq!(parse_int(src), expected, "{src:?}");
        }
    }

    #[test]
    fn a_real_writes_its_shortest_text_and_reads_it_back() {
        for (x, expected) in [
            (0.0, "0"),
            (-0.0, "0"),
            (1.0, "1"),
            (1.5, "1.5"),
            (-300.0, "-300"),
            (0.1, "0.1"),
            (100_000.0, "100000"),
            (0.000_001, "0.000001"),
            (1e-7, "1e-7"),
            (1.5e-7, "1.5e-7"),
            (1e20, "100000000000000000000"),
            (1e21, "1e21"),
            (-2.5e30, "-2.5e30"),
            (f64::MAX, "1.7976931348623157e308"),
            (f64::MIN_POSITIVE, "2.2250738585072014e-308"),
        ] {
            let text = format_real(x);
            assert_eq!(text, expected, "{x:e}");
            assert_eq!(parse_real(&text), Ok(x), "{text}");
        }
    }

    #[test]
    fn a_whole_text_reads_as_a_real() {
        use NumberError::{Malformed, OutOfRange};
        for (src, expected) in [
            ("300", Ok(300.0)),
            ("300.0", Ok(300.0)),
            ("1.50", Ok(1.5)),
            ("-1.5e-3", Ok(-0.0015)),
            ("1E5", Ok(100_000.0)),
            ("0.1", Ok(0.1)),
            // An integer too large to be exact rounds, as `0.1` does.
            ("9007199254740993", Ok(9_007_199_254_740_992.0)),
            // A text that underflows rounds; one that overflows is no real.
            ("1e-400", Ok(0.0)),
            ("1e400", Err(OutOfRange)),
            ("-1e400", Err(OutOfRange)),
            ("NaN", Err(Malformed)),
            ("inf", Err(Malformed)),
            ("1.", Err(Malformed)),
            (".5", Err(Malformed)),
            ("01.5", Err(Malformed)),
            ("1e", Err(Malformed)),
            (" 1.5", Err(Malformed)),
        ] {
            assert_eq!(parse_real(src), expected, "{src:?}");
        }
    }
}
