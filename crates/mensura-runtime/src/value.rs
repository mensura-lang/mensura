//! The runtime value model (`docs/toolkit/04-processing-layer.md`).
//!
//! The evaluator and the storage boundary share one representation of typed
//! rows, mirroring the boundary IR's `ColumnType` (ADR 0014).  A [`Row`] is
//! positional: its values follow the table's column order (key columns
//! first, then attributes).

use std::sync::Arc;

/// A single runtime value.  `Missing` is the runtime image of ADR 0010's
/// optional (`?`) values and round-trips with SQL `NULL`; the checker
/// guarantees a total column never holds it.
#[derive(Clone, Debug, PartialEq)]
pub enum Value {
    Text(String),
    Int(i64),
    Real(f64),
    Bool(bool),
    /// ISO 8601 (`YYYY-MM-DD`), as stored.
    Date(String),
    /// RFC 3339 in the normalized fixed-width UTC form
    /// `YYYY-MM-DDTHH:MM:SS.sssZ` (ADR 0036 decision 7): one zone and one
    /// width, so lexicographic order is chronological order.
    Instant(String),
    /// A civil wall-clock reading in the fixed-width form
    /// `YYYY-MM-DDTHH:MM:SS.sss`, no zone (ADR 0073), so lexicographic
    /// order is the clock's order.
    DateTime(String),
    /// The variant literal of a named enum.
    Enum(String),
    /// A variant of an `ordered` enum inside the evaluator, carrying its
    /// declaration position so every comparison orders by that position
    /// and never by the text (ADR 0055 decision 4).  The evaluator ranks a
    /// store's values on the way in and hands [`Value::Enum`] text back
    /// out, so storage and the wire only ever see the variant text.
    OrderedEnum(OrderedEnum),
    Missing,
    /// The failed value of ADR 0056: the runtime image of the `!` marker.
    /// It exists only inside the evaluator: the checker discharges every
    /// `!` before a row is built, so no row, storage, or wire value is it.
    Invalid,
    /// An unrepresentable result (ADR 0060 decision 1), carrying the
    /// reason.  Evaluator-only, like `Invalid`: it absorbs through every
    /// operation, `try` turns it into `Invalid`, and a view output that
    /// holds it is dropped and reported before anything is stored.
    Unrepresentable(Arc<str>),
}

impl Value {
    /// An unrepresentable result with this reason.
    pub fn unrepresentable(reason: impl Into<String>) -> Value {
        Value::Unrepresentable(reason.into().into())
    }
}

/// A variant of an `ordered` enum: the enum's variants in declaration order
/// and this value's index among them, which is its rank.
#[derive(Clone, Debug, PartialEq)]
pub struct OrderedEnum {
    variants: Arc<[String]>,
    index: usize,
}

impl OrderedEnum {
    /// The variant `text` of the enum whose variants are `variants`, or
    /// `None` if `text` is not one of them.
    pub fn new(variants: Arc<[String]>, text: &str) -> Option<OrderedEnum> {
        let index = variants.iter().position(|v| v == text)?;
        Some(OrderedEnum { variants, index })
    }

    /// Another variant of the same enum, by its text.
    pub fn sibling(&self, text: &str) -> Option<OrderedEnum> {
        OrderedEnum::new(self.variants.clone(), text)
    }

    /// The variant text, as stored.
    pub fn text(&self) -> &str {
        &self.variants[self.index]
    }

    /// The declaration position, the first variant least.
    pub fn rank(&self) -> usize {
        self.index
    }
}

impl Value {
    /// This value as a grain key (ADR 0041 decision 2): the text a
    /// watermark map is keyed by.
    ///
    /// Injective where it is used, because a grain column is a key column,
    /// hence equatable and never `real` (the domain matrix of
    /// `09-typing-reference.md`).  Shared by the intake, which builds the
    /// map, and the evaluator, which reads it, so the two cannot disagree
    /// on what names a grain.
    pub fn grain_key(&self) -> String {
        match self {
            Value::Text(s)
            | Value::Date(s)
            | Value::Instant(s)
            | Value::DateTime(s)
            | Value::Enum(s) => s.clone(),
            Value::OrderedEnum(e) => e.text().to_string(),
            Value::Int(n) => n.to_string(),
            Value::Real(x) => x.to_string(),
            Value::Bool(b) => b.to_string(),
            Value::Missing => "(missing)".to_string(),
            Value::Invalid => "(invalid)".to_string(),
            Value::Unrepresentable(_) => "(unrepresentable)".to_string(),
        }
    }
}

/// One table row: values in the table's column order.
pub type Row = Vec<Value>;
