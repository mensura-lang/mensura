//! `lookup` and `lookup_total`: joining a table on a key it can compute.

use std::collections::BTreeMap;

use mensura_syntax::{Expr, ExprKind, Span};

use crate::expr_check::{Context, Optionality, Ty, TypeError, domain_name, peel_block, type_expr};
use crate::model::ColumnType;
use crate::record::Elaborated;
use crate::table::{
    Arranged, Cardinality, Completeness, Content, Exhaustive, Functional, Qualifiers, Rectangles,
    Reductions, TableType, Windows,
};

use super::rows::elaborate_record;
use crate::refs::table_name;

use super::{PipeTy, Sources, error, expect_table, lambda_params, te};

#[derive(Clone, Copy)]
pub(super) enum JoinKind {
    Left,
    Total,
}

/// `lookup` / `lookup_total right |k, r| (.f = ...)` (section 6.4, Tier A): join a fixed
/// right table by a key over the left row. Adds the right table's non-key
/// columns; `lookup` makes them optional, `lookup_total` keeps their totality.
/// A `singletons` right table preserves cardinality and the left's
/// completeness; a `bag` right table multiplies rows in, so the result is a
/// `bag`, whole only where both sides' fibers are. Lineage is preserved. `lookup`
/// never drops a row, so it carries `exhaustive` (`lookup_exhaustive`).
/// `lookup_total` fails the view on an unmatched row rather than dropping
/// it (ADR 0065), but its facts stay those of the filter the formal model
/// proves (`lookupTotal_*`): conservative, and `exhaustive` is not carried.
/// A keyless right table takes no key function (ADR 0067 decision 4):
/// every left row matches its one fiber, under the same rules.
pub(super) fn op_join(
    sources: &Sources,
    input: PipeTy,
    args: &[&Expr],
    span: Span,
    kind: JoinKind,
) -> Result<PipeTy, Vec<TypeError>> {
    let left = expect_table(input, span)?;
    let (right_arg, key_arg) = match args {
        [right] => (right, None),
        [right, key] => (right, Some(key)),
        _ => {
            return Err(error(
                "a join expects a right table, and a key lambda when that table has a key",
                span,
            ));
        }
    };
    let Some(right_name) = table_name(right_arg) else {
        return Err(error(
            "a join's right side must be a source name",
            right_arg.span,
        ));
    };
    let right_name = &right_name;
    let right = match sources.get(right_name) {
        Some(PipeTy::Table(t)) => t,
        Some(PipeTy::Pair(..)) => {
            return Err(error(
                format!("`{right_name}` is a pair of tables, not a single join target"),
                right_arg.span,
            ));
        }
        None => {
            let message = if sources.partitions.contains_key(right_name) || right_name.contains('.')
            {
                sources.unknown(right_name)
            } else {
                format!("unknown source `{right_name}`")
            };
            return Err(error(message, right_arg.span));
        }
    };
    // The arity rule (ADR 0067 decision 4): a keyless table has no key to
    // compute, so a lookup into it takes the table alone.
    match key_arg {
        Some(key_arg) if right.content.key.is_empty() => {
            return Err(error(
                format!(
                    "`{right_name}` has no key, so a lookup into it takes no key \
                     function: drop it and write `lookup {right_name}`"
                ),
                key_arg.span,
            ));
        }
        Some(key_arg) => {
            let (params, body) = lambda_params(&[key_arg], "join", 2, key_arg.span)?;
            let ctx = Context::row(&sources.ambient, params[0], params[1], &left);
            // A block body is read through to its key record (ADR 0072).
            let (inner, body) = peel_block(&ctx, body)?;
            let key_ty = type_key(inner.as_ref().unwrap_or(&ctx), body)?;
            check_join_key(&key_ty, right_name, right, body)?;
        }
        None if !right.content.key.is_empty() => {
            let record = key_heads(right)
                .iter()
                .map(|f| format!(".{f} = ..."))
                .collect::<Vec<_>>()
                .join(", ");
            return Err(error(
                format!(
                    "a lookup into `{right_name}` needs a key function giving \
                     the key record of `{right_name}`: write `|k, r| ({record})`"
                ),
                span,
            ));
        }
        None => {}
    }

    let mut columns = left.content.columns.clone();
    let mut totality = left.qualifiers.totality.clone();
    let mut clashes = Vec::new();
    for rc in &right.content.columns {
        let clash = columns.iter().any(|c| c.name == rc.name)
            || left.content.key.iter().any(|c| c.name == rc.name);
        if clash {
            clashes.push(rc.name.as_str());
            continue;
        }
        columns.push(rc.clone());
        let optional = match kind {
            JoinKind::Left => true,
            JoinKind::Total => right.qualifiers.totality.is_optional(&rc.name),
        };
        if optional {
            totality.mark_optional(rc.name.clone());
        }
    }
    if !clashes.is_empty() {
        return Err(error(
            duplicate_columns(right_name, right, &clashes),
            right_arg.span,
        ));
    }

    // A bag on the right adds one output row per match (`lookup` in
    // `Mensura.Core.Ops`), so the result is a bag, and a fiber is whole
    // only when the left fiber and the right bags it gathers are whole.  A
    // `singletons` table's fibers are whole trivially.
    let whole = |t: &TableType| {
        t.qualifiers.completeness == Completeness::Complete
            || t.qualifiers.cardinality == Cardinality::Singletons
    };
    let (cardinality, completeness) = match right.qualifiers.cardinality {
        Cardinality::Singletons => (left.qualifiers.cardinality, left.qualifiers.completeness),
        Cardinality::Bag if whole(&left) && whole(right) => {
            (Cardinality::Bag, Completeness::Complete)
        }
        Cardinality::Bag => (Cardinality::Bag, Completeness::Incomplete),
    };

    Ok(PipeTy::Table(TableType {
        content: Content {
            key: left.content.key,
            columns,
        },
        qualifiers: Qualifiers {
            cardinality,
            totality,
            completeness,
            // A lookup is a row-wise stage, so the left side's coarse facts
            // survive it (ADR 0083, `Mensura.demote_lookup_fiberCompleteWrt`),
            // under the condition the current-key fact already has: right
            // bags that are not whole would change a row's multiplicity.
            complete_at: if whole(right) {
                left.qualifiers.complete_at.clone()
            } else {
                Default::default()
            },
            exhaustive: match kind {
                JoinKind::Left => left.qualifiers.exhaustive,
                JoinKind::Total => Exhaustive::new(),
            },
            functional: Functional::new(),
            arranged: Arranged::Unclaimed,
            // A join is not content-identity in ADR 0024's sense (it
            // widens the row), so
            // the window facts and the source's intake contracts are reset
            // conservatively (ADR 0037 decision 2).
            windows: Windows::none(),
            rectangles: Rectangles::new(),
            reductions: Reductions::new(),
            contracts: Vec::new(),
            lineage: left.qualifiers.lineage,
            // Set by `dispatch_op` from both inputs (ADR 0048).
            reach: left.qualifiers.reach,
        },
    }))
}

