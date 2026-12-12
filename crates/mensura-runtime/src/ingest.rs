//! The typed ingestion decoder (`docs/toolkit/05-ingestion.md`, ADR 0034).
//!
//! A **record** is a name-keyed map of field name to scalar value.  Decoding
//! checks it against a resolved [`Schema`] and produces a [`Row`] in the
//! table's column order.  The decoder is deliberately independent of any
//! wire format: it knows how a record maps onto a schema, not how the record
//! arrived.  JSON Lines is the encoding `mensura ingest` reads from a local
//! file (see [`decode_jsonl`]), and the transports of M7 become further
//! callers rather than rewrites
//! (`docs/decisions/0006-transport-agnostic-surface.md`).

use std::collections::BTreeMap;
use std::fmt;

use mensura_types::{ColumnType, Schema, TableShape};

use crate::value::{Row, Value};

/// One scalar as it arrives, before it is checked against a column type.
///
/// This is the format-neutral vocabulary every adapter targets: a JSON
/// number, an MQTT payload field, and a GraphQL argument all reduce to one
/// of these, so the type rules below are written once.
#[derive(Clone, Debug, PartialEq)]
pub enum Scalar {
    Text(String),
    Int(i64),
    Real(f64),
    Bool(bool),
    /// An explicit null: the field was present and empty.  Accepted only
    /// where the column is optional, exactly as an absent field is.
    Null,
}

impl Scalar {
    fn what(&self) -> &'static str {
        match self {
            Scalar::Text(_) => "a string",
            Scalar::Int(_) => "an integer",
            Scalar::Real(_) => "a number",
            Scalar::Bool(_) => "a boolean",
            Scalar::Null => "null",
        }
    }
}

/// A name-keyed record: what one row looks like before it is typed.
pub type Record = BTreeMap<String, Scalar>;

/// Why a record could not be decoded.  Carries the record's position in its
/// batch (1-based) so a report names the offending line rather than the
/// failing statement.
#[derive(Clone, Debug, PartialEq)]
pub struct IngestError {
    /// 1-based position of the record within the batch.
    pub record: usize,
    pub message: String,
}

impl fmt::Display for IngestError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "record {}: {}", self.record, self.message)
    }
}

impl std::error::Error for IngestError {}

/// Decode one record against `schema`, producing a row in column order.
///
/// `at` is the record's 1-based position, used only for diagnostics.
pub fn decode_record(schema: &Schema, record: &Record, at: usize) -> Result<Row, IngestError> {
    let err = |message: String| IngestError {
        record: at,
        message,
    };

    // Field names match column names after NFC, as identifiers are NFC
    // (ADR 0054, amendment 2); two keys equal after it name one field twice.
    let mut normalized = Record::new();
    for (name, value) in record {
        let key = mensura_syntax::unicode::to_nfc(name);
        if normalized.insert(key, value.clone()).is_some() {
            return Err(err(format!(
                "field `{name}` appears twice once normalized to NFC"
            )));
        }
    }
    let record = &normalized;

    // The column set is closed, so an unrecognized field is an error rather
    // than something to drop: a typo'd field name is exactly the class of
    // mistake silence would hide (ADR 0034 decision 3).
    for name in record.keys() {
        if !schema.columns.iter().any(|c| &c.name == name) {
            let known: Vec<&str> = schema.columns.iter().map(|c| c.name.as_str()).collect();
            return Err(err(format!(
                "unknown field `{name}` for `{}`; its columns are {}",
                schema.store,
                known.join(", ")
            )));
        }
    }

    let mut row = Vec::with_capacity(schema.columns.len());
    for col in &schema.columns {
        let value = match record.get(&col.name) {
            None | Some(Scalar::Null) => {
                if col.optional {
                    Value::Missing
                } else {
                    let why = if record.contains_key(&col.name) {
                        "is null"
                    } else {
                        "is missing"
                    };
                    return Err(err(format!(
                        "field `{}` {why}, but the column is not optional",
                        col.name
                    )));
                }
            }
            Some(scalar) => decode_scalar(scalar, &col.ty).map_err(|e| {
                err(match e {
                    ScalarError::Expected(expected) => format!(
                        "field `{}`: expected {expected}, found {}",
                        col.name,
                        scalar.what()
                    ),
                    ScalarError::Invalid(why) => format!("field `{}`: {why}", col.name),
                })
            })?,
        };
        row.push(value);
    }
    Ok(row)
}

