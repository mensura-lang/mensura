//! `map_bags`: reducing each bag of a table to one record.

use std::collections::BTreeMap;

use mensura_syntax::{BinOp, Expr, ExprKind, UnOp, flatten_app};
use mensura_types::ColumnType;
use mensura_types::record::Elaborated;

use crate::value::Value;

use super::cast::{CastTarget, cast_spec};
use super::rows::{block_result, eval_record, static_record};
use super::scalar::bind_block;
use super::{
    Col, EvalError, KeyVal, RtVal, Scope, SourceTable, col, internal, key_of, lambda_parts,
    nest_insert, record,
};

/// `map_bags |k, b| record` (section 6.2): group rows by key and transform
/// each group.  All single-valued fields: one aggregate row per key.  All
/// bag-valued fields: one window row per input row of the group.
pub(super) fn eval_map_bags(input: SourceTable, args: &[&Expr]) -> Result<SourceTable, EvalError> {
    let (params, block) = lambda_parts(args, 2)?;
    // A block body is read through to its record (ADR 0072); its bindings
    // are evaluated once per group, below.
    let body = block_result(block)?;
    let ExprKind::Record(items) = &body.kind else {
        return internal("`map_bags` body is not a record");
    };
    let roots = [(params[0], &input.key[..]), (params[1], &input.attrs[..])];
    let fields = static_record(items, &roots)?;
    let mut attrs: Vec<Col> = Vec::new();
    let mut reductions: BTreeMap<String, String> = BTreeMap::new();
    for field in fields {
        match field {
            Elaborated::Field(f) => {
                if let Some(op) = field_combiner(&f.value) {
                    reductions.insert(f.name.name.clone(), op);
                }
                attrs.push(col(
                    f.name.name.clone(),
                    bag_static_domain(&input, params[1], &f.value),
                ));
            }
            // A spread of the fiber copies its columns, domains and all.
            Elaborated::Spread { value, .. } => attrs.extend(value),
        }
    }

    // Group row positions by key, ordered by key value.
    let nkeys = input.key_len();
    let mut groups: BTreeMap<Vec<KeyVal>, Vec<usize>> = BTreeMap::new();
    for (i, row) in input.rows.iter().enumerate() {
        let key: Vec<KeyVal> = row[..nkeys].iter().map(key_of).collect::<Result<_, _>>()?;
        groups.entry(key).or_default().push(i);
    }

    let mut rows = Vec::new();
    for members in groups.values() {
        let key = input.rows[members[0]][..nkeys].to_vec();
        let mut scope = Scope::new();
        if params[0] != "_" {
            scope.insert(params[0].to_string(), record(&input.key, &key));
        }
        if params[1] != "_" {
            // `b` *types* as the fiber, a bag of rows (ADR 0031, Decision 1),
            // but the executor is free to keep the group columnar: the rows
            // type is a type-level notion, and the only thing the surface can
            // do with `b` is project (`b.x`) or count (`#b`), both of which a
            // column-major group answers directly.  Building the bags here
            // materializes exactly those projections, so the two
            // representations are observationally identical.  A row-major
            // representation becomes necessary only when a *row-mapper* fold
            // lands, since its lambda sees one whole row at a time.
            let mut bags: BTreeMap<String, RtVal> = BTreeMap::new();
            for (a, c) in input.attrs.iter().enumerate() {
                let column: Vec<Value> = members
                    .iter()
                    .map(|&i| input.rows[i][nkeys + a].clone())
                    .collect();
                // A unit-reference group nests here too (ADR 0032), so
                // `b.course.name` stays a projection.
                nest_insert(&mut bags, &c.name, RtVal::Bag(column));
            }
            scope.insert(params[1].to_string(), RtVal::Rec(bags));
        }

        let (scope, _) = bind_block(&scope, block)?;
        let mut aggregates: Vec<Value> = Vec::new();
        let mut windows: Vec<Vec<Value>> = Vec::new();
        for (_, v) in eval_record(&scope, items)? {
            match v {
                RtVal::V(v) => aggregates.push(v),
                RtVal::Bag(vs) => windows.push(vs),
                RtVal::Rec(_) => return internal("a `map_bags` field yielded a row"),
            }
        }
        match (aggregates.is_empty(), windows.is_empty()) {
            // All aggregates: one row per key; `()`, with none, is the key
            // alone (ADR 0082).
            (_, true) => {
                let mut out = key;
                out.extend(aggregates);
                rows.push(out);
            }
            // All windows: one row per group member, zipped element-wise.
            (true, false) => {
                if windows.iter().any(|w| w.len() != members.len()) {
                    return internal("a window bag lost its group's length");
                }
                for i in 0..members.len() {
                    let mut out = key.clone();
                    out.extend(windows.iter().map(|w| w[i].clone()));
                    rows.push(out);
                }
            }
            _ => return internal("a mixed `map_bags` record (the checker rejects this)"),
        }
    }
    // The grid facts cross the reduction, because `dense` runs after it by
    // construction (ADR 0038 decision 1): it reads the stride to enumerate
    // the grid, the origin to reach the intake contract and the watermarks,
    // and the combiner each column reduced at to fill from its identity.
    // The checker's qualifier row carries the same facts across the same
    // stage, and `closed` refuses downstream of here on its own grounds:
    // the point column the grid is over is gone.
    Ok(SourceTable {
        key: input.key,
        attrs,
        rows,
        origin: input.origin,
        windows: input.windows,
        reductions,
    })
}