/// The one error for every column the right table would bring a second
/// time.  A colliding column a `demote` moved out of the key, with no
/// reducer after it, is the usual cause, and its fix is upstream: a bag
/// table that some grading makes functional once the column rejoins the
/// key (ADR 0024) is one.
fn duplicate_columns(right_name: &str, right: &TableType, clashes: &[&str]) -> String {
    let listed = clashes
        .iter()
        .map(|c| format!("`{c}`"))
        .collect::<Vec<_>>()
        .join(", ");
    let (noun, them) = if clashes.len() == 1 {
        ("column", "it")
    } else {
        ("columns", "them")
    };
    let mut message = format!(
        "the lookup into `{right_name}` would duplicate {noun} {listed}: \
         `{right_name}` brings {them}, and the input already has {them}"
    );
    let key: Vec<&str> = right.content.key.iter().map(|c| c.name.as_str()).collect();
    let demoted =
        clashes.iter().find(|c| {
            right.qualifiers.cardinality == Cardinality::Bag
                && right.qualifiers.functional.iter().any(|g| {
                    g.contains(**c) && g.iter().all(|n| n == **c || key.contains(&n.as_str()))
                })
        });
    match demoted {
        Some(d) => message.push_str(&format!(
            "; `{right_name}` demotes `{d}` without reducing its bags, so it \
             still has a row per `{d}`: reduce each bag with `map_bags`, or \
             drop `{d}` from `{right_name}`, before the lookup"
        )),
        None => message.push_str(&format!(
            "; rename or drop {them} on one side with a `flat_map` before the lookup"
        )),
    }
    message
}

