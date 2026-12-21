//! The window operations: `window`, `last`, and `closed`.

use mensura_syntax::{Expr, ExprKind, Span};

use crate::expr_check::{
    FiberFacts, TypeError, completeness_remedy, identity_hint, tie_free, tie_remedy,
};
use crate::model::ColumnType;
use crate::table::{Arranged, Cardinality, Column, Completeness, TableType, WindowFact};

use super::{PipeTy, Sources, error, expect_table, is_group_prefix, te};

/// `window w p size stride` (section 6.7, Tier A, ADR 0037 decisions 1, 2,
/// and 3): replicate each row into every window that contains its point `p`,
/// adding the window's start as a fresh key column `w` with `p`'s domain.
///
/// Specified as a derived form (a replicating `flat_map` then `promote w`),
/// which is what makes it Tier A by construction: split-safety and
/// disjointness come from the composition, mechanized as
/// `Mensura.window_splitSafe`.  It is a builtin rather than a library
/// binding twice over: the replication arity is data-dependent, and `w` and
/// `p` are column names, which are not values.
///
/// Content: `w` joins the key with `p`'s domain; `p` itself is untouched and
/// stays wherever it was.  Cardinality and gradings: **extended, not reset**.
/// The replication is injective on (input identity, `w`), so each grading `G`
/// becomes `G + {w}` (`Mensura.window_functional`).  That is the whole reason
/// the fact is tracked: it keeps a downstream scan's tie-freedom derivable
/// inside a window fiber, so `window` then `demote p` needs no ceremony.
/// Rewriting rather than adding is the point, since after replication the
/// table is no longer functional over `G` alone.
pub(super) fn op_window(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [w_arg, p_arg, size_arg, stride_arg] = args else {
        return Err(error(
            "`window` takes a window column, a point column, a size, and a \
             stride, as in `window w taken_at (15.0 * si.minute) \
             (5.0 * si.minute)`",
            span,
        ));
    };
    let ExprKind::Name(w) = &w_arg.kind else {
        return Err(error(
            "`window`'s window column must be an identifier",
            w_arg.span,
        ));
    };
    let ExprKind::Name(p) = &p_arg.kind else {
        return Err(error(
            "`window`'s point column must be an identifier",
            p_arg.span,
        ));
    };

    // `w` is fresh, unlike every other column argument in the algebra: the
    // operation creates it.  The collision check is `unpivot`'s.
    if table
        .content
        .key
        .iter()
        .chain(&table.content.columns)
        .any(|c| &c.name == w)
    {
        return Err(error(
            format!("`window` would duplicate column `{w}`; name the window column something new"),
            w_arg.span,
        ));
    }

    // `p` must exist, in the key or among the attributes: a window is over a
    // point, and ADR 0037 decision 2 leaves that point where it is.
    let Some(point) = table
        .content
        .key
        .iter()
        .chain(&table.content.columns)
        .find(|c| &c.name == p)
        .cloned()
    else {
        if is_group_prefix(&table.content.key, p) || is_group_prefix(&table.content.columns, p) {
            return Err(error(
                format!(
                    // ADR 0032.
                    "`{p}` is a unit-reference group; windows over its \
                     components are not yet supported"
                ),
                p_arg.span,
            ));
        }
        return Err(error(format!("unknown column `{p}`"), p_arg.span));
    };
    if table.qualifiers.totality.is_optional(p) {
        return Err(error(
            format!(
                "`window` needs `{p}` total: a missing point lands in no \
                 window, so there is nothing to replicate it into"
            ),
            p_arg.span,
        ));
    }

    // The extents are const expressions of type `diff(domain(p))` (ADR 0037
    // decision 3, ADR 0036 decision 4), held here in the point's storage
    // grain so `closed` can later compare `w + size + lateness` in one unit.
    let size = const_extent(sources, size_arg, &point, "size")?;
    let stride = const_extent(sources, stride_arg, &point, "stride")?;

    table.content.key.push(Column {
        name: w.clone(),
        domain: point.domain.clone(),
    });
    table.qualifiers.functional = table
        .qualifiers
        .functional
        .iter()
        .map(|grading| {
            let mut extended = grading.clone();
            extended.insert(w.clone());
            extended
        })
        .collect();
    table.derive_cardinality();
    // The windowing fact, the sibling of `unpivot`'s `exhaustive(axis)`:
    // established by construction here and consumed by `closed`.  It
    // inherits the source's intake contract on `p` when there is one; that
    // is what makes `closed`'s establishment mechanism-grade rather than a
    // claim (ADR 0037 decision 4).
    let contract = table
        .qualifiers
        .contracts
        .iter()
        .find(|c| &c.column == p)
        .cloned();
    table.qualifiers.windows.record(
        w.clone(),
        WindowFact {
            point: p.clone(),
            size,
            stride,
            contract,
            closed: false,
        },
    );
    // The key changed, so the rectangle fact goes the way it does under the
    // other key moves.
    table.qualifiers.exhaustive.clear();
    Ok(PipeTy::Table(table))
}

