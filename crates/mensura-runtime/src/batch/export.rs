//! The export of one table (ADR 0058 decision 6): a deterministic CSV.

use std::cmp::Ordering;

use mensura_types::{Column, ColumnType};

use crate::scalar::format_scalar;
use crate::value::{Row, Value};

/// One exported table: its headers and its rows in export order, each cell
/// the canonical text of its value and a missing value the empty text.
#[derive(Clone, Debug, PartialEq)]
pub struct Export {
    pub headers: Vec<String>,
    pub rows: Vec<Vec<String>>,
}

impl Export {
    /// Key columns first, rows sorted by every column in order, so equal
    /// tables export to equal bytes.
    pub(super) fn new(columns: &[Column], mut rows: Vec<Row>) -> Export {
        rows.sort_by(|a, b| {
            columns
                .iter()
                .zip(a.iter().zip(b))
                .map(|(col, (x, y))| compare(&col.ty, x, y))
                .find(|o| o.is_ne())
                .unwrap_or(Ordering::Equal)
        });
        Export {
            headers: columns.iter().map(header).collect(),
            rows: rows
                .iter()
                .map(|row| {
                    row.iter()
                        .map(|v| format_scalar(v).unwrap_or_default())
                        .collect()
                })
                .collect(),
        }
    }

    /// The table as CSV: UTF-8, `\n` after every record, quotes only where
    /// RFC 4180 requires them.
    pub fn csv(&self) -> Vec<u8> {
        let mut writer = csv::Writer::from_writer(Vec::new());
        let written = std::iter::once(&self.headers)
            .chain(&self.rows)
            .try_for_each(|record| writer.write_record(record));
        written
            .ok()
            .and_then(|()| writer.into_inner().ok())
            .expect("writing to memory does not fail")
    }
}

/// A column's header: its name, and for a quantity its base unit in
/// brackets, since the cell holds the base-unit magnitude.  A load accepts
/// this header as well as the plain name.
pub(super) fn header(column: &Column) -> String {
    quantity_header(&column.name, &column.ty).unwrap_or_else(|| column.name.clone())
}

/// The header an export writes for a quantity read under `name`, or `None`
/// for any other type.
pub(super) fn quantity_header(name: &str, ty: &ColumnType) -> Option<String> {
    match ty {
        ColumnType::Quantity(dimension) => Some(format!("{name} [{}]", dimension.base_unit())),
        _ => None,
    }
}

/// The export order of two values of one column: by value, an ordered
/// enum by position, text by code point, and missing first.
fn compare(ty: &ColumnType, a: &Value, b: &Value) -> Ordering {
    let rank = |v: &Value| match (ty, v) {
        (
            ColumnType::Enum {
                variants,
                ordered: true,
                ..
            },
            Value::Enum(s),
        ) => variants.iter().position(|x| x == s),
        (_, Value::OrderedEnum(e)) => Some(e.rank()),
        _ => None,
    };
    match (a, b) {
        (Value::Missing, Value::Missing) => Ordering::Equal,
        (Value::Missing, _) => Ordering::Less,
        (_, Value::Missing) => Ordering::Greater,
        (Value::Int(x), Value::Int(y)) => x.cmp(y),
        (Value::Real(x), Value::Real(y)) => x.total_cmp(y),
        (Value::Bool(x), Value::Bool(y)) => x.cmp(y),
        _ => match (rank(a), rank(b)) {
            (Some(x), Some(y)) => x.cmp(&y),
            // `str` order is code point order.
            _ => format_scalar(a).cmp(&format_scalar(b)),
        },
    }
}