/// A lookup key is a labelled record whose flattened fields are exactly the
/// right table's key columns, each total and of that column's domain
/// (ADR 0051).  A unit reference is such a record already, and so is the
/// left key `k` when the two keys share their field names.
fn check_join_key(
    key_ty: &Ty,
    right_name: &str,
    right: &TableType,
    body: &Expr,
) -> Result<(), Vec<TypeError>> {
    let span = body.span;
    let fields = key_heads(right);
    let listed = fields
        .iter()
        .map(|f| format!("`{f}`"))
        .collect::<Vec<_>>()
        .join(", ");
    // ADR 0051 decision 1: the bare single value is withdrawn.
    let Ty::Record(_) = key_ty else {
        let record = fields
            .iter()
            .map(|f| format!(".{f} = ..."))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(error(
            format!(
                "a lookup key is a record naming the key fields of `{right_name}`: \
                 write `({record})`"
            ),
            span,
        ));
    };
    let mut given = BTreeMap::new();
    let mut errs = Vec::new();
    flatten_key(key_ty, "", &mut given, &mut errs, span);

    // A unit value given bare, such as `k.machine`, is a record of the
    // unit's own key fields; when the right table holds that unit under a
    // group, name the group rather than report its fields one by one.
    if errs.is_empty()
        && let Some(group) = unlabelled_group(&given, right)
    {
        let value = dotted(body).unwrap_or_else(|| "...".to_string());
        let record = fields
            .iter()
            .map(|f| {
                if *f == group {
                    format!(".{f} = {value}")
                } else {
                    format!(".{f} = ...")
                }
            })
            .collect::<Vec<_>>()
            .join(", ");
        return Err(error(
            format!(
                "a lookup key is a record naming the key fields of `{right_name}`, \
                 and this value gives the fields of its `{group}` key field \
                 without the name: write `({record})`"
            ),
            span,
        ));
    }

    let columns: BTreeMap<&str, &ColumnType> = right
        .content
        .key
        .iter()
        .map(|c| (c.name.as_str(), &c.domain))
        .collect();
    let mut extra = false;
    for (path, (domain, opt)) in &given {
        match columns.get(path.as_str()) {
            None => {
                extra = true;
                errs.push(te(
                    format!(
                        "`{right_name}` has no key field `{path}`; its key fields \
                         are {listed}"
                    ),
                    span,
                ));
            }
            Some(want) if *want != domain => {
                let (want, got) = (domain_name(want), domain_name(domain));
                let article = if got.starts_with(['a', 'e', 'i', 'o', 'u']) {
                    "an"
                } else {
                    "a"
                };
                errs.push(te(
                    format!(
                        "`{path}` is a `{want}` key field of `{right_name}`, but the \
                         record gives {article} `{got}`"
                    ),
                    span,
                ))
            }
            // ADR 0056 decision 5: a failure is no key.
            Some(_) if opt.may_fail() => errs.push(te(
                format!(
                    "`{path}` of the key record may be invalid, and a failure \
                     is no key; discharge it with `!!` before the lookup"
                ),
                span,
            )),
            Some(_) if opt.may_be_missing() => errs.push(te(
                format!(
                    "`{path}` of the key record may be missing, and a missing value \
                     matches nothing; discharge it with `??` before the lookup"
                ),
                span,
            )),
            Some(_) => {}
        }
    }
    let mut reported: Vec<&str> = Vec::new();
    for c in &right.content.key {
        if given.contains_key(&c.name) {
            continue;
        }
        let head = c.name.split('.').next().unwrap_or(&c.name);
        if reported.contains(&head) {
            continue;
        }
        reported.push(head);
        // ADR 0051 decision 3: no prefix match; a plain column can be
        // demoted on the right instead, which makes the bag visible.
        let message = if !extra && head == c.name && !given.is_empty() {
            format!(
                "`{head}` is part of the key of `{right_name}`: name it in the \
                 key record, or `demote {head}` on `{right_name}` first to look \
                 up every row that shares the other key fields"
            )
        } else {
            format!("the key record is missing `{head}`, a key field of `{right_name}`")
        };
        errs.push(te(message, span));
    }
    if errs.is_empty() { Ok(()) } else { Err(errs) }
}

