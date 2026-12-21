//! The key moves: `promote`, `demote`, `pivot`, and `unpivot`.

use std::collections::BTreeMap;

use mensura_syntax::{Expr, ExprKind, Span};
use mensura_types::ColumnType;
use mensura_types::pipe_check::{KeyMove, group_by_move};

use crate::value::{Row, Value};

use super::{Col, EvalError, KeyVal, SourceTable, col, err, internal, key_of};

/// `group_by cols` (ADR 0084): the `demote`, `promote`, or both in that
/// order, that the target implies from the table's key, computed by the
/// checker's own rule.
pub(super) fn eval_group_by(table: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let mut target = Vec::new();
    for arg in args {
        match &arg.kind {
            ExprKind::Name(name) => target.push(name.as_str()),
            ExprKind::Record(items) if items.is_empty() => {}
            _ => return internal("`group_by` expects column names or `()`"),
        }
    }
    let key: Vec<&str> = table.key.iter().map(|c| c.name.as_str()).collect();
    let attrs: Vec<&str> = table.attrs.iter().map(|c| c.name.as_str()).collect();
    let (demote, promote) = match group_by_move(&key, &attrs, &target) {
        Ok(KeyMove::Demote(cols)) => (cols, Vec::new()),
        Ok(KeyMove::Promote(cols)) => (Vec::new(), cols),
        Ok(KeyMove::Both { demote, promote }) => (demote, promote),
        Err(_) => return internal("`group_by` with no key move"),
    };
    // The runtime reads only the names; the span is never reported.
    let names = |cols: Vec<String>| -> Vec<Expr> {
        cols.into_iter()
            .map(|c| Expr {
                kind: ExprKind::Name(c),
                span: Span::new(0, 0),
            })
            .collect()
    };
    let mut table = table;
    if !demote.is_empty() {
        let exprs = names(demote);
        let refs: Vec<&Expr> = exprs.iter().collect();
        table = eval_demote(table, &refs)?;
    }
    if !promote.is_empty() {
        let exprs = names(promote);
        let refs: Vec<&Expr> = exprs.iter().collect();
        table = eval_promote(table, &refs)?;
    }
    Ok(table)
}

/// `promote cols` (section 6.3): promote the named attribute columns into
/// the key, in argument order.
pub(super) fn eval_promote(
    mut table: SourceTable,
    args: &[&Expr],
) -> Result<SourceTable, EvalError> {
    for arg in args {
        let ExprKind::Name(name) = &arg.kind else {
            return internal("`promote` expects column names");
        };
        let Some(pos) = table.attr_position(name) else {
            return internal(format!("`promote` on unknown column `{name}`"));
        };
        let nkeys = table.key_len();
        let column = table.attrs.remove(pos);
        table.key.push(column);
        for row in &mut table.rows {
            let v = row.remove(nkeys + pos);
            row.insert(nkeys, v);
        }
    }
    Ok(table)
}

/// `demote cols` (section 6.3): drop the named key columns into the
/// attribute part.  Dropped columns keep their relative key order and
/// re-enter at the end of the attribute list, mirroring the checker's
/// `op_demote` (ADR 0024 section 3).  Its obligations (completeness
/// propagation, the lineage drop that makes it Tier B) are compile-time
/// facts; only the rekeying happens here.
pub(super) fn eval_demote(
    mut table: SourceTable,
    args: &[&Expr],
) -> Result<SourceTable, EvalError> {
    let mut names = Vec::new();
    for arg in args {
        let ExprKind::Name(name) = &arg.kind else {
            return internal("`demote` expects column names");
        };
        names.push(name.as_str());
    }
    let dropped: Vec<usize> = table
        .key
        .iter()
        .enumerate()
        .filter(|(_, c)| names.contains(&c.name.as_str()))
        .map(|(i, _)| i)
        .collect();
    if dropped.len() != names.len() {
        return internal("`demote` on a column outside the key");
    }
    // Walk the dropped positions right to left so earlier removals do not
    // shift later ones; each column and value still lands in key order
    // because insertion happens at the front of the already-demoted block.
    for (offset, &pos) in dropped.iter().rev().enumerate() {
        let column = table.key.remove(pos);
        table.attrs.insert(table.attrs.len() - offset, column);
        for row in &mut table.rows {
            let v = row.remove(pos);
            row.insert(row.len() - offset, v);
        }
    }
    Ok(table)
}