/// The column named by a point argument, whether bare (`p`) or marked
/// descending (`desc p`).
///
/// The marker is read off the *syntax* rather than typed through
/// `expr_check`: a point is a column name, and column names are not values
/// (ADR 0037 decision 7), so there is no expression here to type.  Matching
/// the name `desc` is sound because it is an ambient builtin that
/// `resolve` refuses to let a program redeclare or shadow.
///
/// A point may also be a parenthesized sequence of points, compared
/// lexicographically (ADR 0078): `desc` of a sequence distributes, and a
/// nested sequence flattens.  The components are returned in order.
///
/// The direction is deliberately dropped: no obligation in `op_last`
/// depends on it, and the runtime reads it back off the same syntax.
fn point_argument(arg: &Expr) -> Result<Vec<(&str, Span)>, TypeError> {
    match &arg.kind {
        ExprKind::Name(p) => Ok(vec![(p.as_str(), arg.span)]),
        ExprKind::App(head, inner) if matches!(&head.kind, ExprKind::Name(n) if n == "desc") => {
            if matches!(&inner.kind, ExprKind::App(h, _) if matches!(&h.kind, ExprKind::Name(n) if n == "desc"))
            {
                return Err(te(
                    "`desc` is already applied here; the dual of the dual is \
                     the original order",
                    arg.span,
                ));
            }
            point_argument(inner)
        }
        ExprKind::Tuple(items) if items.len() >= 2 => {
            let mut out = Vec::new();
            for item in items {
                out.extend(point_argument(item)?);
            }
            Ok(out)
        }
        _ => Err(te(
            "`last`'s point must be a column name, optionally marked \
             descending (`last (desc taken_at)`), or a sequence of them \
             compared in order (`last (temperature, taken_at)`)",
            arg.span,
        )),
    }
}