/// The combiner an aggregate field reduces at, when the field is a **single**
/// fold (ADR 0038 decision 2): the runtime twin of the checker's
/// `field_reduction`, and the same three spellings.
///
/// By the time this runs the bundled bindings have beta-reduced to a `fold`
/// spine (ADR 0031 Decision 8), so `bag.sum b.x` arrives as the primitive and
/// needs no case of its own.  Cardinality is a fold at `+` over ones
/// (Decision 9), which is what makes a filled row's count an honest zero.
fn field_combiner(expr: &Expr) -> Option<String> {
    if let ExprKind::Unary(UnOp::Card, _) = &expr.kind {
        return Some("+".to_string());
    }
    let (head, args) = flatten_app(expr);
    match (&head.kind, &args[..]) {
        (ExprKind::Name(name), [combiner, _, _]) if name == "fold" => match &combiner.kind {
            ExprKind::Combiner(raw) => Some(raw.clone()),
            _ => None,
        },
        _ => None,
    }
}

/// The statically known domain of a `map_bags` field, used to name the output
/// column when no row is available to infer it from.  A window copies its
/// column; `#` is always an `int`; a `cast` is always its target.
///
/// The six aggregates used to have entries here.  They are `bag` module
/// bindings now (ADR 0031, Decision 8), so by the time this runs they have
/// already beta-reduced to a `fold` spine, whose domain depends on the
/// mapper and is left to the data.
fn bag_static_domain(input: &SourceTable, bname: &str, expr: &Expr) -> Option<ColumnType> {
    let member_domain = |e: &Expr| match &e.kind {
        ExprKind::Member(base, field) => match &base.kind {
            ExprKind::Name(n) if n == bname => input
                .attrs
                .iter()
                .find(|c| c.name == field.name)
                .and_then(|c| c.ty.clone()),
            _ => None,
        },
        _ => None,
    };
    let applied = |head: &Expr| match cast_spec(head)?.target {
        CastTarget::Real => Some(ColumnType::Real),
        CastTarget::Int => Some(ColumnType::Int),
    };
    match &expr.kind {
        ExprKind::Member(..) => member_domain(expr),
        // `#` counts, so its column is an `int` whatever it counts.
        ExprKind::Unary(UnOp::Card, _) => Some(ColumnType::Int),
        ExprKind::App(..) => {
            let (head, args) = flatten_app(expr);
            match args[..] {
                [_] => applied(head),
                // A fold through the identity mapper keeps its bag's domain,
                // which is what gives `bag.sum b.x` a column type even over a
                // source with no rows.  `dense` reads it there to fill from
                // the combiner's identity (ADR 0038 decision 2).  A mapper
                // that computes is left to the data, as before: the runtime
                // cannot type an arbitrary expression.
                [_, mapper, bag] if matches!(&head.kind, ExprKind::Name(n) if n == "fold") => {
                    match &mapper.kind {
                        ExprKind::Lambda { params, body, .. }
                            if params.len() == 1
                                && matches!(&body.kind,
                                    ExprKind::Name(v) if *v == params[0].name) =>
                        {
                            member_domain(bag)
                        }
                        _ => None,
                    }
                }
                _ => None,
            }
        }
        ExprKind::Binary(BinOp::Pipe, _, rhs) => applied(rhs),
        _ => None,
    }
}
