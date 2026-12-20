//! The binding rules every block shares (ADR 0072): each `let` is read, and
//! inside a lambda a `let` never rebinds a name already bound there.
//!
//! Both rules are about names alone, so they are checked here, once, over
//! the syntax of a view body or a top-level `let` and every block nested
//! in it, before any typing.  What a binding may hold is the checker's
//! (`expr_check`).

use mensura_syntax::{Block, Expr, ExprKind, Span, Stmt};

/// Which item a top-level block belongs to.  A view body's `let`s name
/// tables, which no value block can mean, so they are not names a value
/// block could rebind; a const block's `let`s are values a lambda in it
/// can read.
#[derive(Clone, Copy)]
pub(crate) enum Item {
    View,
    Const,
}

/// Every violation of the binding rules in `block` and the blocks nested in
/// it, as a message and the span of the offending name.
pub(crate) fn binding_errors(block: &Block, item: Item) -> Vec<(String, Span)> {
    let mut out = Vec::new();
    let mut locals = Vec::new();
    check_block(
        block,
        &mut locals,
        false,
        matches!(item, Item::Const),
        &mut out,
    );
    out
}

/// The error for a block with no result expression: `fallback` at the
/// block, or, when the parser saw the last `let`'s value run on across a
/// line break into an argument (`Block::run_on`), the forgotten `;` there.
pub(crate) fn no_result(block: &Block, fallback: &str) -> (String, Span) {
    match block.run_on {
        Some(at) => (
            "expected `;` after this, to end the `let`; without it the next line is \
             read as an argument, and the block has no result"
                .to_string(),
            at,
        ),
        None => (fallback.to_string(), block.span),
    }
}

/// `in_lambda`: the block sits inside a lambda, where the no-rebinding
/// rule holds.  `track`: this block's own bindings are names a nested
/// block could rebind.
fn check_block(
    block: &Block,
    locals: &mut Vec<String>,
    in_lambda: bool,
    track: bool,
    out: &mut Vec<(String, Span)>,
) {
    let base = locals.len();
    for (i, stmt) in block.stmts.iter().enumerate() {
        let later = &block.stmts[i + 1..];
        // A last `let` that swallowed the result line is reported as the
        // forgotten `;` (`no_result`); that it is unread follows from it.
        let run_on = later.is_empty() && block.run_on.is_some();
        match stmt {
            Stmt::Let { name, value, .. } => {
                check_expr(value, locals, in_lambda, out);
                if in_lambda && locals.contains(&name.name) {
                    out.push((
                        format!(
                            "`{}` is already bound in this lambda; choose another name",
                            name.name
                        ),
                        name.span,
                    ));
                }
                if !run_on && !read_later(later, &name.name) {
                    out.push((unread(&name.name), name.span));
                }
                if track {
                    locals.push(name.name.clone());
                }
            }
            Stmt::LetPair {
                left, right, value, ..
            } => {
                check_expr(value, locals, in_lambda, out);
                // `_` discards a side of the pair.
                for side in [left, right] {
                    if side.name != "_" && !run_on && !read_later(later, &side.name) {
                        out.push((unread(&side.name), side.span));
                    }
                }
            }
            Stmt::Assert(e) | Stmt::Expr(e) => check_expr(e, locals, in_lambda, out),
        }
    }
    locals.truncate(base);
}

fn unread(name: &str) -> String {
    format!("`{name}` is bound but never read; remove the `let` or use it")
}

fn check_expr(e: &Expr, locals: &mut Vec<String>, in_lambda: bool, out: &mut Vec<(String, Span)>) {
    match &e.kind {
        ExprKind::Lambda { params, body, .. } => {
            let base = locals.len();
            locals.extend(params.iter().map(|p| p.name.clone()));
            check_expr(body, locals, true, out);
            locals.truncate(base);
        }
        ExprKind::Block(block) => check_block(block, locals, in_lambda, true, out),
        _ => each_child(e, |c| check_expr(c, locals, in_lambda, out)),
    }
}

/// Whether any of `stmts` reads `name` before a later `let` rebinds it.
pub(crate) fn read_later(stmts: &[Stmt], name: &str) -> bool {
    for stmt in stmts {
        match stmt {
            Stmt::Let { name: n, value, .. } => {
                if mentions(value, name) {
                    return true;
                }
                if n.name == name {
                    return false;
                }
            }
            Stmt::LetPair {
                left, right, value, ..
            } => {
                if mentions(value, name) {
                    return true;
                }
                if left.name == name || right.name == name {
                    return false;
                }
            }
            Stmt::Assert(e) | Stmt::Expr(e) => {
                if mentions(e, name) {
                    return true;
                }
            }
        }
    }
    false
}

/// Whether `name` occurs free in `e`: a lambda parameter or a block `let`
/// of the same name hides it from there on.
pub(crate) fn mentions(e: &Expr, name: &str) -> bool {
    match &e.kind {
        ExprKind::Name(n) => n == name,
        ExprKind::Lambda { params, body, .. } => {
            !params.iter().any(|p| p.name == name) && mentions(body, name)
        }
        ExprKind::Block(block) => read_later(&block.stmts, name),
        _ => {
            let mut found = false;
            each_child(e, |c| found = found || mentions(c, name));
            found
        }
    }
}

/// Apply `f` to each direct subexpression of `e` (not into lambdas or
/// blocks, which the callers handle themselves).
fn each_child(e: &Expr, mut f: impl FnMut(&Expr)) {
    match &e.kind {
        ExprKind::Member(base, _) => f(base),
        ExprKind::App(a, b) | ExprKind::Binary(_, a, b) => {
            f(a);
            f(b);
        }
        ExprKind::Unary(_, x) | ExprKind::Presence(x, _) => f(x),
        ExprKind::If { cond, then, els } => {
            f(cond);
            f(then);
            f(els);
        }
        ExprKind::Tuple(items) => items.iter().for_each(f),
        ExprKind::Record(items) => items.iter().for_each(|i| f(i.value())),
        ExprKind::Lambda { body, .. } => f(body),
        ExprKind::Block(block) => {
            for stmt in &block.stmts {
                match stmt {
                    Stmt::Let { value, .. } | Stmt::LetPair { value, .. } => f(value),
                    Stmt::Assert(x) | Stmt::Expr(x) => f(x),
                }
            }
        }
        ExprKind::Int(_)
        | ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Marker(..)
        | ExprKind::Name(_)
        | ExprKind::Combiner(_)
        | ExprKind::TypeApp { .. } => {}
    }
}