/// `last p` (section 6.9, ADR 0037 decision 7): keep, per fiber, the row
/// with the maximal point `p`, the last row of the fiber's arrangement by
/// `p`.  The name is relative to the arrangement rather than to time
/// (ADR 0044), so it composes with the `desc` marker below.
///
/// A **reduction**, not a window: fiber-to-row, so the result is
/// `singletons` at the current key with `p` an ordinary total attribute.
/// Formally the kept row is `getLast (arrange p fiber)`, deterministic by
/// `Mensura.IsArrangement.unique` given tie-freedom.
///
/// It demands both facts the ordered reductions demand, with no special
/// case: **tie-freedom** of `p` (a grading, or `assume { arranged }`,
/// exactly as a scan), because the argmax of a tied key is not determined;
/// and **completeness** at the current key (ADR 0023), because a partial
/// bag's last row is silently wrong.
///
/// **`p` must already be an attribute.**  ADR 0037 decision 7 also
/// specifies a fused form over a key column (`demote p`, then the argmax),
/// and that form is not shipped: its completeness demand would be
/// undischargeable, since the coarsening happens inside the operation, so a
/// claim before it sits at the fine key (which ADR 0035 says nothing
/// survives) and a claim after it comes too late.  The ADR's own example
/// puts the claim in that useless position.  Rejecting the form and naming
/// the explicit spelling keeps every accepted use dischargeable.
///
/// **The dual is the same operation under a marked point** (ADR 0037
/// decision 7, direction settled): `last (desc p)` keeps the *minimal*
/// point, which is `getLast (arrange p fiber)` at the dual order, so
/// `Mensura.IsArrangement.unique` covers it at `ωᵒᵈ` with no new theorem.
/// Nothing below branches on the direction, because nothing below depends on
/// it: the dual of a total order is total and the dual of an injective key is
/// injective, so both obligations discharge by the same rules.  There is no
/// `earliest`: direction is already a value-level marker, and a dual name per
/// point-reduction would double the vocabulary.
pub(super) fn op_last(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [p_arg] = args else {
        // `last desc p` flattens to two arguments, so the arity error is
        // the likeliest way to spell the dual wrong; name the fix.
        if let [head, _] = args
            && matches!(&head.kind, ExprKind::Name(n) if n == "desc")
        {
            return Err(error(
                "`last`'s `desc` marker needs parentheses, as in \
                 `last (desc taken_at)`",
                span,
            ));
        }
        return Err(error(
            "`last` takes one point column, as in `last taken_at` or \
             `last (desc taken_at)`",
            span,
        ));
    };
    let points = point_argument(p_arg).map_err(|e| vec![e])?;

    for &(p, at) in &points {
        if table.content.key.iter().any(|c| c.name == p) {
            return Err(error(
                format!(
                    "`last` needs `{p}` in the fiber, not in the key: coarsening \
                     inside the operation would leave its completeness demand with \
                     nowhere to stand, so write the coarsening out (`demote {p}`, \
                     then the claim the fold rests on, then `last {p}`)"
                ),
                at,
            ));
        }
        let Some(point) = table.content.columns.iter().find(|c| c.name == p).cloned() else {
            return Err(error(format!("unknown column `{p}`"), at));
        };
        if !point.domain.is_orderable() {
            return Err(error(
                format!(
                    "`last` orders by `{p}`, which must land in an orderable \
                     domain (`int`, `real`, a dimensioned real, `date`, \
                     `datetime`, `instant`, or an ordered enum), found `{}`",
                    crate::resolve::type_name(&point.domain)
                ),
                at,
            ));
        }
        if table.qualifiers.totality.is_optional(p) {
            return Err(error(
                format!(
                    "`last` needs `{p}` total: a missing point has no position in \
                     the order, so there is no last row to keep"
                ),
                at,
            ));
        }
    }

    // Tie-freedom, the same discharge a scan gets (ADR 0078 decision 2): the
    // points with the key columns contain a grading or cover every column
    // (`Mensura.keyInjOn_of_gradedOn`, `Mensura.keyInjOn_of_covers`), and
    // `assume { arranged }` is the hatch for everything else.
    if table.qualifiers.arranged != Arranged::Assumed {
        let facts = FiberFacts::of(&table);
        let projected = points.iter().map(|(p, _)| p.to_string()).collect();
        if !tie_free(&facts.key, &facts.gradings, &facts.columns, &projected) {
            let names: Vec<String> = points.iter().map(|(p, _)| format!("`{p}`")).collect();
            let hint = identity_hint(
                &facts.key,
                &facts.gradings,
                &facts.columns,
                &facts.orderable,
                &projected,
            );
            return Err(error(
                format!(
                    "`last`'s point {} may have ties, so the last row is not \
                     determined: nothing says at most one row per key shares \
                     {}; {}",
                    names.join(", "),
                    if names.len() == 1 { "it" } else { "them" },
                    tie_remedy(hint)
                ),
                p_arg.span,
            ));
        }
    }

    // Completeness, the demand every reducer makes (ADR 0023): a partial
    // bag's last row is silently wrong.  A `singletons` input discharges
    // it trivially, a present key's single row being its whole fiber.
    if table.qualifiers.cardinality == Cardinality::Bag
        && table.qualifiers.completeness != Completeness::Complete
    {
        return Err(error(
            format!(
                "`last` reduces each fiber to one row, which is silently wrong \
                 on a partial bag, so it needs completeness over the current \
                 key; {}",
                completeness_remedy(&sources.completeness_remedy(&table))
            ),
            span,
        ));
    }

    // Fiber-to-row: one row per present key, so the result is `singletons`
    // and the gradings follow from the key (the conservative `sync_functional`
    // in `dispatch_op` does that, since `last` is not in its carve-out).
    table.qualifiers.cardinality = Cardinality::Singletons;
    table.qualifiers.completeness = Completeness::Complete;
    table.qualifiers.windows.clear();
    table.qualifiers.contracts.clear();
    Ok(PipeTy::Table(table))
}

