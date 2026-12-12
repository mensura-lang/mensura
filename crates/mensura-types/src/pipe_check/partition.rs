//! Partitions (ADR 0050): checking a partition's parts and a view's demands
//! against them.

use std::collections::BTreeSet;

use mensura_syntax::{PartRef, PartitionDecl, Span};

use crate::expr_check::{Context, Optionality, Ty, TypeError, type_expr};
use crate::model::ColumnType;
use crate::reach::{SplitReach, key_reads};
use crate::table::TableType;

use super::split::split_side;
use super::{PartitionInfo, PipeTy, Sources, error, key_columns, lambda_params, split_id, te};

/// The errors of confinement to `P.part` for a table whose entry at `P` is
/// `entry`, reported at `at`; `subject` names the table in the message.
fn confinement_errors(
    info: &PartitionInfo,
    partition: &str,
    part: &str,
    entry: Option<&SplitReach>,
    subject: &str,
    at: Span,
) -> Vec<TypeError> {
    // The parts the table's values depend on: one side, both, or, for a
    // table that reads the source outside its parts, every part.
    let touched: Vec<&str> = match entry.and_then(|s| s.touched.side()) {
        Some(s) => vec![info.part_at(s)],
        None => info.parts.iter().map(String::as_str).collect(),
    };
    // A statistic keyed by the predicate's fields and looked up with them
    // carried reads only the reader's part (ADR 0066), and serves every
    // part; one computed from `part` alone has none of the other parts' keys.
    // Offered only when those fields group several rows of the source: a
    // statistic keyed by its whole key is one row each (ADR 0067).
    let reads: BTreeSet<&String> = entry.map(|s| s.reads.iter().collect()).unwrap_or_default();
    let groups = !reads.is_empty() && reads.len() < info.source_key.len();
    let aligned_fix = if groups {
        let names: Vec<String> = reads.iter().map(|f| format!("`{f}`")).collect();
        let carry: Vec<String> = reads.iter().map(|f| format!(".{f} = k.{f}")).collect();
        format!(
            ", or compute one statistic per {}, which the partition's predicate \
             reads, and carry {} in the lookup key (`{}`)",
            names.join(" and "),
            if reads.len() == 1 {
                "that field"
            } else {
                "those fields"
            },
            carry.join(", ")
        )
    } else {
        String::new()
    };
    let mut errs = Vec::new();
    for q in touched {
        if info.flows(q, part) {
            continue;
        }
        errs.push(te(
            format!(
                "{subject} depends on rows of part `{q}` of `{partition}`, which does not \
                 flow into `{part}`; compute the statistic from `{partition}.{part}` \
                 instead{aligned_fix}"
            ),
            at,
        ));
        if let Some(widened) = entry.and_then(|s| s.widened) {
            errs.push(te(
                format!("this stage made the table depend on part `{q}`"),
                widened,
            ));
        }
    }
    errs
}

