//! The claim stage: `assume`.

use mensura_syntax::{Block, Expr, ExprKind, Span, Stmt};

use crate::expr_check::TypeError;
use crate::reach::Reach;
use crate::table::{Arranged, Completeness, TableType};

use super::{PipeTy, error, te};

/// `assume { complete }` (section 8, ADR 0017): admit a completeness obligation
/// by fiat, locally and visibly. The block holds the single recognized claim
/// `complete`. In M1 the only consumable obligation is completeness, so that is
/// the only claim accepted.
pub(super) fn op_assume(
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let [block_arg] = args else {
        return Err(error("`assume` takes a `{ ... }` block of claims", span));
    };
    let ExprKind::Block(block) = &block_arg.kind else {
        return Err(error("`assume` expects a `{ ... }` block", block_arg.span));
    };
    let mut table = match input {
        PipeTy::Pair(a, b) => return assume_confined(a, b, block, span),
        PipeTy::Table(t) => t,
    };
    let mut errs = Vec::new();
    for stmt in &block.stmts {
        match stmt {
            Stmt::Expr(e) => match &e.kind {
                ExprKind::Name(claim) if claim == "complete" => {
                    table.qualifiers.completeness = Completeness::Complete;
                }
                // The second claim ADR 0017 anticipated ("the block form
                // generalizes later without a surface change"): tie-freedom of a
                // scan's order key, ADR 0029 Decision 11's tier 3.  Needed
                // because the ordered primitives demand what no grading covers
                // for a computed or ungraded key.
                ExprKind::Name(claim) if claim == "arranged" => {
                    table.qualifiers.arranged = Arranged::Assumed;
                }
                // ADR 0048 decision 5.
                ExprKind::Name(claim) if claim == "confined" => errs.push(te(
                    "`confined` is a claim about a `split`'s two sides, so it \
                     belongs directly after the `split`, before the pair is \
                     taken apart",
                    e.span,
                )),
                _ => errs.push(te(
                    "`assume` accepts the claims `complete`, `arranged`, and, \
                     directly after a `split`, `confined`",
                    e.span,
                )),
            },
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } => {
                errs.push(te(
                    "`assume` blocks hold claims, not `let` bindings",
                    value.span,
                ));
            }
            Stmt::Assert(e) => {
                errs.push(te("`assume` blocks hold claims, not `assert`s", e.span));
            }
        }
    }
    if errs.is_empty() {
        Ok(PipeTy::Table(table))
    } else {
        Err(errs)
    }
}

/// `assume { confined }` directly after a `split` (ADR 0048 decision 5):
/// each side touches only itself at that split, a fact the checker could
/// not derive because a cross-row group of the input is not aligned with
/// the predicate.  The only claim a pair admits: the others are about one
/// table.
fn assume_confined(
    mut a: TableType,
    mut b: TableType,
    block: &Block,
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut errs = Vec::new();
    let mut claimed = false;
    for stmt in &block.stmts {
        match stmt {
            Stmt::Expr(e) if matches!(&e.kind, ExprKind::Name(c) if c == "confined") => {
                claimed = true;
            }
            Stmt::Expr(e) => errs.push(te(
                "over a pair, `assume` accepts only `confined`; claim the \
                 others of each side once the pair is taken apart",
                e.span,
            )),
            Stmt::Let { value, .. } | Stmt::LetPair { value, .. } => errs.push(te(
                "`assume` blocks hold claims, not `let` bindings",
                value.span,
            )),
            Stmt::Assert(e) => errs.push(te("`assume` blocks hold claims, not `assert`s", e.span)),
        }
    }
    if claimed && errs.is_empty() {
        match Reach::assume_confined(&a.qualifiers.reach, &b.qualifiers.reach) {
            Ok((left, right)) => {
                a.qualifiers.reach = left;
                b.qualifiers.reach = right;
            }
            Err(message) => errs.push(te(message, span)),
        }
    } else if !claimed && errs.is_empty() {
        errs.push(te("`assume` over a pair claims `confined`", block.span));
    }
    if errs.is_empty() {
        Ok(PipeTy::Pair(a, b))
    } else {
        Err(errs)
    }
}
