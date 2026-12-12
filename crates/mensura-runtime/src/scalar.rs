//! The canonical text of a scalar, by column type (ADR 0057 decision 4).
//!
//! One reader for every place a value arrives as text: a text-valued
//! field of the ingestion decoder, a command-line argument, and the cells
//! of the batch loader.  The grammar itself is `mensura_syntax::scalar`,
//! which the lexer shares; this module only dispatches on the column type
//! and supplies what needs the schema, an enum's variants.

use mensura_syntax::scalar::{
    NumberError, format_real, normalize_instant, parse_bool, parse_int, parse_real, validate_date,
};
use mensura_syntax::unicode;
use mensura_types::ColumnType;

use crate::value::Value;

/// Read `text` as a value of `ty`, or say why it is not one.  The whole
/// text must be the value: nothing is trimmed and nothing is guessed.
pub fn parse_scalar(ty: &ColumnType, text: &str) -> Result<Value, String> {
    match ty {
        ColumnType::Text => nfc(text).map(Value::Text),
        ColumnType::Int => parse_int(text).map(Value::Int).map_err(|e| match e {
            NumberError::Malformed => format!("`{text}` is not an integer"),
            NumberError::OutOfRange => format!("`{text}` is too large for an `int`"),
        }),
        // The column names the type, so an integer spelling is a real here
        // (ADR 0057 decision 8).  A quantity is its base-unit magnitude.
        ColumnType::Real | ColumnType::Quantity(_) => {
            parse_real(text).map(Value::Real).map_err(|e| match e {
                NumberError::Malformed => format!("`{text}` is not a number"),
                NumberError::OutOfRange => format!("`{text}` is too large for a `real`"),
            })
        }
        ColumnType::Bool => parse_bool(text)
            .map(Value::Bool)
            .ok_or_else(|| format!("`{text}` is neither `true` nor `false`")),
        // Exactly `YYYY-MM-DD` (ADR 0036 decision 7).
        ColumnType::Date => validate_date(text).map(|()| Value::Date(text.to_string())),
        // Validated on the millisecond grid and normalized to fixed-width
        // UTC, so equality and lexicographic order downstream are sound
        // (ADR 0036 decisions 6 and 7).
        ColumnType::Instant => normalize_instant(text).map(Value::Instant),
        // The declared variants are NFC (the lexer normalizes literals), so
        // the text is normalized before it is matched against them.
        ColumnType::Enum { variants, .. } => {
            let s = nfc(text)?;
            if variants.contains(&s) {
                Ok(Value::Enum(s))
            } else {
                Err(format!("`{s}` is not one of the enum's declared variants"))
            }
        }
    }
}

/// The canonical text of a value, what `format "{}"` writes (ADR 0057
/// decision 4), which [`parse_scalar`] reads back.  `None` for a missing
/// or a failed value: neither has a text in any language.
pub fn format_scalar(value: &Value) -> Option<String> {
    Some(match value {
        Value::Text(s) | Value::Date(s) | Value::Instant(s) | Value::Enum(s) => s.clone(),
        Value::OrderedEnum(e) => e.text().to_string(),
        Value::Int(n) => n.to_string(),
        Value::Real(x) => format_real(*x),
        Value::Bool(b) => b.to_string(),
        Value::Missing | Value::Invalid | Value::Unrepresentable(_) => return None,
    })
}

/// `format template value` (ADR 0057): the value's text in the template.
/// A missing, failed, or unrepresentable value passes through as it is.
/// `{}` writes [`format_scalar`]'s canonical text; the other specs are
/// `mensura_syntax::formatting`'s.  `Err` only for a template the checker
/// should have rejected.
pub fn format_value(template: &str, value: Value) -> Result<Value, String> {
    use mensura_syntax::formatting::{Kind, Spec, Template};
    let kind = match &value {
        Value::Missing | Value::Invalid | Value::Unrepresentable(_) => return Ok(value),
        Value::Int(_) => Kind::Int,
        Value::Real(_) => Kind::Real,
        Value::Bool(_) => Kind::Bool,
        Value::Date(_) => Kind::Date,
        Value::Instant(_) => Kind::Instant,
        Value::Text(_) => Kind::Text,
        Value::Enum(_) | Value::OrderedEnum(_) => Kind::Enum,
    };
    let t = Template::parse(template)?;
    let text = match (Spec::parse(t.spec.as_deref(), kind)?, &value) {
        (Spec::Canonical, _) => format_scalar(&value).expect("a present value has a text"),
        (spec, Value::Int(n)) => spec.write_int(*n),
        (spec, Value::Real(x)) => spec.write_real(*x),
        (spec, Value::Date(d)) => spec.write_date(d),
        (spec, Value::Instant(i)) => spec.write_instant(i),
        _ => return Err("`format` with a spec its value's type takes none of".into()),
    };
    Ok(Value::Text(t.fill(&text)))
}