/// `closed` (section 6.7, ADR 0037 decision 4): drop every window that is
/// still open and establish `Complete` at the current key on the survivors.
///
/// Not a new qualifier and not a new algebra primitive: a **new
/// establishment mechanism** for the existing completeness fact, joining
/// `assume` (ADR 0017), the registry rule (ADR 0033), and the
/// exhaustive-axis rule (ADR 0035).  It is a checked stage: it *drops* rows
/// rather than claiming over them, because an open window is not an error, it is a window whose answer
/// does not exist yet, and absence is the honest representation.
///
/// The establishment is mechanism-grade: the windowing fact supplies `size`
/// and the source contract supplies `lateness`, both enforced, so "no row of
/// this window can still arrive" is a theorem about the intake
/// (`Mensura.closedWindow_stable`) rather than a claim.  Without a
/// `lateness` declaration there is no mechanism and the stage is rejected,
/// leaving `assume { complete }` as the visible fallback.
pub(super) fn op_closed(
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    if !args.is_empty() {
        return Err(error(
            "`closed` takes no arguments: the extent comes from the `window` \
             stage and the lateness bound from the source's declaration",
            args[0].span,
        ));
    }

    // A live window column in the current key, whose point has been demoted
    // into the fiber.  That is the shape the stage is specified over, and it
    // is what makes the window a reduction target.
    let key = table.key_names();
    let live: Vec<&String> = table
        .qualifiers
        .windows
        .columns()
        .filter(|w| key.contains(*w))
        .collect();
    let [window] = live.as_slice() else {
        if live.len() > 1 {
            return Err(error(
                "`closed` needs exactly one window column in the key, and this \
                 table has several; close one grid at a time",
                span,
            ));
        }
        return Err(error(
            // ADR 0037.
            "`closed` needs a window column in the key, established by a \
             `window` stage upstream: there is none here, so there \
             is no grid whose windows could be open or closed",
            span,
        ));
    };
    let window = (*window).clone();
    let fact = table
        .qualifiers
        .windows
        .get(&window)
        .expect("the column came from the fact map")
        .clone();

    if fact.closed {
        return Err(error(
            format!(
                "`{window}`'s grid is already closed, and closing it twice says \
                 nothing new: drop this stage"
            ),
            span,
        ));
    }

    if table.content.key.iter().any(|c| c.name == fact.point) {
        return Err(error(
            format!(
                "`closed` needs `{}` in the fiber, not in the key: the window \
                 is only whole once its points are grouped into it, so \
                 `demote {}` first",
                fact.point, fact.point
            ),
            span,
        ));
    }
    if !table.content.columns.iter().any(|c| c.name == fact.point) {
        return Err(error(
            format!(
                "`closed` tests each window against its own points, and `{}` is \
                 no longer a column here: a reduction consumed it, so close the \
                 grid before reducing it",
                fact.point
            ),
            span,
        ));
    }

    let Some(contract) = &fact.contract else {
        return Err(error(
            format!(
                // ADR 0037.
                "`closed` needs a `lateness` contract on `{}` to know when a \
                 window can no longer receive a row; the source declares \
                 none, so there is no mechanism here and the claim must be \
                 made visibly with `assume {{ complete }}` instead",
                fact.point
            ),
            span,
        ));
    };

    // A watermark serves one grain (ADR 0041 decision 2), so a row can only
    // be tested against its own grain's.  The grain columns therefore have
    // to be identifiable per row, which at this point means in the key.
    let missing: Vec<&String> = contract
        .grain
        .iter()
        .filter(|g| !key.contains(*g))
        .collect();
    if !missing.is_empty() {
        let names: Vec<String> = missing.iter().map(|g| format!("`{g}`")).collect();
        return Err(error(
            format!(
                // ADR 0041.
                "`closed` needs the contract's watermark grain in the key, and \
                 {} {} no longer there: a watermark is per grain, so \
                 without it a row cannot be measured against the producer it \
                 came from",
                names.join(", "),
                if missing.len() == 1 { "is" } else { "are" }
            ),
            span,
        ));
    }

    // The establishment.  It is the *arrival*-completeness the registry
    // mechanism gives at its own key, transported to the window key: every
    // row the intake will ever accept for this window is present.  Whether a
    // device's silence was a genuinely absent reading or one lost before the
    // intake is outside the type system, the same boundary ADR 0033 draws.
    table.qualifiers.completeness = Completeness::Complete;
    // Record that this grid now has an upper bound, which is what `dense`
    // reads when it completes the grid (ADR 0038 decision 3).
    table.qualifiers.windows.mark_closed(&window);
    Ok(PipeTy::Table(table))
}

