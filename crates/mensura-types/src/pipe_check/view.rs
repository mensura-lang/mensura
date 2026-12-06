//! View bodies: typing a block of `let` statements and its result, and
//! finding the tables it reads.

use std::collections::BTreeSet;

use mensura_syntax::{BinOp, Block, Expr, ExprKind, Span, Stmt};

use crate::expr_check::TypeError;
use crate::table::TableType;

use super::{PipeTy, Sources, error, flatten_app, table_name, te, type_pipeline};

/// Type a view body (a block hosting a pipeline, `docs/language/10-views.md`):
/// each `let` binding extends the source environment, and the final statement
/// is a trailing expression whose value is the materialized result. `assert`
/// (Tier B / completeness) is deferred.
pub fn type_view_body(sources: &Sources, block: &Block) -> Result<PipeTy, Vec<TypeError>> {
    let mut env = sources.clone();
    let mut errs = Vec::new();
    let mut result: Option<PipeTy> = None;
    let last = block.stmts.len().saturating_sub(1);
    for (i, stmt) in block.stmts.iter().enumerate() {
        match stmt {
            Stmt::Let { name, value, .. } => match type_pipeline(&env, value) {
                Ok(pipe) => env.bind(&name.name, pipe),
                Err(e) => errs.extend(e),
            },
            Stmt::LetPair {
                left,
                right,
                value,
                span,
            } => {
                if left.name == right.name && left.name != "_" {
                    errs.push(te(
                        format!("`{}` names both sides of the pair", left.name),
                        *span,
                    ));
                }
                // Each side keeps its type, sibling lineage tag included
                // (ADR 0047 decision 4); `_` discards a side.  A single table
                // is an error, but binding it to both names keeps later uses
                // from reporting the same mistake again as unknown sources.
                let sides = match type_pipeline(&env, value) {
                    Ok(PipeTy::Pair(a, b)) => Some((a, b)),
                    Ok(PipeTy::Table(t)) => {
                        errs.push(te(
                            "`let (a, b)` destructures a pair, such as a `split`'s result, \
                             but this is a single table",
                            value.span,
                        ));
                        Some((t.clone(), t))
                    }
                    Err(e) => {
                        errs.extend(e);
                        None
                    }
                };
                if let Some((a, b)) = sides {
                    for (name, side) in [(left, a), (right, b)] {
                        if name.name != "_" {
                            env.bind(&name.name, PipeTy::Table(side));
                        }
                    }
                }
            }
            Stmt::Assert(e) => {
                errs.push(te("`assert` in a view body is not yet supported", e.span));
            }
            Stmt::Expr(e) if i == last => match type_pipeline(&env, e) {
                Ok(pipe) => result = Some(pipe),
                Err(er) => errs.extend(er),
            },
            Stmt::Expr(e) => {
                errs.push(te(
                    "a view body allows only `let` bindings before its final result expression",
                    e.span,
                ));
            }
        }
    }
    // A trailing expression that failed has been reported already.
    let trailing_failed = matches!(block.stmts.last(), Some(Stmt::Expr(_))) && !errs.is_empty();
    match result {
        Some(pipe) if errs.is_empty() => Ok(pipe),
        Some(_) => Err(errs),
        None if trailing_failed => Err(errs),
        None => {
            errs.push(te("a view body must end in a table expression", block.span));
            Err(errs)
        }
    }
}

/// The free table names a view body reads, in order of appearance, each with
/// the span of its first use (ADR 0042 decision 2).
///
/// Mirrors [`type_pipeline`]'s structure rather than walking every name, so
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

/// Type a view body and require it to materialize a single table (a view is not
/// a bare pair, `10-views.md`). Returns the output table type.
pub fn type_view(sources: &Sources, body: &Block) -> Result<TableType, Vec<TypeError>> {
    match type_view_body(sources, body)? {
        PipeTy::Table(table) => Ok(table),
        PipeTy::Pair(..) => Err(error(
            "a view must materialize a single table, not a pair",
            body.span,
        )),
    }
}