/// `parse[T!] template text` (ADR 0057 decision 2, ADR 0068): the value of
/// type `ty` the text holds in the template, or the failed value when the
/// text is outside the template's language.  A missing, failed, or
/// unrepresentable text passes through as it is.  `Err` only for a template
/// or a type the checker should have rejected.
pub fn parse_value(template: &str, ty: &ColumnType, text: Value) -> Result<Value, String> {
    use mensura_syntax::formatting::{Kind, Spec, Template};
    let s = match text {
        Value::Missing | Value::Invalid | Value::Unrepresentable(_) => return Ok(text),
        Value::Text(s) => s,
        _ => return Err("`parse` of a value that is not a text".into()),
    };
    let kind = match ty {
        ColumnType::Int => Kind::Int,
        ColumnType::Real => Kind::Real,
        ColumnType::Bool => Kind::Bool,
        ColumnType::Date => Kind::Date,
        ColumnType::Instant => Kind::Instant,
        ColumnType::Text => Kind::Text,
        ColumnType::Enum { .. } => Kind::Enum,
        ColumnType::Quantity(_) => return Err("`parse` into a quantity".into()),
    };
    let t = Template::parse(template)?;
    let spec = Spec::parse(t.spec.as_deref(), kind)?;
    let read = match ty {
        ColumnType::Int => t
            .extract(&s, kind, |x| spec.read_int(x).is_some())
            .and_then(|x| spec.read_int(x))
            .map(Value::Int),
        ColumnType::Real => t
            .extract(&s, kind, |x| spec.read_real(x).is_some())
            .and_then(|x| spec.read_real(x))
            .map(Value::Real),
        ColumnType::Bool => t
            .extract(&s, kind, |x| parse_bool(x).is_some())
            .and_then(parse_bool)
            .map(Value::Bool),
        ColumnType::Date => t
            .extract(&s, kind, |x| spec.read_date(x).is_some())
            .and_then(|x| spec.read_date(x))
            .map(Value::Date),
        ColumnType::Instant => t
            .extract(&s, kind, |x| spec.read_instant(x).is_some())
            .and_then(|x| spec.read_instant(x))
            .map(Value::Instant),
        ColumnType::Text => t
            .extract(&s, kind, |_| true)
            .map(|x| Value::Text(unicode::to_nfc(x))),
        ColumnType::Enum {
            variants, ordered, ..
        } => t.extract(&s, kind, |_| true).and_then(|x| {
            let x = unicode::to_nfc(x);
            if !variants.contains(&x) {
                None
            } else if *ordered {
                crate::value::OrderedEnum::new(variants.clone().into(), &x).map(Value::OrderedEnum)
            } else {
                Some(Value::Enum(x))
            }
        }),
        ColumnType::Quantity(_) => None,
    };
    Ok(read.unwrap_or(Value::Invalid))
}