/// `unpivot name value` (section 6.6, ADR 0020): fold **all** attribute
/// columns into one `value` column, spreading their names into a new `enum`
/// key column `name`.  A missing cell yields **no row** (drop semantics),
/// so the value column is total by construction (`unpivotDrop` in
/// `formal/Mensura/Table.lean`).
pub(super) fn eval_unpivot(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let [name_arg, value_arg] = args else {
        return internal("`unpivot` takes a name column and a value column");
    };
    let (ExprKind::Name(name_col), ExprKind::Name(value_col)) = (&name_arg.kind, &value_arg.kind)
    else {
        return internal("`unpivot`'s name and value must be identifiers");
    };
    // The folded columns share one domain (the checker's gate); the value
    // column keeps it where every column still carries it.
    let mut value_ty: Option<ColumnType> = None;
    for (i, c) in input.attrs.iter().enumerate() {
        value_ty = if i == 0 || value_ty == c.ty {
            c.ty.clone()
        } else {
            None
        };
    }

    let variants: Vec<String> = input.attrs.iter().map(|c| c.name.clone()).collect();
    let mut key = input.key.clone();
    key.push(col(
        name_col.clone(),
        Some(ColumnType::Enum {
            name: name_col.clone(),
            variants: variants.clone(),
            ordered: false,
        }),
    ));
    let attrs = vec![col(value_col.clone(), value_ty)];

    let nkeys = input.key_len();
    let mut rows = Vec::new();
    for row in &input.rows {
        for (fpos, fname) in variants.iter().enumerate() {
            let cell = &row[nkeys + fpos];
            if *cell == Value::Missing {
                continue;
            }
            let mut out: Row = row[..nkeys].to_vec();
            out.push(Value::Enum(fname.clone()));
            out.push(cell.clone());
            rows.push(out);
        }
    }
    Ok(SourceTable {
        key,
        attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}

/// `pivot name value` (section 6.6, ADR 0020): the inverse of `unpivot`.
/// `name` is an enum key column and `value` the only attribute (the
/// checker's gates); each residual key's fiber gathers into one wide row,
/// one column per variant, and an absent (key, variant) row becomes a
/// missing cell.  Residual keys come out in key order, like `map_bags`'s
/// groups.
pub(super) fn eval_pivot(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let [name_arg, value_arg] = args else {
        return internal("`pivot` takes a name column and a value column");
    };
    let (ExprKind::Name(name_col), ExprKind::Name(value_col)) = (&name_arg.kind, &value_arg.kind)
    else {
        return internal("`pivot`'s name and value must be identifiers");
    };
    let Some(name_pos) = input.key.iter().position(|c| &c.name == name_col) else {
        return internal(format!("`pivot` on non-key column `{name_col}`"));
    };
    let Some(ColumnType::Enum { variants, .. }) = input.key[name_pos].ty.clone() else {
        return err(format!(
            "`pivot` cannot recover `{name_col}`'s enum variants: an upstream \
             stage computed the column, losing its declared enum; not yet \
             executable (docs/toolkit/04-processing-layer.md)"
        ));
    };
    if input.attrs.len() != 1 || &input.attrs[0].name != value_col {
        return internal("`pivot`'s value must be the only attribute column");
    }
    let value_ty = input.attrs[0].ty.clone();

    let key: Vec<Col> = input
        .key
        .iter()
        .enumerate()
        .filter(|&(i, _)| i != name_pos)
        .map(|(_, c)| c.clone())
        .collect();
    let attrs: Vec<Col> = variants
        .iter()
        .map(|v| col(v.clone(), value_ty.clone()))
        .collect();

    // Gather each residual key's fiber: one slot per variant, missing where
    // the (key, variant) row is absent.  The `singletons` gate makes each
    // slot single-valued; a second write is a frontend/runtime disagreement.
    let nkeys = input.key_len();
    let mut groups: BTreeMap<Vec<KeyVal>, (Row, Vec<Value>)> = BTreeMap::new();
    for row in &input.rows {
        let residual: Vec<&Value> = row[..nkeys]
            .iter()
            .enumerate()
            .filter(|&(i, _)| i != name_pos)
            .map(|(_, v)| v)
            .collect();
        let key: Vec<KeyVal> = residual
            .iter()
            .map(|v| key_of(v))
            .collect::<Result<_, _>>()?;
        let variant_text = match &row[name_pos] {
            Value::Enum(s) | Value::Text(s) => s.clone(),
            Value::OrderedEnum(e) => e.text().to_string(),
            _ => return internal("`pivot`'s name cell is not an enum value"),
        };
        let Some(slot) = variants.iter().position(|v| *v == variant_text) else {
            return internal(format!(
                "`pivot` met a value outside `{name_col}`'s declared enum"
            ));
        };
        let entry = groups.entry(key).or_insert_with(|| {
            (
                residual.iter().map(|&v| v.clone()).collect(),
                vec![Value::Missing; variants.len()],
            )
        });
        if entry.1[slot] != Value::Missing {
            return internal("`pivot` on a non-singletons input");
        }
        entry.1[slot] = row[nkeys].clone();
    }

    let rows: Vec<Row> = groups
        .into_values()
        .map(|(mut key, slots)| {
            key.extend(slots);
            key
        })
        .collect();
    Ok(SourceTable {
        key,
        attrs,
        rows,
        origin: None,
        windows: BTreeMap::new(),
        reductions: BTreeMap::new(),
    })
}
