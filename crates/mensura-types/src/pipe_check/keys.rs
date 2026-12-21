//! The key moves: `promote`, `demote`, `pivot`, and `unpivot`.

use mensura_syntax::{Expr, ExprKind, Span};

use crate::expr_check::TypeError;
use crate::model::ColumnType;
use crate::table::{Cardinality, Column, Completeness, Lineage, TableType};

use super::{PipeTy, error, expect_table, is_group_prefix, te};

/// The key move a `group_by` target stands for (ADR 0084): the columns
/// that leave the key, or the attributes that join it, in the order
/// `demote` and `promote` take them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum KeyMove {
    Demote(Vec<String>),
    Promote(Vec<String>),
    /// A mixed target: the key columns it leaves out are demoted, then
    /// the attributes it names are promoted.
    Both {
        demote: Vec<String>,
        promote: Vec<String>,
    },
}

/// Why a `group_by` target names no single key move.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum GroupByError {
    /// The target name at this position is not a column.
    Unknown(usize),
    /// The target name at this position repeats an earlier one.
    Repeated(usize),
    /// The target is the current key.
    Unchanged,
    /// The target leaves out these key columns and adds these attributes.
    Mixed {
        dropped: Vec<String>,
        added: Vec<String>,
    },
}

/// The move from a table's `key`, with attributes `attrs`, to the key
/// `target`: shared by the checker and the runtime, so both read a
/// `group_by` as the same `demote` or `promote` (ADR 0084).
pub fn group_by_move(
    key: &[&str],
    attrs: &[&str],
    target: &[&str],
) -> Result<KeyMove, GroupByError> {
    for (i, name) in target.iter().enumerate() {
        if target[..i].contains(name) {
            return Err(GroupByError::Repeated(i));
        }
        if !key.contains(name) && !attrs.contains(name) {
            return Err(GroupByError::Unknown(i));
        }
    }
    let dropped: Vec<String> = key
        .iter()
        .filter(|c| !target.contains(c))
        .map(|c| c.to_string())
        .collect();
    let added: Vec<String> = target
        .iter()
        .filter(|c| !key.contains(c))
        .map(|c| c.to_string())
        .collect();
    match (dropped.is_empty(), added.is_empty()) {
        (true, true) => Err(GroupByError::Unchanged),
        (false, true) => Ok(KeyMove::Demote(dropped)),
        (true, false) => Ok(KeyMove::Promote(added)),
        (false, false) => Ok(KeyMove::Both {
            demote: dropped,
            promote: added,
        }),
    }
}

/// `group_by cols` (ADR 0084): the target's names, or none for `()`, and
/// the span of each.  Anything else is a computed key, which is rejected
/// with the way to compute it as a column first.
pub(super) fn group_by_target<'a>(
    args: &[&'a Expr],
    span: Span,
) -> Result<Vec<(&'a str, Span)>, Vec<TypeError>> {
    match args {
        [] => Err(error(
            "`group_by` needs the target key: column names, or `()` for the \
             empty key",
            span,
        )),
        [arg] if matches!(&arg.kind, ExprKind::Record(items) if items.is_empty()) => Ok(Vec::new()),
        _ => {
            let mut names = Vec::new();
            let mut errs = Vec::new();
            for arg in args {
                match &arg.kind {
                    ExprKind::Name(name) => names.push((name.as_str(), arg.span)),
                    _ => errs.push(not_a_column_name(
                        arg,
                        "`group_by` takes column names, or `()` alone for the \
                         empty key; to group by a computed value, compute it as a \
                         column in a `flat_map` first, then group by that column",
                    )),
                }
            }
            if errs.is_empty() {
                Ok(names)
            } else {
                Err(errs)
            }
        }
    }
}