/// What a view's output demands of each partition (ADR 0050 decisions 3
/// and 4).  A view `in P.p` is confined to `p` and has no row outside it:
/// every row comes from `p`, or from a table that is not `P`'s source.  A
/// view without one, whose rows all come from one part, is confined to
/// that part.  The part rows come from is the side reach's `supported`
/// records, which only the row providers change, so a statistic demoted
/// past the predicate's fields keeps it.  `name` is the view's name, where
/// the inferred demand is reported.
pub fn view_demands(
    sources: &Sources,
    table: &TableType,
    declared: Option<&PartRef>,
    name: Span,
) -> Vec<TypeError> {
    let reach = &table.qualifiers.reach;
    let mut errs = Vec::new();
    if let Some(d) = declared {
        let partition = d.partition.name.as_str();
        let part = d.part.name.as_str();
        match sources.partitions.get(partition) {
            None if sources.get(partition).is_some() => errs.push(te(
                format!("`{partition}` is a table, not a partition; a view is in a part, as `P.p`"),
                d.partition.span,
            )),
            None => errs.push(te(
                format!("unknown partition `{partition}`"),
                d.partition.span,
            )),
            Some(info) if !info.parts.iter().any(|p| p == part) => {
                errs.push(te(sources.unknown(&format!("{partition}.{part}")), d.span))
            }
            Some(_) => {}
        }
    }
    for (partition, info) in &sources.partitions {
        let entry = reach.splits.get(&info.id);
        let origin = entry.and_then(|s| s.supported);
        let named = declared
            .filter(|d| d.partition.name == *partition)
            .filter(|d| info.parts.contains(&d.part.name));
        let Some(d) = named else {
            // Inferred: the part the rows come from, if one.
            if let Some(side) = origin {
                let part = info.part_at(side);
                errs.extend(confinement_errors(
                    info,
                    partition,
                    part,
                    entry,
                    &format!("this view's rows come from part `{part}`, and it"),
                    name,
                ));
            }
            continue;
        };
        let part = d.part.name.as_str();
        if entry.is_none() && reach.roots.is_disjoint(&info.roots) {
            errs.push(te(
                format!("this view does not derive from `{partition}`, so it cannot be in one of its parts"),
                d.span,
            ));
            continue;
        }
        // Rows from a table outside `P`'s source are foreign to it and lie in
        // no part; any other row must come from `p`.
        let rows_from_source = !reach.row_roots.is_disjoint(&info.roots);
        if rows_from_source && origin.map(|s| info.part_at(s)) != Some(part) {
            let cause = match (entry, origin) {
                (None, _) => {
                    format!("it reads `{partition}`'s source directly, not one of its parts")
                }
                (_, Some(other)) => format!("its rows come from part `{}`", info.part_at(other)),
                (_, None) => "a union or population brought in rows of another part".to_string(),
            };
            errs.push(te(
                format!("this view is in part `{part}` of `{partition}`, but it has rows outside it: {cause}"),
                d.span,
            ));
            // Rows of another part are values of it too; one message is
            // enough.
            continue;
        }
        errs.extend(confinement_errors(
            info,
            partition,
            part,
            entry,
            &format!("this view is in part `{part}`, and it"),
            d.span,
        ));
    }
    errs
}

/// A checked partition: the partition's identity and flow, and each part's
/// table by part name.
pub type CheckedPartition = (PartitionInfo, Vec<(String, TableType)>);