/// Decode a whole batch, stopping at the first bad record.  The batch is
/// applied as one transaction (ADR 0034 decision 4), so a partial decode is
/// never useful.
pub fn decode_records(schema: &Schema, records: &[Record]) -> Result<Vec<Row>, IngestError> {
    records
        .iter()
        .enumerate()
        .map(|(i, r)| decode_record(schema, r, i + 1))
        .collect()
}

/// Why one scalar failed its column type: the column wanted a different
/// kind of scalar, or the text was the right kind but invalid for its
/// domain (a rejected timestamp, ADR 0036).
enum ScalarError {
    Expected(&'static str),
    Invalid(String),
}

/// Check one scalar against a column type.
///
/// A type that travels as text is read by the shared scalar grammar
/// (ADR 0057 decision 4).  A typed payload still says what kind of scalar
/// it carries, so a number sent as a string is a mistake worth naming.
fn decode_scalar(scalar: &Scalar, ty: &ColumnType) -> Result<Value, ScalarError> {
    use ScalarError::{Expected, Invalid};
    let text = |expected| match scalar {
        Scalar::Text(s) => crate::scalar::parse_scalar(ty, s).map_err(Invalid),
        _ => Err(Expected(expected)),
    };
    match ty {
        ColumnType::Text => text("a string"),
        ColumnType::Int => match scalar {
            Scalar::Int(n) => Ok(Value::Int(*n)),
            _ => Err(Expected("an integer")),
        },
        // The column names the type, so an integer-spelled number is a
        // real here, rounded to the nearest one (ADR 0057 decision 8).
        ColumnType::Real | ColumnType::Quantity(_) => match scalar {
            Scalar::Real(x) => Ok(Value::Real(*x)),
            Scalar::Int(n) => Ok(Value::Real(*n as f64)),
            _ => Err(Expected("a number")),
        },
        ColumnType::Bool => match scalar {
            Scalar::Bool(b) => Ok(Value::Bool(*b)),
            _ => Err(Expected("a boolean")),
        },
        ColumnType::Date => text("a date string"),
        ColumnType::Instant => text("an RFC 3339 timestamp string"),
        ColumnType::DateTime => text("a date and time string"),
        ColumnType::Enum { .. } => text("a string naming an enum variant"),
    }
}

/// Read a JSON Lines batch into records: one JSON object per line, blank
/// lines skipped (ADR 0034 decision 4).
///
/// Line-oriented so a large batch streams and a malformed record is
/// localized; the schema is already the contract, so no schema negotiation
/// is needed.  This is an adapter over [`decode_record`], not part of it.
pub fn read_jsonl(src: &str) -> Result<Vec<Record>, IngestError> {
    let mut out = Vec::new();
    // Count every line so a diagnostic points at the file, not at the index
    // among non-blank lines.
    for (i, line) in src.lines().enumerate() {
        let at = i + 1;
        if line.trim().is_empty() {
            continue;
        }
        let err = |message: String| IngestError {
            record: at,
            message,
        };
        let parsed: serde_json::Value =
            serde_json::from_str(line).map_err(|e| err(format!("invalid JSON ({e})")))?;
        let serde_json::Value::Object(fields) = parsed else {
            return Err(err("expected a JSON object".to_string()));
        };
        let mut record = Record::new();
        for (name, v) in fields {
            record.insert(
                name.clone(),
                json_scalar(&v).ok_or_else(|| {
                    err(format!(
                        "field `{name}`: expected a scalar, found an array or object"
                    ))
                })?,
            );
        }
        out.push(record);
    }
    Ok(out)
}

/// Decode a JSON Lines batch against `schema`, in one step.
pub fn decode_jsonl(schema: &Schema, src: &str) -> Result<Vec<Row>, IngestError> {
    let records = read_jsonl(src)?;
    decode_records(schema, &records)
}

/// Encode one stored row as a name-keyed JSON record: the decoder's inverse
/// (ADR 0045 decision 7).  An instant is its normalized UTC form, a
/// dimensioned value its base-unit magnitude, an enum its variant literal,
/// a compound component its dotted name, and a missing value `null`, so a
/// record read from a table re-ingests into a table of the same schema.
/// Fields follow the table's column order.
pub fn encode_record(table: &TableShape, row: &Row) -> serde_json::Map<String, serde_json::Value> {
    let mut out = serde_json::Map::new();
    for (col, value) in table.columns.iter().zip(row) {
        out.insert(col.name.clone(), encode_value(value));
    }
    out
}

/// Encode a scan of `table` as a JSON array of records, in the scan's
/// order.
pub fn encode_rows(table: &TableShape, rows: &[Row]) -> serde_json::Value {
    serde_json::Value::Array(
        rows.iter()
            .map(|row| serde_json::Value::Object(encode_record(table, row)))
            .collect(),
    )
}

fn encode_value(value: &Value) -> serde_json::Value {
    use serde_json::Value as Json;
    match value {
        Value::Text(s)
        | Value::Date(s)
        | Value::Instant(s)
        | Value::DateTime(s)
        | Value::Enum(s) => Json::String(s.clone()),
        Value::OrderedEnum(e) => Json::String(e.text().to_string()),
        Value::Int(n) => Json::from(*n),
        // A `real` is always finite (issue #134), so JSON can say every one.
        Value::Real(x) => Json::from(*x),
        Value::Bool(b) => Json::Bool(*b),
        // No row holds a failed or unrepresentable value, so these arms
        // are for exhaustiveness only.
        Value::Missing | Value::Invalid | Value::Unrepresentable(_) => Json::Null,
    }
}

fn json_scalar(v: &serde_json::Value) -> Option<Scalar> {
    Some(match v {
        serde_json::Value::Null => Scalar::Null,
        serde_json::Value::Bool(b) => Scalar::Bool(*b),
        // A JSON number is `int` only when it is written without a fraction
        // or exponent, which keeps ADR 0014's split visible in the payload.
        serde_json::Value::Number(n) => match n.as_i64() {
            Some(i) if !n.to_string().contains(['.', 'e', 'E']) => Scalar::Int(i),
            _ => Scalar::Real(n.as_f64()?),
        },
        serde_json::Value::String(s) => Scalar::Text(s.clone()),
        serde_json::Value::Array(_) | serde_json::Value::Object(_) => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn schema(src: &str, table: &str) -> Schema {
        let tokens = mensura_syntax::tokenize(src).expect("should lex");
        let program = mensura_syntax::parse(&tokens).expect("should parse");
        mensura_types::resolve(&program)
            .expect("should resolve")
            .schemas
            .into_iter()
            .find(|s| s.store == table)
            .unwrap_or_else(|| panic!("no table named {table}"))
    }

    const EVERY_TYPE: &str = r#"
        unit K { id: text }
        enum Status { "ok" "bad" }
        registry rows {
          unit { K }
          attr {
            count:  int
            ratio:  real
            flag:   bool
            day:    date
            at:     instant
            status: Status
            note:   text?
          }
        }
    "#;

    fn full_record() -> Record {
        Record::from([
            ("id".into(), Scalar::Text("k-1".into())),
            ("count".into(), Scalar::Int(3)),
            ("ratio".into(), Scalar::Real(0.5)),
            ("flag".into(), Scalar::Bool(true)),
            ("day".into(), Scalar::Text("2026-07-31".into())),
            (
                "at".into(),
                Scalar::Text("2026-07-31T10:07:31.221+02:00".into()),
            ),
            ("status".into(), Scalar::Text("ok".into())),
            ("note".into(), Scalar::Text("hi".into())),
        ])
    }

    /// The encoder is the decoder's inverse (ADR 0045 decision 7): a
    /// record read from a table re-ingests into a table of the same
    /// schema, and a second encoding is byte-identical.
    #[test]
    fn encoding_round_trips_through_the_decoder() {
        let schema = schema(EVERY_TYPE, "rows");
        let shape = schema.shape();
        let row = decode_record(&schema, &full_record(), 1).expect("decodes");
        let encoded = serde_json::Value::Object(encode_record(&shape, &row));
        // The instant comes out in its normalized UTC form.
        assert_eq!(
            encoded,
            serde_json::json!({
                "id": "k-1", "count": 3, "ratio": 0.5, "flag": true,
                "day": "2026-07-31", "at": "2026-07-31T08:07:31.221Z",
                "status": "ok", "note": "hi",
            })
        );
        let again = decode_jsonl(&schema, &encoded.to_string()).expect("re-ingests");
        assert_eq!(again, vec![row.clone()]);
        // A missing optional encodes as `null` and decodes back to missing.
        let mut absent = row;
        absent[7] = Value::Missing;
        let encoded = encode_rows(&shape, &[absent.clone()]);
        assert_eq!(encoded[0]["note"], serde_json::Value::Null, "{encoded}");
        let line = encoded[0].to_string();
        assert_eq!(
            decode_jsonl(&schema, &line).expect("re-ingests"),
            vec![absent]
        );
    }

    #[test]
    fn decodes_every_column_type_in_column_order() {
        let s = schema(EVERY_TYPE, "rows");
        let row = decode_record(&s, &full_record(), 1).expect("decodes");
        assert_eq!(
            row,
            vec![
                Value::Text("k-1".into()),
                Value::Int(3),
                Value::Real(0.5),
                Value::Bool(true),
                Value::Date("2026-07-31".into()),
                // The zoned payload lands normalized to fixed-width UTC
                // (ADR 0036 decision 7).
                Value::Instant("2026-07-31T08:07:31.221Z".into()),
                Value::Enum("ok".into()),
                Value::Text("hi".into()),
            ]
        );
    }

    #[test]
    fn an_absent_optional_is_missing_and_an_explicit_null_is_too() {
        let s = schema(EVERY_TYPE, "rows");
        let mut absent = full_record();
        absent.remove("note");
        assert_eq!(
            decode_record(&s, &absent, 1).unwrap().last(),
            Some(&Value::Missing)
        );

        let mut null = full_record();
        null.insert("note".into(), Scalar::Null);
        assert_eq!(
            decode_record(&s, &null, 1).unwrap().last(),
            Some(&Value::Missing)
        );
    }

    /// Decode-or-reject (ADR 0034): each bad field is refused, naming the
    /// record and what was wrong.  `None` removes the field.  The full
    /// The column names the type, so the spelling need not (ADR 0057
    /// decision 8): JSON `300` and `300.0` are the same real.
    #[test]
    fn an_integer_spelled_number_reads_into_a_real_column() {
        let s = schema(EVERY_TYPE, "rows");
        let ratio = s.columns.iter().position(|c| c.name == "ratio").unwrap();
        let read = |json: &str| {
            let line = format!(
                r#"{{"id":"k","count":1,"ratio":{json},"flag":true,"day":"2026-07-31","at":"2026-07-31T10:00:00Z","status":"ok"}}"#
            );
            decode_jsonl(&s, &line).expect(json)[0][ratio].clone()
        };
        assert_eq!(read("300"), Value::Real(300.0));
        assert_eq!(read("300"), read("300.0"));
        // An integer too large to be exact rounds, as any decimal does.
        assert_eq!(
            read("9007199254740993"),
            Value::Real(9_007_199_254_740_992.0)
        );
    }

    #[test]
    fn field_names_match_after_nfc() {
        let s = schema(
            "unit K { id: text }\nregistry r { unit { K } attr { caf\u{e9}: int } }",
            "r",
        );
        let r = Record::from([
            ("id".into(), Scalar::Text("k".into())),
            ("cafe\u{301}".into(), Scalar::Int(1)),
        ]);
        decode_record(&s, &r, 1).expect("decodes");
        let mut twice = r.clone();
        twice.insert("caf\u{e9}".into(), Scalar::Int(2));
        let e = decode_record(&s, &twice, 1).expect_err("twice");
        assert!(e.message.contains("appears twice"), "{e:?}");
    }

    /// date and instant rules are tested in `temporal.rs`.
    #[test]
    fn a_bad_field_is_rejected_with_its_reason() {
        let s = schema(EVERY_TYPE, "rows");
        for (case, field, value, needles) in [
            (
                "missing required",
                "count",
                None,
                &["`count`", "not optional"][..],
            ),
            // The column set is closed: a typo must not be dropped.
            (
                "unknown field",
                "kelvon",
                Some(Scalar::Real(300.0)),
                &["unknown field `kelvon`"],
            ),
            (
                "bad enum variant",
                "status",
                Some(Scalar::Text("sideways".into())),
                &["declared variants"],
            ),
            (
                "text for a real",
                "ratio",
                Some(Scalar::Text("0.5".into())),
                &["`ratio`", "expected a number"],
            ),
            (
                "malformed date",
                "day",
                Some(Scalar::Text("2026-02-30".into())),
                &["`day`", "day out of range"],
            ),
            (
                "naive instant",
                "at",
                Some(Scalar::Text("2026-07-31T10:07:31.221".into())),
                &["`at`", "missing UTC offset"],
            ),
        ] {
            let mut r = full_record();
            match value {
                Some(v) => r.insert(field.into(), v),
                None => r.remove(field),
            };
            let e = decode_record(&s, &r, 7)
                .err()
                .unwrap_or_else(|| panic!("{case}: should be rejected"));
            assert_eq!(e.record, 7, "{case}");
            for needle in needles {
                assert!(e.message.contains(needle), "{case}: {e}");
            }
        }
    }

    const ACCENTED: &str = "
        unit Shop { name: text }
        enum Kind { \"caf\u{e9}\" \"bar\" }
        registry shops {
          unit { Shop }
          attr { kind: Kind  note: text? }
        }
    ";

    fn shop(name: &str, kind: &str) -> Record {
        Record::from([
            ("name".into(), Scalar::Text(name.into())),
            ("kind".into(), Scalar::Text(kind.into())),
        ])
    }

    #[test]
    fn composed_and_decomposed_payloads_decode_to_the_same_row_and_key() {
        let s = schema(ACCENTED, "shops");
        let composed = decode_record(&s, &shop("Jos\u{e9}", "caf\u{e9}"), 1).unwrap();
        let decomposed = decode_record(&s, &shop("Jose\u{301}", "cafe\u{301}"), 2).unwrap();
        assert_eq!(composed, decomposed);
        // The key column holds the composed spelling.
        assert_eq!(composed[0], Value::Text("Jos\u{e9}".into()));
        assert_eq!(composed[1], Value::Enum("caf\u{e9}".into()));
    }

    #[test]
    fn an_unassigned_code_point_is_rejected_naming_field_and_code_point() {
        let s = schema(ACCENTED, "shops");
        let mut r = shop("ok", "bar");
        r.insert("note".into(), Scalar::Text("a\u{378}b".into()));
        let e = decode_record(&s, &r, 1).expect_err("unassigned");
        assert!(e.message.contains("field `note`"), "{e}");
        assert!(e.message.contains("U+0378"), "{e}");
        assert!(e.message.contains("unassigned"), "{e}");
        // A noncharacter is unassigned, in a key or an enum value as well.
        let e = decode_record(&s, &shop("\u{FFFE}", "bar"), 1).expect_err("noncharacter");
        assert!(e.message.contains("field `name`"), "{e}");
        assert!(e.message.contains("U+FFFE"), "{e}");
        let e = decode_record(&s, &shop("ok", "bar\u{FDD0}"), 1).expect_err("in enum");
        assert!(e.message.contains("U+FDD0"), "{e}");
    }

    #[test]
    fn a_private_use_code_point_is_accepted() {
        let s = schema(ACCENTED, "shops");
        let row = decode_record(&s, &shop("\u{E000}\u{F0000}", "bar"), 1).unwrap();
        assert_eq!(row[0], Value::Text("\u{E000}\u{F0000}".into()));
    }

    #[test]
    fn a_dotted_compound_column_is_addressed_by_its_path() {
        // ADR 0032: a flattened unit-reference field is one column named by
        // its access path, and the payload uses that same name.
        let src = r#"
            unit Machine { serial: text }
            unit Event { machine: Machine  at: date }
            store machines { unit { Machine } attr { commissioned: date } }
            registry events {
              unit { Event }
              domain { machine: machines }
              attr { note: text }
            }
        "#;
        let s = schema(src, "events");
        let r = Record::from([
            ("machine.serial".into(), Scalar::Text("m-01".into())),
            ("at".into(), Scalar::Text("2026-07-31".into())),
            ("note".into(), Scalar::Text("swap".into())),
        ]);
        assert_eq!(
            decode_record(&s, &r, 1).expect("decodes"),
            vec![
                Value::Text("m-01".into()),
                Value::Date("2026-07-31".into()),
                Value::Text("swap".into()),
            ]
        );
    }

    #[test]
    fn jsonl_reads_a_batch_and_skips_blank_lines() {
        let s = schema(EVERY_TYPE, "rows");
        let src = "\
{\"id\":\"k-1\",\"count\":1,\"ratio\":0.5,\"flag\":true,\"day\":\"2026-07-31\",\"at\":\"2026-07-31T08:00:00Z\",\"status\":\"ok\",\"note\":null}

{\"id\":\"k-2\",\"count\":2,\"ratio\":1.5,\"flag\":false,\"day\":\"2026-08-01\",\"at\":\"2026-08-01T08:00:00Z\",\"status\":\"bad\",\"note\":\"x\"}
";
        let rows = decode_jsonl(&s, src).expect("decodes");
        assert_eq!(rows.len(), 2);
        assert_eq!(rows[0][0], Value::Text("k-1".into()));
        assert_eq!(rows[0][7], Value::Missing);
        assert_eq!(rows[1][6], Value::Enum("bad".into()));
    }

    #[test]
    fn jsonl_reports_the_source_line_of_a_bad_record() {
        let s = schema(EVERY_TYPE, "rows");
        let src = "\
{\"id\":\"k-1\",\"count\":1,\"ratio\":0.5,\"flag\":true,\"day\":\"2026-07-31\",\"status\":\"ok\"}
not json
";
        let e = decode_jsonl(&s, src).expect_err("bad line");
        assert_eq!(e.record, 2, "{e}");
        assert!(e.message.contains("invalid JSON"), "{e}");
    }

    #[test]
    fn jsonl_rejects_a_nested_value() {
        let s = schema(EVERY_TYPE, "rows");
        let e = decode_jsonl(&s, "{\"id\": {\"nested\": 1}}\n").expect_err("nested");
        assert!(e.message.contains("expected a scalar"), "{e}");
    }
}