/// The `group_by` diagnostics, in words, at the target names' spans.
pub(super) fn group_by_error(
    table: &TableType,
    target: &[(&str, Span)],
    err: GroupByError,
    span: Span,
) -> TypeError {
    let group = |name: &str| {
        is_group_prefix(&table.content.key, name) || is_group_prefix(&table.content.columns, name)
    };
    match err {
        GroupByError::Unknown(i) => {
            let (name, at) = target[i];
            if group(name) {
                te(group_message(name), at)
            } else {
                let cols = table.content.key.iter().chain(&table.content.columns);
                let hint = crate::suggest::suffix(name, cols.map(|c| c.name.clone()));
                te(format!("unknown column `{name}`{hint}"), at)
            }
        }
        GroupByError::Repeated(i) => {
            let (name, at) = target[i];
            te(format!("`group_by` names `{name}` more than once"), at)
        }
        GroupByError::Unchanged => te(
            "`group_by` names the table's current key, so nothing moves; \
             remove the stage",
            span,
        ),
        GroupByError::Mixed { dropped, added } => {
            let names: Vec<&str> = target.iter().map(|(n, _)| *n).collect();
            te(
                format!(
                    "`group_by` would both move {} out of the key and {} into \
                     it; write two stages: `demote {} |> group_by {}`",
                    quoted(&dropped),
                    quoted(&added),
                    dropped.join(" "),
                    names.join(" "),
                ),
                span,
            )
        }
    }
}

/// The deferral of key moves on a flattened compound component (ADR 0032).
pub(super) fn group_message(name: &str) -> String {
    format!(
        "`{name}` is a unit-reference group; key moves on its components are \
         not yet supported"
    )
}

/// A key-move argument written as a dotted name (`machine.id`): the
/// flattened column of a unit reference, whose moves are deferred with
/// the group's (ADR 0032).  `None` for any other expression.
pub(super) fn dotted_component(arg: &Expr) -> Option<String> {
    match &arg.kind {
        ExprKind::Name(name) => Some(name.to_string()),
        ExprKind::Member(base, field) => {
            dotted_component(base).map(|base| format!("{base}.{}", field.name))
        }
        _ => None,
    }
}

/// The deferral for a dotted component, or the operation's own message
/// for any other argument that is not a column name.
pub(super) fn not_a_column_name(arg: &Expr, otherwise: &str) -> TypeError {
    match &arg.kind {
        ExprKind::Member(..) => match dotted_component(arg) {
            Some(dotted) => te(
                format!(
                    "`{dotted}` is a component of a unit reference; key moves \
                     on its components are not yet supported"
                ),
                arg.span,
            ),
            None => te(otherwise.to_string(), arg.span),
        },
        _ => te(otherwise.to_string(), arg.span),
    }
}

fn quoted(cols: &[String]) -> String {
    let names: Vec<String> = cols.iter().map(|c| format!("`{c}`")).collect();
    names.join(", ")
}

