//! Integer literals that the checker reads as `real` where they are a
//! result (ADR 0074 decision 1).
//!
//! Beside an operator the evaluator meets an `int` literal and a `real`
//! together and computes in `real` by itself.  Where the literal *is* the
//! result, as the default of `??` or `!!` or a branch of an `if`, nothing
//! at run time says which type it stands for, so the checker records each
//! such literal it reads as `real`, and lowering rewrites it to the `real`
//! literal of the same value before the evaluator sees it.
//!
//! The record is keyed by span and kept per view.  A function body is
//! typed at each application, so one literal may be read both ways in one
//! view; the checker rejects that, since lowering has one node to rewrite.

use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};

use mensura_syntax::{Block, Expr, ExprKind, Span, Stmt};

/// A span as an ordered key.
pub(crate) type SpanKey = (usize, usize);

fn key(span: Span) -> SpanKey {
    (span.start, span.end)
}

thread_local! {
    static LOG: RefCell<Option<BTreeMap<SpanKey, bool>>> = const { RefCell::new(None) };
}

/// Run `f` with a fresh record, and return its result with the spans of
/// the literals it read as `real`.
pub(crate) fn recording<R>(f: impl FnOnce() -> R) -> (R, BTreeSet<SpanKey>) {
    let saved = LOG.with(|l| l.replace(Some(BTreeMap::new())));
    let out = f();
    let log = LOG.with(|l| l.replace(saved)).unwrap_or_default();
    let adapted = log
        .into_iter()
        .filter_map(|(span, as_real)| as_real.then_some(span))
        .collect();
    (out, adapted)
}

/// Record how the literal at `span` was read; `false` when it was read the
/// other way before, in the same record.  Outside a record, always `true`.
pub(crate) fn record(span: Span, as_real: bool) -> bool {
    LOG.with(|l| match l.borrow_mut().as_mut() {
        None => true,
        Some(log) => *log.entry(key(span)).or_insert(as_real) == as_real,
    })
}

/// Rewrite every recorded literal in `block` to its `real` literal.
pub(crate) fn rewrite_block(block: &mut Block, spans: &BTreeSet<SpanKey>) {
    if spans.is_empty() {
        return;
    }
    for stmt in &mut block.stmts {
        match stmt {
            Stmt::Let { value, .. }
            | Stmt::LetPair { value, .. }
            | Stmt::Assert(value)
            | Stmt::Expr(value) => rewrite(value, spans),
        }
    }
}

/// Rewrite every recorded literal in `e` to its `real` literal.
pub(crate) fn rewrite(e: &mut Expr, spans: &BTreeSet<SpanKey>) {
    if spans.is_empty() {
        return;
    }
    match &mut e.kind {
        ExprKind::Int(n) => {
            if spans.contains(&key(e.span)) {
                e.kind = ExprKind::Float(*n as f64);
            }
        }
        ExprKind::Member(base, _) => rewrite(base, spans),
        ExprKind::App(f, a) => {
            rewrite(f, spans);
            rewrite(a, spans);
        }
        ExprKind::Unary(_, x) | ExprKind::Presence(x, _) => rewrite(x, spans),
        ExprKind::Binary(_, a, b) => {
            rewrite(a, spans);
            rewrite(b, spans);
        }
        ExprKind::Lambda { body, .. } => rewrite(body, spans),
        ExprKind::Tuple(items) => {
            for item in items {
                rewrite(item, spans);
            }
        }
        ExprKind::Record(items) => {
            for item in items {
                rewrite(item.value_mut(), spans);
            }
        }
        ExprKind::Block(block) => rewrite_block(block, spans),
        ExprKind::If { cond, then, els } => {
            rewrite(cond, spans);
            rewrite(then, spans);
            rewrite(els, spans);
        }
        ExprKind::Float(_)
        | ExprKind::Str(_)
        | ExprKind::Bool(_)
        | ExprKind::Marker(..)
        | ExprKind::Name(_)
        | ExprKind::Combiner(_)
        | ExprKind::TypeApp { .. } => {}
    }
}
