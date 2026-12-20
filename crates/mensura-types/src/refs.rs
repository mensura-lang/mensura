//! The tables a view body reads: syntactic walks over its table positions.
//!
//! A table position is pipeline position, a join's right side, or `dense`'s
//! population.  These walks need no types, so they serve the resolver (view
//! ordering, lowering) and the checker alike.

use std::collections::BTreeSet;

use mensura_syntax::{BinOp, Block, Expr, ExprKind, Span, Stmt, flatten_app};

/// The table a pipeline position names: a source `name`, or a part
/// `partition.part` (ADR 0050), spelled with the dot.  `None` for any
/// other expression.
pub fn table_name(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Name(name) => Some(name.clone()),
        ExprKind::Member(inner, part) => match &inner.kind {
            ExprKind::Name(partition) => Some(format!("{partition}.{}", part.name)),
            _ => None,
        },
        _ => None,
    }
}

/// The free table names a view body reads, in order of appearance, each with
/// the span of its first use (ADR 0042 decision 2).
///
/// Mirrors [`crate::pipe_check::type_pipeline`]'s structure rather than walking every name, so
/// only the positions that resolve a table count: pipeline position, a
/// join's right side, and `dense`'s population.  A column selector or a
/// lambda body naming a view is not a reference, and a name an earlier
/// `let` bound is local.
pub fn table_references(block: &Block) -> Vec<(String, Span)> {
    let mut local: Vec<&str> = Vec::new();
    let mut found: Vec<(String, Span)> = Vec::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Let { name, value, .. } => {
                pipeline_refs(value, &local, &mut found);
                local.push(&name.name);
            }
            Stmt::LetPair {
                left, right, value, ..
            } => {
                pipeline_refs(value, &local, &mut found);
                local.push(&left.name);
                local.push(&right.name);
            }
            Stmt::Expr(e) => pipeline_refs(e, &local, &mut found),
            Stmt::Assert(_) => {}
        }
    }
    found
}

/// The table names one pipeline reads, by the walk of [`table_references`].
pub fn pipeline_references(expr: &Expr) -> Vec<(String, Span)> {
    let mut found = Vec::new();
    pipeline_refs(expr, &[], &mut found);
    found
}

fn pipeline_refs(expr: &Expr, local: &[&str], found: &mut Vec<(String, Span)>) {
    match &expr.kind {
        ExprKind::Name(name) => {
            if !local.contains(&name.as_str()) && !found.iter().any(|(n, _)| n == name) {
                found.push((name.clone(), expr.span));
            }
        }
        // A part `partition.part` (ADR 0050), reported with its dot.
        ExprKind::Member(..) => {
            if let Some(name) = table_name(expr)
                && !found.iter().any(|(n, _)| *n == name)
            {
                found.push((name, expr.span));
            }
        }
        ExprKind::Tuple(items) => {
            for item in items {
                pipeline_refs(item, local, found);
            }
        }
        ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
            pipeline_refs(lhs, local, found);
            stage_refs(rhs, false, local, found);
        }
        ExprKind::App(..) => stage_refs(expr, true, local, found),
        _ => {}
    }
}

/// The table names a stage's arguments read: the named table of a join or a
/// `dense`, and, for a bare application, the trailing input.
fn stage_refs(stage: &Expr, bare: bool, local: &[&str], found: &mut Vec<(String, Span)>) {
    let (head, mut args) = flatten_app(stage);
    if bare && let Some(input) = args.pop() {
        pipeline_refs(input, local, found);
    }
    let ExprKind::Name(op) = &head.kind else {
        return;
    };
    let named = match op.as_str() {
        "lookup" | "lookup_total" => args.first(),
        "dense" => args.get(1),
        _ => None,
    };
    if let Some(named) = named
        && table_name(named).is_some()
    {
        pipeline_refs(named, local, found);
    }
}

/// Rewrite every part reference `partition.part` in a table position to the
/// plain name `partition.part`, which a lowered body binds (ADR 0050).  The
/// positions are [`table_references`]'s, so a member access inside a lambda
/// is never touched.
pub fn rename_part_refs(block: &mut Block, parts: &BTreeSet<String>) {
    fn pipeline(expr: &mut Expr, parts: &BTreeSet<String>) {
        if matches!(expr.kind, ExprKind::Member(..))
            && let Some(name) = table_name(expr).filter(|n| parts.contains(n))
        {
            expr.kind = ExprKind::Name(name);
            return;
        }
        match &mut expr.kind {
            ExprKind::Tuple(items) => items.iter_mut().for_each(|i| pipeline(i, parts)),
            ExprKind::Binary(BinOp::Pipe, lhs, rhs) => {
                pipeline(lhs, parts);
                stage(rhs, false, parts);
            }
            ExprKind::App(..) => stage(expr, true, parts),
            _ => {}
        }
    }
    fn stage(expr: &mut Expr, bare: bool, parts: &BTreeSet<String>) {
        // The spine `op a b ... input`: read the operation first, then walk
        // the arguments mutably.
        let (head, args) = flatten_app(expr);
        let ExprKind::Name(op) = &head.kind else {
            return;
        };
        let named = match op.as_str() {
            "lookup" | "lookup_total" => Some(0),
            "dense" => Some(1),
            _ => None,
        };
        let n = args.len();
        let input = if bare { n.checked_sub(1) } else { None };
        let mut spine: Vec<&mut Expr> = Vec::new();
        let mut cur = expr;
        while let ExprKind::App(func, arg) = &mut cur.kind {
            spine.push(arg.as_mut());
            cur = func.as_mut();
        }
        spine.reverse();
        for (i, arg) in spine.into_iter().enumerate() {
            if Some(i) == input || Some(i) == named {
                pipeline(arg, parts);
            }
        }
    }
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } | Stmt::Expr(value) => {
                pipeline(value, parts)
            }
            Stmt::Assert(_) => {}
        }
    }
}