/// `promote cols` (section 6.3, Tier A): promote each named column into the
/// key. A column must be total to enter the key (ADR 0013, and the
/// `demote_promote` inverse-domain side condition, ADR 0024); lineage is
/// preserved. Completeness is re-derived from the graded cardinality
/// (ADR 0035): a result graded `singletons` is `Complete` (a present
/// singleton fiber is its whole fiber, `fiberCompleteWrt_of_functional`,
/// and this is what restores the fact on a `demote c |> promote c` round
/// trip, keeping the pair truly inverse), and a `bag` result preserves the
/// incoming fact, since refining the key partitions each fiber by row
/// content and a whole fiber partitions into whole sub-fibers.
/// `exhaustive` is **forfeited**,
/// against ADR 0020 section 2's "preserved" sketch: the promoted column
/// refines the residual key, which can cut a fiber (rows
/// `(s, math, score=5)` and `(s, port, score=7)` are exhaustive in the
/// subject axis at residual key `s`, but not at `(s, 5)` after
/// `promote score`), so the carry is unsound as stated.
///
/// Cardinality is **derived from the gradings** (ADR 0024): the gradings are
/// facts about the flat table, so the move leaves them untouched and re-runs
/// the subset check against the grown key. A `singletons` input stays
/// `singletons` (`promote_functional`), and a `bag` whose grading fits the
/// new key becomes `singletons`, the consumption being definitional (the
/// grading *is* `Functional (promote T)` for the promoted columns).
pub(super) fn op_promote(
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    if args.is_empty() {
        return Err(error("`promote` needs at least one column", span));
    }
    let mut errs = Vec::new();
    let mut cols: Vec<(&str, Span)> = Vec::new();
    for arg in args {
        let ExprKind::Name(col) = &arg.kind else {
            errs.push(not_a_column_name(arg, "`promote` expects column names"));
            continue;
        };
        cols.push((col, arg.span));
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    // A fact at the key being refined survives as a fact at that coarser
    // key (ADR 0083, `Mensura.promote_keeps_coarse`).
    table.record_complete_key();
    for (col, span) in &cols {
        if let Err(e) = promote_to_key(&mut table, col, *span) {
            errs.push(e);
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    table.qualifiers.exhaustive.clear();
    table.derive_cardinality();
    // A graded `singletons` result re-derives `Complete` (ADR 0035): a
    // present singleton fiber is whole (`fiberCompleteWrt_of_functional`).
    // A `bag` result keeps the incoming fact (fiber splitting preserves
    // whole fibers); no clearing arm, unlike `demote`, because refining a
    // key never merges fibers.
    if table.qualifiers.cardinality == Cardinality::Singletons {
        table.qualifiers.completeness = Completeness::Complete;
    }
    table.derive_complete_at();
    Ok(PipeTy::Table(table))
}

fn promote_to_key(table: &mut TableType, col: &str, span: Span) -> Result<(), TypeError> {
    if table.content.key.iter().any(|c| c.name == col) {
        return Err(te(format!("`{col}` is already in the key"), span));
    }
    let Some(pos) = table.content.columns.iter().position(|c| c.name == col) else {
        if is_group_prefix(&table.content.columns, col) {
            return Err(te(
                format!(
                    // ADR 0032.
                    "`{col}` is a unit-reference group; key moves on its \
                     components are not yet supported"
                ),
                span,
            ));
        }
        return Err(te(format!("unknown column `{col}`"), span));
    };
    let domain = &table.content.columns[pos].domain;
    if !domain.is_key_eligible() {
        // A plain `real` casts to an `int` to group by; a quantity does not
        // cast, since the cast would drop its dimension.
        let fix = if matches!(domain, ColumnType::Real) {
            format!(
                "; to group by it, make an `int` from it in a `flat_map` first, \
                 as `.bucket = cast[int, round] r.{col}`, and promote that"
            )
        } else {
            String::new()
        };
        return Err(te(
            format!(
                "`promote` cannot promote `{col}`: its type is not key-eligible \
                 (a continuous `real` measurement is not an identity){fix}"
            ),
            span,
        ));
    }
    if table.qualifiers.totality.is_optional(col) {
        return Err(te(
            format!("`promote` requires `{col}` to be total; narrow it first"),
            span,
        ));
    }
    let column = table.content.columns.remove(pos);
    table.content.key.push(column);
    Ok(())
}

/// `demote cols` (section 6.3, Tier B, ADR 0017 as amended by ADR 0023 and
/// ADR 0035): drop key components into the non-key part. Content: the named
/// key columns become ordinary columns. Cardinality: **derived from the
/// gradings** (ADR 0024): the move leaves the gradings untouched and re-runs
/// the subset check against the shrunken key, so a genuine coarsening
/// rises to `bag` (no grading fits the retained key) while the round trip
/// `promote c |> demote c` re-derives `singletons` from the source
/// grading (`demote_promote`). Completeness: **re-derived from the graded
/// cardinality** (ADR 0035): a `singletons` result is `Complete` (a present
/// singleton fiber is its whole fiber, `fiberCompleteWrt_of_functional`),
/// while a genuine coarsening **clears** the fact, since merging fibers
/// turns an absent fine key into a gap inside a coarse fiber
/// (ADR 0035's recorded fiber-gap counterexample); a reducer over the
/// coarsened bag
/// establishes the fact after the `demote`, never before. Lineage:
/// **dropped** (`demote_not_preservesDisjoint`), the lineage break that
/// keeps `demote` Tier B on its own.
pub(super) fn op_demote(
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    if args.is_empty() {
        return Err(error("`demote` needs at least one column", span));
    }
    let mut errs = Vec::new();
    let mut to_drop: Vec<String> = Vec::new();
    for arg in args {
        let ExprKind::Name(col) = &arg.kind else {
            errs.push(not_a_column_name(arg, "`demote` expects column names"));
            continue;
        };
        if !table.content.key.iter().any(|c| &c.name == col) {
            if is_group_prefix(&table.content.key, col) {
                errs.push(te(
                    format!(
                        // ADR 0032.
                        "`{col}` is a unit-reference group; key moves on its \
                         components are not yet supported"
                    ),
                    arg.span,
                ));
            } else {
                errs.push(te(format!("not a key column `{col}`"), arg.span));
            }
            continue;
        }
        if to_drop.contains(col) {
            errs.push(te(
                format!("`demote` names `{col}` more than once"),
                arg.span,
            ));
            continue;
        }
        to_drop.push(col.clone());
    }
    if !errs.is_empty() {
        return Err(errs);
    }
    let was_complete = table.qualifiers.completeness == Completeness::Complete;
    // Demoting every key column leaves the empty key, one fiber (ADR 0067
    // decision 2): the coarsest demotion, under the same rules.
    // Move each dropped key column into the non-key part.
    let (dropped, kept): (Vec<Column>, Vec<Column>) = table
        .content
        .key
        .drain(..)
        .partition(|c| to_drop.contains(&c.name));
    table.content.key = kept;
    table.content.columns.extend(dropped);
    table.derive_cardinality();
    // Was the coarsening along axes already known rectangular?  `exhaustive`
    // (ADR 0020) says every residual key present carries its row for *every*
    // variant of the axis, which is exactly the absence the clearing rule
    // below guards against, so the two facts compose (ADR 0035, open
    // questions): the coarse bag at a present key is the union of the fibers
    // over the axis, exhaustiveness makes every one of them present, and
    // fiber-completeness makes each whole, so the union is whole.  Multi-
    // column demotes chain, hence `all`.
    //
    // A completed window grid (ADR 0038 decision 4) is the second fact with
    // this shape, and the same argument covers it: `dense` materialized every
    // slot between the entity's declared lower bound and the closed upper
    // bound, so the coarse fiber is the whole rectangle rather than a sample
    // of it (`Mensura.demote_fiberCompleteWrt_dense`).  This is the one place
    // a genuinely coarsening `demote` re-establishes completeness from a
    // checked fact, and it is available only over a grid, where the step is a
    // compile-time constant and closedness bounds the run above.
    let rectangular = was_complete
        && !to_drop.is_empty()
        && to_drop.iter().all(|c| {
            table.qualifiers.exhaustive.contains(c.as_str())
                || table.qualifiers.rectangles.contains(c.as_str())
        });
    // Completeness is re-derived from the graded cardinality (ADR 0035): the
    // fact is about the current key against a fixed intended population, and
    // a genuine coarsening forfeits it, because a whole key absent at the
    // fine key becomes a gap inside a coarse fiber
    // (ADR 0035's recorded fiber-gap counterexample; the reference-relative
    // `demote_completeWrt` remains true but co-coarsens the reference, which
    // is not what the reducing `map_bags` consumes). At a graded
    // `singletons` result (an exact ADR 0024 round trip) the fact is
    // re-derived instead: a present singleton fiber is its whole fiber
    // (`fiberCompleteWrt_of_functional`), which keeps the key moves a true
    // inverse pair on the whole qualifier vector.
    table.qualifiers.completeness = match table.qualifiers.cardinality {
        Cardinality::Singletons => Completeness::Complete,
        // A coarsening along exhaustive axes only is not a genuine loss:
        // see `rectangular` above.
        Cardinality::Bag if rectangular => Completeness::Complete,
        Cardinality::Bag => Completeness::Incomplete,
    };
    // A fact recorded at a key the new key contains survives the
    // coarsening and makes the result `Complete` (ADR 0083): the rows are
    // unchanged, and grouping them by that set still gives whole bags.
    table.derive_complete_at();
    table.qualifiers.lineage = Lineage::dropped();
    // `exhaustive` is forfeited: ADR 0020 section 2 sketches the retained-axis
    // carry (a union of full fibers is full), but the key-changing propagation
    // rows are the ADR's open formal work item, so the checker stays
    // conservative until they are mechanized.
    table.qualifiers.exhaustive.clear();
    // The grid fact is consumed here and spent: it says the window column's
    // values are the whole grid *per residual key*, which is a statement
    // about the key this move just changed.
    table.qualifiers.rectangles.clear();
    Ok(PipeTy::Table(table))
}

/// `unpivot name value` (section 6.6, Tier A, ADR 0020): fold **all**
/// attribute columns, which must share one domain, into one `value` column,
/// spreading their *names* into a new `enum` key column `name`. A missing
/// cell yields no row (drop semantics), so `value` is total by construction
/// (`unpivotDrop_minimal`). Cardinality and lineage are preserved
/// (`unpivotDrop_splitSafe`, `unpivotDrop_preservesDisjoint`). Establishes
/// `exhaustive(name)` exactly when every folded column is total
/// (`unpivotDrop_exhaustive`); an optional folded column drops cells, which
/// leaves holes and forfeits the row-presence facts.
pub(super) fn op_unpivot(
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [name_arg, value_arg] = args else {
        return Err(error(
            "`unpivot` takes a name column and a value column; it folds all \
             attribute columns (project first to exclude one)",
            span,
        ));
    };
    let ExprKind::Name(name_col) = &name_arg.kind else {
        return Err(error(
            "`unpivot`'s name column must be an identifier",
            name_arg.span,
        ));
    };
    let ExprKind::Name(value_col) = &value_arg.kind else {
        return Err(error(
            "`unpivot`'s value column must be an identifier",
            value_arg.span,
        ));
    };
    if name_col == value_col {
        return Err(error(
            "`unpivot`'s name and value columns must differ",
            name_arg.span,
        ));
    }

    // The fold is total over the attributes (exclusion is upstream
    // projection), and they must share one domain.
    let Some(first) = table.content.columns.first() else {
        return Err(error(
            "`unpivot` needs at least one attribute column to fold",
            span,
        ));
    };
    let domain = first.domain.clone();
    let mut errs = Vec::new();
    for c in &table.content.columns[1..] {
        if c.domain != domain {
            errs.push(te(
                format!(
                    "`unpivot` folds all attribute columns, which must share one \
                     domain; `{}` differs (project it away first)",
                    c.name
                ),
                span,
            ));
        }
    }

    // The new name and value columns must not collide with a key column
    // (every attribute is folded, so only the key survives the fold).
    for (arg, new_col) in [(name_arg, name_col), (value_arg, value_col)] {
        if table.content.key.iter().any(|c| &c.name == new_col) {
            errs.push(te(
                format!("`unpivot` would duplicate column `{new_col}`"),
                arg.span,
            ));
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }

    // Fold: the attribute names become the `name` enum key, their cells the
    // `value` column. A known cell keeps its row, a missing cell yields none,
    // so `value` is total regardless of the folded columns' totality.
    let folded: Vec<String> = table
        .content
        .columns
        .iter()
        .map(|c| c.name.clone())
        .collect();
    let all_total = folded.iter().all(|c| table.qualifiers.totality.is_total(c));
    table.content.columns.clear();
    for col in &folded {
        table.qualifiers.totality.narrow(col);
    }
    table.content.columns.push(Column {
        name: value_col.clone(),
        domain,
    });
    table.content.key.push(Column {
        name: name_col.clone(),
        domain: ColumnType::Enum {
            name: name_col.clone(),
            variants: folded,
            // Column names carry no intended order: the enum is unordered.
            ordered: false,
        },
    });
    // A pre-existing row-presence fact would survive a total fold (ADR 0020
    // section 2), but that carry crosses a key change, which is the ADR's
    // open formal work item; the checker keeps only the fact it can establish
    // by mechanism.
    table.qualifiers.exhaustive.clear();
    if all_total {
        table.qualifiers.exhaustive.insert(name_col.clone());
    } else {
        // Dropped cells leave holes in the fibers: nothing is established,
        // and the input's completeness fact is forfeited with the rows.
        table.qualifiers.completeness = Completeness::Incomplete;
    }
    Ok(PipeTy::Table(table))
}

/// `pivot name value` (section 6.6, Tier B, ADR 0020): the inverse of
/// `unpivot`, in one form. `name` must be an enum-domained **key** column
/// (`promote` promotes an attribute first); the input must be
/// `singletons` with `value` as its only attribute (the key discipline is
/// what makes each spread cell well-defined). It consumes **no completeness
/// fact**: an absent (key, variant) row becomes a missing cell, and the
/// spread columns are total iff `exhaustive(name)` holds and `value` is
/// total (`pivot_total_of_exhaustive`; the total `value` column is the
/// `Minimal` hypothesis). Not split-invariant, so lineage is dropped
/// (`pivot_not_splitInvariant`).
pub(super) fn op_pivot(
    input: PipeTy,
    args: &[&Expr],
    span: Span,
) -> Result<PipeTy, Vec<TypeError>> {
    let mut table = expect_table(input, span)?;
    let [name_arg, value_arg] = args else {
        return Err(error(
            "`pivot` takes a name column and a value column",
            span,
        ));
    };
    let ExprKind::Name(name_col) = &name_arg.kind else {
        return Err(error(
            "`pivot`'s name column must be an identifier",
            name_arg.span,
        ));
    };
    let ExprKind::Name(value_col) = &value_arg.kind else {
        return Err(error(
            "`pivot`'s value column must be an identifier",
            value_arg.span,
        ));
    };
    if name_col == value_col {
        return Err(error(
            "`pivot`'s name and value columns must differ",
            value_arg.span,
        ));
    }

    // `name` spreads a key column; an attribute is rejected with the
    // composition hint (ADR 0020: the bag long form is `promote` away).
    let Some(idx_pos) = table.content.key.iter().position(|c| &c.name == name_col) else {
        if table.content.columns.iter().any(|c| &c.name == name_col) {
            return Err(error(
                format!(
                    "`pivot` spreads a key column; promote `{name_col}` with \
                     `promote {name_col}` first"
                ),
                name_arg.span,
            ));
        }
        return Err(error(format!("unknown column `{name_col}`"), name_arg.span));
    };
    let ColumnType::Enum { variants, .. } = table.content.key[idx_pos].domain.clone() else {
        return Err(error(
            format!("`pivot` requires `{name_col}` to be a finite-enumerable enum"),
            name_arg.span,
        ));
    };
    // A table keyed by `name` alone spreads to a keyless one: one wide row,
    // or none (ADR 0067 decision 3).
    if table.qualifiers.cardinality != Cardinality::Singletons {
        return Err(error(
            "`pivot` requires a singletons input: each (key, name) cell must hold \
             at most one value; aggregate upstream first",
            span,
        ));
    }
    let Some(value_pos) = table
        .content
        .columns
        .iter()
        .position(|c| &c.name == value_col)
    else {
        return Err(error(
            format!("unknown column `{value_col}`"),
            value_arg.span,
        ));
    };
    if table.content.columns.len() != 1 {
        return Err(error(
            format!(
                "`pivot` requires `{value_col}` to be the only attribute column; \
                 drop or aggregate the others first"
            ),
            span,
        ));
    }
    let value_domain = table.content.columns[value_pos].domain.clone();
    // A spread variant must not collide with a retained key column (the
    // name key and value column are about to be removed).
    let mut errs = Vec::new();
    for variant in &variants {
        if table
            .content
            .key
            .iter()
            .any(|c| &c.name == variant && &c.name != name_col)
        {
            errs.push(te(
                format!("`pivot` would duplicate column `{variant}`"),
                name_arg.span,
            ));
        }
    }
    if !errs.is_empty() {
        return Err(errs);
    }

    table.content.key.remove(idx_pos);
    table.content.columns.clear();
    // The totality upgrade (ADR 0020): the rectangle supplies the row at
    // every (key, variant) and the total value column supplies the value in
    // it (`pivot_total_of_exhaustive`). A single-variant enum is exhaustive
    // trivially (`exhaustive_of_subsingleton`). Otherwise a spread cell may
    // be absent-row-turned-missing, so the columns are optional.
    let value_total = table.qualifiers.totality.is_total(value_col);
    let rectangle = table.qualifiers.exhaustive.contains(name_col.as_str()) || variants.len() == 1;
    let spread_total = rectangle && value_total;
    table.qualifiers.totality.narrow(value_col);
    for variant in variants {
        if !spread_total {
            table.qualifiers.totality.mark_optional(variant.clone());
        }
        table.content.columns.push(Column {
            name: variant,
            domain: value_domain.clone(),
        });
    }
    // The name axis leaves the key, consuming its fact. A fact over another
    // axis of the residual key would survive (ADR 0020 section 2), but that
    // carry crosses a key change, the ADR's open formal work item, so the
    // checker stays conservative.
    table.qualifiers.exhaustive.clear();
    table.qualifiers.lineage = Lineage::dropped();
    Ok(PipeTy::Table(table))
}