/// A text as the language holds it: free of code points unassigned in the
/// pinned Unicode version, and in NFC (ADR 0054).  Normalizing is not an
/// error: texts that differ only in normalization read as the same value.
fn nfc(s: &str) -> Result<String, String> {
    if let Some(c) = unicode::first_unassigned(s) {
        let (major, minor, _) = unicode::UNICODE_VERSION;
        return Err(format!(
            "contains {}, a code point unassigned in Unicode {major}.{minor}",
            unicode::code_point(c)
        ));
    }
    Ok(unicode::to_nfc(s))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn status() -> ColumnType {
        ColumnType::Enum {
            name: "Status".into(),
            variants: vec!["ok".into(), "caf\u{e9}".into()],
            ordered: false,
        }
    }

    #[test]
    fn each_type_reads_its_canonical_text() {
        for (ty, text, expected) in [
            (ColumnType::Int, "-7", Value::Int(-7)),
            (ColumnType::Real, "300", Value::Real(300.0)),
            (ColumnType::Real, "1.5e-3", Value::Real(0.0015)),
            (ColumnType::Bool, "true", Value::Bool(true)),
            (
                ColumnType::Date,
                "2026-07-31",
                Value::Date("2026-07-31".into()),
            ),
            (
                ColumnType::Instant,
                "2026-07-31T10:07:31.221+02:00",
                Value::Instant("2026-07-31T08:07:31.221Z".into()),
            ),
            // A decomposed spelling reads as the composed variant.
            (status(), "cafe\u{301}", Value::Enum("caf\u{e9}".into())),
            (ColumnType::Text, " kept ", Value::Text(" kept ".into())),
        ] {
            assert_eq!(parse_scalar(&ty, text), Ok(expected), "{text:?}");
        }
    }

    #[test]
    fn format_writes_each_value_in_its_template() {
        let t = |s: &str| Value::Text(s.into());
        for (template, value, expected) in [
            // `{}` is the canonical text that `parse_scalar` reads back.
            ("{}", Value::Int(-7), t("-7")),
            ("{}", Value::Real(1.5e-7), t("1.5e-7")),
            ("{}", Value::Real(-0.0), t("0")),
            ("{}", Value::Bool(false), t("false")),
            ("{}", Value::Date("2026-07-31".into()), t("2026-07-31")),
            (
                "at {}",
                Value::Instant("2026-07-31T08:07:31.221Z".into()),
                t("at 2026-07-31T08:07:31.221Z"),
            ),
            ("[{}]", Value::Enum("ok".into()), t("[ok]")),
            ("{} items", t("five"), t("five items")),
            // Each spec.
            ("{:+}", Value::Int(3), t("+3")),
            ("{:5}", Value::Int(3), t("    3")),
            ("#{:03}", Value::Int(3), t("#003")),
            ("{:+}", Value::Real(0.5), t("+0.5")),
            ("{:6}", Value::Real(0.5), t("   0.5")),
            ("{:.2f} USD", Value::Real(12.345), t("12.35 USD")),
            ("{:.2e}", Value::Real(12345.678), t("1.23e+4")),
            (
                "{:%-d %B %Y}",
                Value::Date("2026-03-07".into()),
                t("7 March 2026"),
            ),
            (
                "{:%d/%m/%Y %H:%M:%S.%L%z}",
                Value::Instant("2026-07-31T08:07:31.221Z".into()),
                t("31/07/2026 08:07:31.221Z"),
            ),
            // Braces, and a joint renormalized to NFC.
            ("{{{}}}", Value::Int(1), t("{1}")),
            ("cafe{}", t("\u{301}!"), t("caf\u{e9}!")),
            // The markers pass through.
            ("{:.2f}", Value::Missing, Value::Missing),
            ("{}", Value::Invalid, Value::Invalid),
        ] {
            assert_eq!(
                format_value(template, value.clone()),
                Ok(expected),
                "{template} {value:?}"
            );
        }
    }

    #[test]
    fn parse_reads_each_type_in_its_template() {
        let t = |s: &str| Value::Text(s.into());
        let date = |s: &str| Value::Date(s.into());
        for (template, ty, text, expected) in [
            ("{}", ColumnType::Int, "-7", Value::Int(-7)),
            ("#{:03}", ColumnType::Int, "#007", Value::Int(7)),
            (
                "{:,} units",
                ColumnType::Int,
                "5,350,380 units",
                Value::Int(5_350_380),
            ),
            ("{}", ColumnType::Real, ".5", Value::Real(0.5)),
            ("{}", ColumnType::Real, "-5.", Value::Real(-5.0)),
            ("{} USD", ColumnType::Real, "1.50 USD", Value::Real(1.5)),
            ("{:.2f}%", ColumnType::Real, "12.35%", Value::Real(12.35)),
            ("{:,}", ColumnType::Real, "1,234.5", Value::Real(1234.5)),
            ("{:,}", ColumnType::Int, "5350380", Value::Int(5_350_380)),
            ("{}", ColumnType::Bool, "true", Value::Bool(true)),
            (
                "{:%d/%m/%Y}",
                ColumnType::Date,
                "07/03/2026",
                date("2026-03-07"),
            ),
            (
                "on {}",
                ColumnType::Date,
                "on 2026-03-07",
                date("2026-03-07"),
            ),
            (
                "{:%Y-%m-%d %H:%M%z}",
                ColumnType::Instant,
                "2026-07-31 10:07+02:00",
                Value::Instant("2026-07-31T08:07:00.000Z".into()),
            ),
            ("id-{}", ColumnType::Text, "id-a7", t("a7")),
            (
                "[{}]",
                status(),
                "[cafe\u{301}]",
                Value::Enum("caf\u{e9}".into()),
            ),
            // The markers pass through.
            ("{}", ColumnType::Int, "", Value::Invalid),
        ] {
            assert_eq!(
                parse_value(template, &ty, t(text)),
                Ok(expected),
                "{template} {text:?}"
            );
        }
        for marker in [Value::Missing, Value::Invalid] {
            assert_eq!(
                parse_value("{}", &ColumnType::Int, marker.clone()),
                Ok(marker)
            );
        }
    }

    #[test]
    fn parse_fails_on_a_text_outside_the_template() {
        for (template, ty, text) in [
            ("{}", ColumnType::Int, "3.0"),
            ("{}", ColumnType::Int, " 3"),
            ("{}", ColumnType::Int, "9223372036854775808"),
            ("{} km", ColumnType::Int, "3 mi"),
            ("{:03}", ColumnType::Int, "0123"),
            ("{:,}", ColumnType::Int, "5,35,380"),
            ("{}", ColumnType::Real, "1,5"),
            ("{}", ColumnType::Real, "."),
            ("{}", ColumnType::Real, "1e400"),
            ("{}e5", ColumnType::Real, "1e5"),
            ("{:.2f}", ColumnType::Real, "1.5"),
            ("{}", ColumnType::Bool, "True"),
            ("{:%d/%m/%Y}", ColumnType::Date, "30/02/2026"),
            ("{}", ColumnType::Instant, "2026-07-31T10:07:31"),
            ("[{}]", status(), "[sideways]"),
            ("{} km", ColumnType::Text, "3 km km"),
        ] {
            assert_eq!(
                parse_value(template, &ty, Value::Text(text.into())),
                Ok(Value::Invalid),
                "{template} {text:?}"
            );
        }
    }

    #[test]
    fn parse_reads_back_what_a_lossless_format_writes() {
        // ADR 0057 decision 6, second law, over each lossless spec.
        let cases: Vec<(&str, ColumnType, Vec<Value>)> = vec![
            (
                "{}",
                ColumnType::Int,
                vec![Value::Int(0), Value::Int(-7), Value::Int(i64::MIN)],
            ),
            (
                "{:+}",
                ColumnType::Int,
                vec![Value::Int(0), Value::Int(5), Value::Int(-5)],
            ),
            (
                "({:5})",
                ColumnType::Int,
                vec![Value::Int(42), Value::Int(-123_456)],
            ),
            (
                "{:03}",
                ColumnType::Int,
                vec![Value::Int(0), Value::Int(-7), Value::Int(12345)],
            ),
            (
                "{:,}",
                ColumnType::Int,
                vec![Value::Int(999), Value::Int(-1_234_567)],
            ),
            (
                "{} m",
                ColumnType::Real,
                vec![
                    Value::Real(0.1),
                    Value::Real(-300.0),
                    Value::Real(1.5e-7),
                    Value::Real(f64::MAX),
                ],
            ),
            (
                "{:+}",
                ColumnType::Real,
                vec![Value::Real(0.5), Value::Real(-2.5e30)],
            ),
            (
                "{:8}",
                ColumnType::Real,
                vec![Value::Real(1.25), Value::Real(1e21)],
            ),
            (
                "{:,}",
                ColumnType::Real,
                vec![Value::Real(1234.5), Value::Real(1e-7), Value::Real(1e21)],
            ),
            ("{}", ColumnType::Bool, vec![Value::Bool(false)]),
            (
                "{:%-d %B %Y}",
                ColumnType::Date,
                vec![
                    Value::Date("2026-03-07".into()),
                    Value::Date("2026-12-31".into()),
                ],
            ),
            (
                "{:%d/%m/%Y %H:%M:%S.%L%z}",
                ColumnType::Instant,
                vec![Value::Instant("2026-07-31T08:07:31.221Z".into())],
            ),
            // A text holding the literal after it ends there, so this law
            // holds for texts without it (ADR 0057 decision 1).
            ("<{}>", ColumnType::Text, vec![Value::Text("a < b".into())]),
            ("{}", status(), vec![Value::Enum("ok".into())]),
        ];
        for (template, ty, values) in cases {
            for v in values {
                let text = format_value(template, v.clone()).expect("formats");
                assert_eq!(
                    parse_value(template, &ty, text.clone()),
                    Ok(v),
                    "{template} {text:?}"
                );
            }
        }
    }

    #[test]
    fn a_text_outside_its_type_is_rejected_with_its_reason() {
        for (ty, text, needle) in [
            (ColumnType::Int, "3.0", "not an integer"),
            (ColumnType::Int, " 3", "not an integer"),
            (ColumnType::Int, "9223372036854775808", "too large"),
            (ColumnType::Real, "1,5", "not a number"),
            (ColumnType::Real, "1e400", "too large"),
            (ColumnType::Bool, "True", "neither `true` nor `false`"),
            (ColumnType::Date, "2026-02-30", "day out of range"),
            (ColumnType::Instant, "2026-07-31T10:07:31", "UTC offset"),
            (status(), "sideways", "declared variants"),
            (ColumnType::Text, "a\u{378}b", "U+0378"),
        ] {
            let e = parse_scalar(&ty, text).expect_err(text);
            assert!(e.contains(needle), "{text:?}: {e}");
        }
    }
}