/// The right key's group whose fields the key record gives unlabelled: the
/// record's paths are exactly the group's columns with `group.` removed,
/// and none of them is a key column as it stands.
fn unlabelled_group<'a>(
    given: &BTreeMap<String, (ColumnType, Optionality)>,
    right: &'a TableType,
) -> Option<&'a str> {
    if given.is_empty()
        || right
            .content
            .key
            .iter()
            .any(|c| given.contains_key(&c.name))
    {
        return None;
    }
    key_heads(right).into_iter().find(|head| {
        let prefix = format!("{head}.");
        let inner: Vec<&str> = right
            .content
            .key
            .iter()
            .filter_map(|c| c.name.strip_prefix(prefix.as_str()))
            .collect();
        !inner.is_empty()
            && inner.len() == given.len()
            && inner.iter().all(|f| given.contains_key(*f))
    })
}

/// The source text of a name or a member path, such as `k.machine`.
fn dotted(expr: &Expr) -> Option<String> {
    match &expr.kind {
        ExprKind::Name(name) => Some(name.clone()),
        ExprKind::Member(inner, field) => Some(format!("{}.{}", dotted(inner)?, field.name)),
        _ => None,
    }
}

/// The key record's field names: each key column, a unit reference's
/// dotted columns named once by their group.
fn key_heads(right: &TableType) -> Vec<&str> {
    let mut fields: Vec<&str> = Vec::new();
    for c in &right.content.key {
        let head = c.name.split('.').next().unwrap_or(&c.name);
        if !fields.contains(&head) {
            fields.push(head);
        }
    }
    fields
}

/// Type a lookup key: a record literal field by field (its spreads
/// elaborated as in a `flat_map` row), anything else as a value.
fn type_key(ctx: &Context, expr: &Expr) -> Result<Ty, Vec<TypeError>> {
    let ExprKind::Record(items) = &expr.kind else {
        return type_expr(ctx, expr);
    };
    let mut fields = BTreeMap::new();
    let mut errs = Vec::new();
    for field in elaborate_record(ctx, items)? {
        match field {
            Elaborated::Field(f) => match type_key(ctx, &f.value) {
                Ok(ty) => {
                    fields.insert(f.name.name.clone(), ty);
                }
                Err(e) => errs.extend(e),
            },
            Elaborated::Spread {
                name,
                value: (ty, _),
            } => {
                fields.insert(name, ty);
            }
        }
    }
    if errs.is_empty() {
        Ok(Ty::Record(fields))
    } else {
        Err(errs)
    }
}

/// Flatten a key record to its dotted value fields, as a compound key
/// flattens to dotted columns.
fn flatten_key(
    ty: &Ty,
    prefix: &str,
    out: &mut BTreeMap<String, (ColumnType, Optionality)>,
    errs: &mut Vec<TypeError>,
    span: Span,
) {
    match ty {
        Ty::Record(fields) => {
            for (name, t) in fields {
                let path = if prefix.is_empty() {
                    name.clone()
                } else {
                    format!("{prefix}.{name}")
                };
                flatten_key(t, &path, out, errs, span);
            }
        }
        Ty::Value { domain, opt, .. } => {
            out.insert(prefix.to_string(), (domain.clone(), *opt));
        }
        _ => errs.push(te(
            format!("`{prefix}` of the key record is not a single value"),
            span,
        )),
    }
}
