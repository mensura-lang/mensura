//! Reach propagation: the rule of ADR 0048 each operation applies to the
//! reach of its input.

use std::collections::BTreeSet;

use mensura_syntax::{Expr, ExprKind, RecordItem, Span};

use crate::reach::{Reach, Shape, key_reads, single_projection};

use crate::refs::table_name;

use super::{PipeTy, Sources, key_columns, split_id};

/// Replace the output's reach by the rule of ADR 0048 for `op`, from the
/// reach of its input (`before`, two for a pair) and of the table it names,
/// for `lookup`, `lookup_total`, and `dense`.  The handler has already
/// checked the stage, so a lookup that fails here cannot happen; the
/// fallbacks keep the function total rather than assert it.
pub(super) fn propagate_reach(
    sources: &Sources,
    op: &str,
    args: &[&Expr],
    before: (Reach, Option<Reach>),
    output: PipeTy,
    span: Span,
) -> PipeTy {
    let (input, second) = before;
    let named = |arg: Option<&&Expr>| {
        arg.and_then(|a| table_name(a))
            .and_then(|name| sources.table(&name).map(|t| t.qualifiers.reach.clone()))
    };
    match output {
        PipeTy::Pair(mut a, mut b) => {
            // `assume { confined }` set its sides itself; `split` is the
            // only other stage that yields a pair.
            if op == "split" {
                let reads = match args {
                    [arg] => match &arg.kind {
                        ExprKind::Lambda { params, body, .. } if params.len() == 1 => {
                            key_reads(&params[0].name, body, &key_columns(&a))
                        }
                        _ => BTreeSet::new(),
                    },
                    _ => BTreeSet::new(),
                };
                let (left, right) = input.split(split_id(span), reads);
                a.qualifiers.reach = left;
                b.qualifiers.reach = right;
                a.qualifiers.reach.mark_widened(span);
                b.qualifiers.reach.mark_widened(span);
            }
            PipeTy::Pair(a, b)
        }
        PipeTy::Table(mut t) => {
            let shape = Shape {
                key: t.key_names(),
                columns: t
                    .content
                    .key
                    .iter()
                    .chain(&t.content.columns)
                    .map(|c| c.name.clone())
                    .collect(),
            };
            t.qualifiers.reach = match op {
                "union" => Reach::union(&input, second.as_ref().unwrap_or(&input), &shape),
                "lookup" | "lookup_total" => {
                    let right = named(args.first()).unwrap_or_default();
                    // Aligned only for a one-label record `(.g = k.f)`
                    // (ADR 0051 decision 5); wider keys stay unaligned.
                    let projected = match args.get(1).map(|a| &a.kind) {
                        Some(ExprKind::Lambda { params, body, .. }) if params.len() == 2 => {
                            match &body.kind {
                                ExprKind::Record(items) => match items.as_slice() {
                                    [RecordItem::Field(f)] => single_projection(
                                        &params[0].name,
                                        &f.value,
                                        &key_columns(&t),
                                    ),
                                    _ => None,
                                },
                                _ => None,
                            }
                        }
                        _ => None,
                    };
                    Reach::lookup(&input, &right, projected.as_deref(), &shape)
                }
                "dense" => {
                    let population = named(args.get(1)).unwrap_or_default();
                    // The handler matched the population's key to these
                    // fields positionally (`population_matches`).
                    let window = match args.first().map(|a| &a.kind) {
                        Some(ExprKind::Name(w)) => w.as_str(),
                        _ => "",
                    };
                    let pop_key = args
                        .get(1)
                        .and_then(|a| table_name(a))
                        .and_then(|name| sources.table(&name).map(key_columns))
                        .unwrap_or_default();
                    let residual: Vec<(String, String)> = key_columns(&t)
                        .into_iter()
                        .filter(|c| c != window)
                        .zip(pop_key)
                        .collect();
                    Reach::dense(&input, &population, &residual, &shape)
                }
                _ => input.unary(op, &shape),
            };
            t.qualifiers.reach.mark_widened(span);
            PipeTy::Table(t)
        }
    }
}
