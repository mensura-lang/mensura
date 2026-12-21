//! View bodies: typing a block of `let` statements and its result.

use std::collections::HashSet;

use mensura_syntax::{Block, Expr, Stmt};

use crate::expr_check::TypeError;
use crate::refs::pipeline_references;
use crate::table::TableType;

use super::trace::{Checked, Trace};
use super::{PipeTy, Sources, check_pipeline, error, te};

/// Type a view body (a block hosting a pipeline, `docs/language/10-views.md`):
/// each `let` binding extends the source environment, and the final statement
/// is a trailing expression whose value is the materialized result. `assert`
/// (Tier B / completeness) is deferred.
pub fn type_view_body(sources: &Sources, block: &Block) -> Result<PipeTy, Vec<TypeError>> {
    trace_view_body(sources, block, &mut Trace::default())
}

fn trace_view_body(
    sources: &Sources,
    block: &Block,
    trace: &mut Trace,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut env = sources.clone();
    let mut errs = Vec::new();
    let mut result: Option<PipeTy> = None;
    // A `let` whose type is unknown has been reported; a later statement
    // reading it is skipped, rather than calling the name an unknown source.
    // One whose type is known despite an error (a stage short of a fact)
    // stays bound, so the statements after it are checked too.
    let mut failed: HashSet<String> = HashSet::new();
    let reads_failed = |e: &Expr, failed: &HashSet<String>| {
        pipeline_references(e)
            .iter()
            .any(|(n, _)| failed.contains(n))
    };
    let last = block.stmts.len().saturating_sub(1);
    for (i, stmt) in block.stmts.iter().enumerate() {
        match stmt {
            Stmt::Let { name, value, .. } if reads_failed(value, &failed) => {
                failed.insert(name.name.clone());
            }
            Stmt::LetPair {
                left, right, value, ..
            } if reads_failed(value, &failed) => {
                fail_pair(&mut failed, &left.name, &right.name);
            }
            Stmt::Expr(e) if reads_failed(e, &failed) => {}
            Stmt::Let { name, value, .. } => {
                let Checked { out, from, errs: e } = check_pipeline(&env, value, trace);
                errs.extend(e);
                match out {
                    Some(pipe) => env.bind(&name.name, pipe, from),
                    None => {
                        failed.insert(name.name.clone());
                    }
                }
            }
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
                let Checked { out, from, errs: e } = check_pipeline(&env, value, trace);
                errs.extend(e);
                let sides = match out {
                    Some(PipeTy::Pair(a, b)) => Some((a, b)),
                    Some(PipeTy::Table(t)) => {
                        errs.push(te(
                            "`let (a, b)` destructures a pair, such as a `split`'s result, \
                             but this is a single table",
                            value.span,
                        ));
                        Some((t.clone(), t))
                    }
                    None => {
                        fail_pair(&mut failed, &left.name, &right.name);
                        None
                    }
                };
                if let Some((a, b)) = sides {
                    for (name, side) in [(left, a), (right, b)] {
                        if name.name != "_" {
                            env.bind(&name.name, PipeTy::Table(side), from.clone());
                        }
                    }
                }
            }
            Stmt::Assert(e) => {
                errs.push(te("`assert` in a view body is not yet supported", e.span));
            }
            Stmt::Expr(e) if i == last => {
                let checked = check_pipeline(&env, e, trace);
                errs.extend(checked.errs);
                trace.result = checked.from;
                result = checked.out;
            }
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
            let (msg, at) =
                crate::blocks::no_result(block, "a view body must end in a table expression");
            errs.push(te(&msg, at));
            Err(errs)
        }
    }
}

/// Mark the names of a failed `let (a, b)`; `_` binds nothing.
fn fail_pair(failed: &mut HashSet<String>, left: &str, right: &str) {
    for name in [left, right] {
        if name != "_" {
            failed.insert(name.to_string());
        }
    }
}

/// Type a view body and require it to materialize a single table (a view is not
/// a bare pair, `10-views.md`). Returns the output table type.
pub fn type_view(sources: &Sources, body: &Block) -> Result<TableType, Vec<TypeError>> {
    trace_view(sources, body).0
}

/// [`type_view`], with the view's stage trace, which is kept when the view
/// fails as well as when it checks.
pub fn trace_view(sources: &Sources, body: &Block) -> (Result<TableType, Vec<TypeError>>, Trace) {
    let mut trace = Trace::default();
    let typed = match trace_view_body(sources, body, &mut trace) {
        Ok(PipeTy::Table(table)) => Ok(table),
        Ok(PipeTy::Pair(..)) => Err(error(
            "a view must materialize a single table, not a pair",
            body.span,
        )),
        Err(e) => Err(e),
    };
    (typed, trace)
}