/// The window column `closed` would close if inserted where `table` stands,
/// when the stage would check there and establish completeness.  Decided by
/// running the stage itself, so a completeness diagnostic suggests `closed`
/// exactly when the suggestion would check, and never a stage that would
/// then fail on its own rules.  A table already complete has nothing to
/// establish, so it gets no suggestion.
pub(super) fn closing_window(table: &TableType) -> Option<String> {
    if table.qualifiers.completeness == Completeness::Complete {
        return None;
    }
    let closed = op_closed(PipeTy::Table(table.clone()), &[], Span::new(0, 0)).ok()?;
    let PipeTy::Table(closed) = closed else {
        return None;
    };
    let key = closed.key_names();
    closed
        .qualifiers
        .windows
        .columns()
        .find(|w| key.contains(*w))
        .cloned()
}

/// One `window` extent: a const expression of the point's difference type
/// (ADR 0036 decision 4), positive, and exact in the point's storage grain.
///
/// The same shape as a `lateness` bound (`resolve.rs::resolve_lateness`), and
/// deliberately the same diagnostics: both are compile-time durations against
/// a point column, and an author who has met one should recognize the other.
/// Unlike a bound, an extent must be strictly positive: a zero-width window
/// contains nothing and a zero stride is not a grid.
fn const_extent(
    sources: &Sources,
    arg: &Expr,
    point: &Column,
    what: &str,
) -> Result<i64, Vec<TypeError>> {
    use crate::consts::ConstValue;
    let value =
        crate::consts::eval_const_expr(arg, &sources.consts, &sources.modules).map_err(|errs| {
            errs.into_iter()
                .map(|e| te(e.message, e.span))
                .collect::<Vec<_>>()
        })?;
    match (&point.domain, &value) {
        (ColumnType::Instant, ConstValue::Real { magnitude, dim })
            if *dim == crate::units::Dimension::base("time").expect("time is a base axis") =>
        {
            match crate::temporal::whole_milliseconds(*magnitude) {
                Ok(ms) if ms > 0 => Ok(ms),
                Ok(_) => Err(error(
                    format!("`window`'s {what} must be positive"),
                    arg.span,
                )),
                Err(message) => Err(error(message, arg.span)),
            }
        }
        (ColumnType::Instant, other) => Err(error(
            format!(
                "`window`'s {what} must be a duration (`time[real]`, the \
                 difference type of `instant`), found `{}`",
                other.describe()
            ),
            arg.span,
        )),
        (ColumnType::Int, ConstValue::Int(n)) if *n > 0 => Ok(*n),
        (ColumnType::Int, ConstValue::Int(_)) => Err(error(
            format!("`window`'s {what} must be positive"),
            arg.span,
        )),
        (ColumnType::Int, other) => Err(error(
            format!(
                "`window`'s {what} must be an `int` (the difference type of \
                 `int`), found `{}`",
                other.describe()
            ),
            arg.span,
        )),
        (ColumnType::Date, _) => Err(error(
            format!(
                // ADR 0036 decision 4.
                "a window over `{}` is not yet supported: `diff(date)` is \
                 deferred",
                point.name
            ),
            arg.span,
        )),
        (ColumnType::DateTime, _) => Err(error(
            format!(
                // ADR 0073: a wall clock has no difference type.
                "a window over `{}` needs a moment: a `datetime` is a wall-clock \
                 reading with no difference type; convert it with \
                 `calendar.instant_in` and a zone, and window the `instant`",
                point.name
            ),
            arg.span,
        )),
        (other, _) => Err(error(
            format!(
                "`window` needs an orderable point column whose domain has a \
                 difference type (`instant` or `int`), and `{}` is `{}`",
                point.name,
                crate::resolve::type_name(other)
            ),
            arg.span,
        )),
    }
}
