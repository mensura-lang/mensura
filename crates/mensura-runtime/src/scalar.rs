//! The canonical text of a scalar, by column type (ADR 0057 decision 4).
//!
//! One reader for every place a value arrives as text: a text-valued
//! field of the ingestion decoder, a command-line argument, and the cells
//! of the batch loader.  The grammar itself is `mensura_syntax::scalar`,
//! which the lexer shares; this module only dispatches on the column type
//! and supplies what needs the schema, an enum's variants.

use std::collections::BTreeMap;

use mensura_syntax::formatting::{Kind, Spec, Template};
use mensura_syntax::scalar::{
    NumberError, format_real, normalize_datetime, normalize_instant, parse_bool, parse_int,
    parse_real, validate_date,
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
        // A wall clock, normalized to fixed width; an offset is rejected
        // (ADR 0073).
        ColumnType::DateTime => normalize_datetime(text).map(Value::DateTime),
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
        Value::Text(s)
        | Value::Date(s)
        | Value::Instant(s)
        | Value::DateTime(s)
        | Value::Enum(s) => s.clone(),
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
    let t = Template::parse(template)?;
    if t.is_named() {
        return Err("`format` of a single value with named placeholders".into());
    }
    write_holes(&t, &[value])
}

/// `format template r` with named placeholders (ADR 0057 decision 2): each
/// placeholder's field of `fields` in its place.  The text is failed if any
/// of the template's fields is, otherwise missing if any is; fields the
/// template does not name are ignored.  `Err` only for a template or a
/// record the checker should have rejected.
pub fn format_record(template: &str, fields: &BTreeMap<String, Value>) -> Result<Value, String> {
    let t = Template::parse(template)?;
    let values = t
        .holes
        .iter()
        .map(|p| {
            let field = p.field.as_ref().ok_or("`format` of a record with `{}`")?;
            fields
                .get(field)
                .cloned()
                .ok_or_else(|| format!("`format` of a record without `.{field}`"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    write_holes(&t, &values)
}

/// Write `values[i]` into the `i`th placeholder of `t`, lifting the
/// markers: an unrepresentable value first, then a failed one, then a
/// missing one, passes through as the whole text.
fn write_holes(t: &Template, values: &[Value]) -> Result<Value, String> {
    let markers: [fn(&Value) -> bool; 3] = [
        |v| matches!(v, Value::Unrepresentable(_)),
        |v| matches!(v, Value::Invalid),
        |v| matches!(v, Value::Missing),
    ];
    for marker in markers {
        if let Some(v) = values.iter().find(|v| marker(v)) {
            return Ok(v.clone());
        }
    }
    let mut texts = Vec::with_capacity(values.len());
    for (p, value) in t.holes.iter().zip(values) {
        let kind = value_kind(value).expect("a present value");
        let text = match (Spec::parse(p.spec.as_deref(), kind)?, value) {
            (Spec::Canonical, _) => format_scalar(value).expect("a present value has a text"),
            (spec, Value::Int(n)) => spec.write_int(*n),
            (spec, Value::Real(x)) => spec.write_real(*x),
            (spec, Value::Date(d)) => spec.write_date(d),
            (spec, Value::Instant(i)) => spec.write_instant(i),
            (spec, Value::DateTime(dt)) => spec.write_datetime(dt),
            _ => return Err("`format` with a spec its value's type takes none of".into()),
        };
        texts.push(text);
    }
    Ok(Value::Text(t.fill(&texts)))
}

/// The placeholder kind of a present value.
fn value_kind(value: &Value) -> Option<Kind> {
    Some(match value {
        Value::Missing | Value::Invalid | Value::Unrepresentable(_) => return None,
        Value::Int(_) => Kind::Int,
        Value::Real(_) => Kind::Real,
        Value::Bool(_) => Kind::Bool,
        Value::Date(_) => Kind::Date,
        Value::Instant(_) => Kind::Instant,
        Value::DateTime(_) => Kind::DateTime,
        Value::Text(_) => Kind::Text,
        Value::Enum(_) | Value::OrderedEnum(_) => Kind::Enum,
    })
}

/// `parse[T!] template text` (ADR 0057 decision 2, ADR 0068): the value of
/// type `ty` the text holds in the template, or the failed value when the
/// text is outside the template's language.  A missing, failed, or
/// unrepresentable text passes through as it is.  `Err` only for a template
/// or a type the checker should have rejected.
pub fn parse_value(template: &str, ty: &ColumnType, text: Value) -> Result<Value, String> {
    let s = match text {
        Value::Missing | Value::Invalid | Value::Unrepresentable(_) => return Ok(text),
        Value::Text(s) => s,
        _ => return Err("`parse` of a value that is not a text".into()),
    };
    let t = Template::parse(template)?;
    if t.is_named() {
        return Err("`parse[T!]` with named placeholders".into());
    }
    let mut values = read_holes(&t, std::slice::from_ref(ty), &s)?;
    Ok(values.pop().expect("one placeholder"))
}

/// `parse[.f: F!, ...] template text`, the record form (ADR 0057 decision
/// 2): each field of `fields` read from its named placeholder.  A field is
/// the failed value unless the one pass got through the literal text after
/// its placeholder (and through the end of the text for the last one), so
/// the failed fields are a suffix in template order.  The checker admits a
/// total text only; an unrepresentable one makes every field so.  `Err`
/// only for a template or fields the checker should have rejected.
pub fn parse_record(
    template: &str,
    fields: &[(String, ColumnType)],
    text: Value,
) -> Result<BTreeMap<String, Value>, String> {
    let t = Template::parse(template)?;
    let types = t
        .holes
        .iter()
        .map(|p| {
            let field = p.field.as_ref().ok_or("record `parse` with `{}`")?;
            fields
                .iter()
                .find(|(name, _)| name == field)
                .map(|(_, ty)| ty.clone())
                .ok_or_else(|| format!("record `parse` without `.{field}`"))
        })
        .collect::<Result<Vec<_>, String>>()?;
    let values = match text {
        Value::Text(s) => read_holes(&t, &types, &s)?,
        Value::Unrepresentable(_) => vec![text; types.len()],
        _ => return Err("record `parse` of a text that is not total".into()),
    };
    Ok(t.holes
        .iter()
        .zip(values)
        .map(|(p, v)| (p.field.clone().expect("named"), v))
        .collect())
}

/// Read each placeholder of `t` from `s` as `types[i]`: its value where the
/// one pass confirmed it, the failed value from the first mismatch on.
fn read_holes(t: &Template, types: &[ColumnType], s: &str) -> Result<Vec<Value>, String> {
    let mut specs = Vec::with_capacity(types.len());
    for (p, ty) in t.holes.iter().zip(types) {
        let kind = column_kind(ty).ok_or("`parse` into a quantity")?;
        specs.push(Spec::parse(p.spec.as_deref(), kind)?);
    }
    let text_like = |i: usize| matches!(types[i], ColumnType::Text | ColumnType::Enum { .. });
    let read = |i: usize, x: &str| read_one(&specs[i], &types[i], x);
    let confirmed = t.scan(s, text_like, |i, x| read(i, x).is_some());
    let mut values: Vec<Value> = confirmed
        .iter()
        .enumerate()
        .map(|(i, x)| read(i, x).expect("the pass confirmed it"))
        .collect();
    values.resize(types.len(), Value::Invalid);
    Ok(values)
}

/// The value of type `ty` the whole text `x` is under `spec`, if any.
fn read_one(spec: &Spec, ty: &ColumnType, x: &str) -> Option<Value> {
    match ty {
        ColumnType::Int => spec.read_int(x).map(Value::Int),
        ColumnType::Real => spec.read_real(x).map(Value::Real),
        ColumnType::Bool => parse_bool(x).map(Value::Bool),
        ColumnType::Date => spec.read_date(x).map(Value::Date),
        ColumnType::Instant => spec.read_instant(x).map(Value::Instant),
        ColumnType::DateTime => spec.read_datetime(x).map(Value::DateTime),
        ColumnType::Text => Some(Value::Text(unicode::to_nfc(x))),
        ColumnType::Enum {
            variants, ordered, ..
        } => {
            let x = unicode::to_nfc(x);
            if !variants.contains(&x) {
                None
            } else if *ordered {
                crate::value::OrderedEnum::new(variants.clone().into(), &x).map(Value::OrderedEnum)
            } else {
                Some(Value::Enum(x))
            }
        }
        ColumnType::Quantity(_) => None,
    }
}

/// The placeholder kind of a type `parse` reads, `None` for a quantity.
fn column_kind(ty: &ColumnType) -> Option<Kind> {
    Some(match ty {
        ColumnType::Int => Kind::Int,
        ColumnType::Real => Kind::Real,
        ColumnType::Bool => Kind::Bool,
        ColumnType::Date => Kind::Date,
        ColumnType::Instant => Kind::Instant,
        ColumnType::DateTime => Kind::DateTime,
        ColumnType::Text => Kind::Text,
        ColumnType::Enum { .. } => Kind::Enum,
        ColumnType::Quantity(_) => return None,
    })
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
            // A wall clock, with `T` or a space, stored canonical.
            (
                ColumnType::DateTime,
                "2026-07-31 10:07:00",
                Value::DateTime("2026-07-31T10:07:00.000".into()),
            ),
            (
                ColumnType::DateTime,
                "2026-07-31T10:07:31.2",
                Value::DateTime("2026-07-31T10:07:31.200".into()),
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
            // A wall clock, a partial date, and a two-digit year.
            (
                "{}",
                Value::DateTime("2026-07-31T10:07:00.000".into()),
                t("2026-07-31T10:07:00.000"),
            ),
            (
                "{:%H:%M}",
                Value::DateTime("2026-07-31T10:07:00.000".into()),
                t("10:07"),
            ),
            ("{:%Y-%m}", Value::Date("2026-07-31".into()), t("2026-07")),
            (
                "{:%d/%m/%y}",
                Value::Date("1969-07-20".into()),
                t("20/07/69"),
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
            (
                "{}",
                ColumnType::Instant,
                "2026-07-31 10:07:31+02:00",
                Value::Instant("2026-07-31T08:07:31.000Z".into()),
            ),
            (
                "{:%d/%m/%y %H:%M}",
                ColumnType::DateTime,
                "31/07/26 10:07",
                Value::DateTime("2026-07-31T10:07:00.000".into()),
            ),
            (
                "{}",
                ColumnType::DateTime,
                "2026-07-31 10:07:31",
                Value::DateTime("2026-07-31T10:07:31.000".into()),
            ),
            (
                "{:%m/%d/%y}",
                ColumnType::Date,
                "07/20/69",
                date("1969-07-20"),
            ),
            (
                "{:%m/%d/%y}",
                ColumnType::Date,
                "07/20/68",
                date("2068-07-20"),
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
            ("{}", ColumnType::DateTime, "2026-07-31T10:07:31Z"),
            ("{:%d/%m/%y %H:%M}", ColumnType::DateTime, "29/02/01 10:07"),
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

    fn record(fields: &[(&str, Value)]) -> BTreeMap<String, Value> {
        fields
            .iter()
            .map(|(f, v)| (f.to_string(), v.clone()))
            .collect()
    }

    #[test]
    fn format_writes_each_field_in_its_placeholder() {
        // ADR 0057 decision 2: each named placeholder takes its field,
        // with its own spec; other fields are not read.
        let row = record(&[
            ("city", Value::Text("Lyon".into())),
            ("temp", Value::Real(21.456)),
            ("n", Value::Int(7)),
            ("on", Value::Date("2026-03-07".into())),
            ("unused", Value::Missing),
        ]);
        let t = |s: &str| Value::Text(s.into());
        for (template, expected) in [
            ("{.city}: {.temp:.1f} C", t("Lyon: 21.5 C")),
            ("#{.n:03} {.city}", t("#007 Lyon")),
            ("{.on:%-d %b %Y} ({.n})", t("7 Mar 2026 (7)")),
            ("{{{.city}}}", t("{Lyon}")),
        ] {
            assert_eq!(format_record(template, &row), Ok(expected), "{template}");
        }
        // The text is failed if any field is, otherwise missing if any is.
        let mixed = record(&[
            ("a", Value::Int(1)),
            ("m", Value::Missing),
            ("f", Value::Invalid),
        ]);
        for (template, expected) in [
            ("{.a} {.m}", Value::Missing),
            ("{.m} {.f}", Value::Invalid),
            ("{.f} {.m}", Value::Invalid),
            ("{.a}", t("1")),
        ] {
            assert_eq!(format_record(template, &mixed), Ok(expected), "{template}");
        }
    }

    #[test]
    fn record_parse_fails_a_suffix_of_its_fields() {
        // ADR 0057 decision 2: a field is valid once the pass got through
        // the literal after it, and through the end for the last one.
        let fields = vec![
            ("price".to_string(), ColumnType::Real),
            ("qty".to_string(), ColumnType::Int),
        ];
        let template = "{.price} USD x {.qty}";
        for (text, price, qty) in [
            ("12.5 USD x 3", Value::Real(12.5), Value::Int(3)),
            ("12 EUR x 3", Value::Invalid, Value::Invalid),
            ("12 USD x 3 and more", Value::Real(12.0), Value::Invalid),
            ("12 USD x three", Value::Real(12.0), Value::Invalid),
            ("x USD x 3", Value::Invalid, Value::Invalid),
        ] {
            assert_eq!(
                parse_record(template, &fields, Value::Text(text.into())),
                Ok(record(&[("price", price), ("qty", qty)])),
                "{text:?}"
            );
        }
        // An enum's text ends at its literal and must be a variant; a
        // `text` takes everything up to the literal's first occurrence.
        let fields = vec![
            ("s".to_string(), status()),
            ("note".to_string(), ColumnType::Text),
        ];
        for (text, s, note) in [
            (
                "[ok] fine",
                Value::Enum("ok".into()),
                Value::Text("fine".into()),
            ),
            ("[nope] fine", Value::Invalid, Value::Invalid),
            (
                "[ok] ] x",
                Value::Enum("ok".into()),
                Value::Text("] x".into()),
            ),
        ] {
            assert_eq!(
                parse_record("[{.s}] {.note}", &fields, Value::Text(text.into())),
                Ok(record(&[("s", s), ("note", note)])),
                "{text:?}"
            );
        }
    }

    #[test]
    fn record_parse_reads_back_what_format_writes() {
        // ADR 0057 decision 6 over the record form: both laws, on a
        // lossless template.
        let template = "{.who}: {.n:,} on {.on:%d/%m/%Y}, {.x:+}";
        let fields = vec![
            ("who".to_string(), ColumnType::Text),
            ("n".to_string(), ColumnType::Int),
            ("on".to_string(), ColumnType::Date),
            ("x".to_string(), ColumnType::Real),
        ];
        for row in [
            record(&[
                ("who", Value::Text("pump 3".into())),
                ("n", Value::Int(-1_234_567)),
                ("on", Value::Date("2026-12-31".into())),
                ("x", Value::Real(-0.25)),
            ]),
            record(&[
                ("who", Value::Text(String::new())),
                ("n", Value::Int(0)),
                ("on", Value::Date("2026-01-01".into())),
                ("x", Value::Real(1e21)),
            ]),
        ] {
            let Ok(Value::Text(text)) = format_record(template, &row) else {
                panic!("formats");
            };
            assert_eq!(
                parse_record(template, &fields, Value::Text(text.clone())),
                Ok(row.clone()),
                "{text:?}"
            );
            let back = parse_record(template, &fields, Value::Text(text.clone())).expect("reads");
            assert_eq!(
                format_record(template, &back),
                Ok(Value::Text(text.clone()))
            );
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
            (
                ColumnType::DateTime,
                "2026-07-31T10:07:31Z",
                "read it as an `instant`",
            ),
            (ColumnType::DateTime, "2026-07-31 24:00:00", "out of range"),
            (ColumnType::DateTime, "2026-07-31", "not a date and time"),
            (status(), "sideways", "declared variants"),
            (ColumnType::Text, "a\u{378}b", "U+0378"),
        ] {
            let e = parse_scalar(&ty, text).expect_err(text);
            assert!(e.contains(needle), "{text:?}: {e}");
        }
    }
}