/// Check a `partition` declaration against its source (ADR 0050 decisions
/// 1, 2, and 5), returning what a view's demands need and each part's
/// table.  A part is a side of a split of the source under the
/// partition's own identity, so lineage and reach treat it as they treat a
/// `split` side, with one identity for the whole program.
pub fn type_partition(
    sources: &Sources,
    decl: &PartitionDecl,
) -> Result<CheckedPartition, Vec<TypeError>> {
    let mut errs = Vec::new();
    let names: Vec<&str> = decl.parts.iter().map(|p| p.name.name.as_str()).collect();
    let mut seen = BTreeSet::new();
    for p in &decl.parts {
        if !seen.insert(p.name.name.as_str()) {
            errs.push(te(format!("duplicate part `{}`", p.name.name), p.name.span));
        }
    }
    let last = decl.parts.len() - 1;
    for (i, p) in decl.parts.iter().enumerate() {
        match (&p.predicate, i == last) {
            (None, false) => errs.push(te("`otherwise` may only be the last part", p.body_span)),
            (Some(_), true) => errs.push(te(
                "the last part of a partition must be `otherwise`",
                p.body_span,
            )),
            _ => {}
        }
    }

    // The flow: known parts, no self-edge, acyclic, and transitively
    // closed.
    let mut flow: BTreeSet<(String, String)> = BTreeSet::new();
    for e in &decl.flow {
        let mut known = true;
        for end in [&e.from, &e.to] {
            if !names.contains(&end.name.as_str()) {
                known = false;
                errs.push(te(
                    format!("unknown part `{}` in the flow", end.name),
                    end.span,
                ));
            }
        }
        if !known {
            continue;
        }
        if e.from.name == e.to.name {
            errs.push(te(
                format!(
                    "every part reads itself, so the flow does not state `{0} -> {0}`",
                    e.from.name
                ),
                e.span,
            ));
            continue;
        }
        if !flow.insert((e.from.name.clone(), e.to.name.clone())) {
            errs.push(te(
                format!("the flow states `{} -> {}` twice", e.from.name, e.to.name),
                e.span,
            ));
        }
    }
    let edge_span = |a: &str, b: &str| {
        decl.flow
            .iter()
            .find(|e| e.from.name == a && e.to.name == b)
            .map_or(decl.span, |e| e.span)
    };
    for (p, q) in &flow {
        if p < q && flow.contains(&(q.clone(), p.clone())) {
            errs.push(te(
                format!("the flow between `{p}` and `{q}` runs both ways, so the parts are not separated"),
                edge_span(q, p),
            ));
        }
    }
    for (p, q) in &flow {
        for (q2, r) in &flow {
            if q == q2 && p != r && !flow.contains(&(p.clone(), r.clone())) {
                errs.push(te(
                    format!(
                        "the flow `{q} -> {r}` and `{p} -> {q}` let `{p}` reach `{r}`, so the \
                         flow must also state `{p} -> {r}`"
                    ),
                    edge_span(q, r),
                ));
            }
        }
    }
    // A longer cycle needs every edge closed transitively, which yields a
    // two-way pair, reported above; so acyclicity needs no separate pass.

    let source = match sources.get(&decl.source.name) {
        Some(PipeTy::Table(t)) => Some(t.clone()),
        Some(PipeTy::Pair(..)) => {
            errs.push(te(
                format!("`{}` is a pair of tables, not a source", decl.source.name),
                decl.source.span,
            ));
            None
        }
        None => {
            errs.push(te(sources.unknown(&decl.source.name), decl.source.span));
            None
        }
    };

    // Two parts in the first slice: reach records a split's touch as one
    // side or both (ADR 0050 decision 5).
    if decl.parts.len() != 2 {
        errs.push(te(
            format!(
                "a partition into {} parts is not yet supported; write exactly two parts",
                decl.parts.len()
            ),
            decl.name.span,
        ));
    }
    let Some(source) = source else {
        return Err(errs);
    };
    if !errs.is_empty() {
        return Err(errs);
    }
    let first = &decl.parts[0];
    let Some(predicate) = &first.predicate else {
        return Err(errs);
    };
    let (params, body) = lambda_params(&[predicate], "partition", 1, predicate.span)?;
    let ctx = Context::key(&sources.ambient, params[0], &source);
    if !matches!(
        type_expr(&ctx, body)?,
        Ty::Value {
            domain: ColumnType::Bool,
            opt: Optionality::Total,
            ..
        }
    ) {
        return Err(error(
            "a part's predicate must be a known boolean",
            body.span,
        ));
    }
    let id = split_id(decl.span);
    let reads = key_reads(params[0], body, &key_columns(&source));
    let (left_lineage, right_lineage) = source.qualifiers.lineage.split(id);
    let (mut left_reach, mut right_reach) = source.qualifiers.reach.split(id, reads);
    left_reach.mark_widened(decl.span);
    right_reach.mark_widened(decl.span);
    // No `assume { confined }` against a partition (ADR 0050, open
    // questions): its parts are not a pair to claim about.
    left_reach.fresh_split = None;
    right_reach.fresh_split = None;
    let mut left = split_side(&source, left_lineage);
    let mut right = split_side(&source, right_lineage);
    left.qualifiers.reach = left_reach;
    right.qualifiers.reach = right_reach;
    // A part is one row per key where the source is (`split_functional` in
    // `formal/Mensura/Reshape.lean`); the gradings follow the cardinality,
    // as `dispatch_op` does for a `split` side (ADR 0024).
    left.sync_functional();
    right.sync_functional();
    let info = PartitionInfo {
        id,
        parts: names.iter().map(|n| n.to_string()).collect(),
        flow,
        roots: source.qualifiers.reach.roots.clone(),
        source_key: key_columns(&source).into_iter().collect(),
    };
    Ok((
        info,
        vec![(names[0].to_string(), left), (names[1].to_string(), right)],
    ))
}
