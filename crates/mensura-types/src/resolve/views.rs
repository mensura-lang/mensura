//! Views and partitions: ordering views by what they read, binding
//! partitions, and lowering a checked view into its plan.

use std::collections::{BTreeSet, HashMap, HashSet};

use mensura_syntax::{Block, Expr, ExprKind, Ident, PartitionDecl, Stmt, ViewDecl};

use crate::model::{Column, ColumnRole, ViewPlan};
use crate::pipe_check::{Sources, table_references};
use crate::table::TableType;

use super::ResolveError;

/// Check a partition against the sources typed so far and bind its parts,
/// or report it and mark its parts failed (ADR 0050).
pub(super) fn bind_partition(
    sources: Sources,
    p: &PartitionDecl,
    errors: &mut Vec<ResolveError>,
    failed_parts: &mut HashSet<String>,
) -> Sources {
    match crate::pipe_check::type_partition(&sources, p) {
        Ok((info, parts)) => sources.with_partition(&p.name.name, info, parts),
        Err(errs) => {
            for e in errs {
                errors.push(ResolveError::new(e.message, e.span));
            }
            fail_parts(p, failed_parts);
            sources
        }
    }
}

pub(super) fn fail_parts(p: &PartitionDecl, failed_parts: &mut HashSet<String>) {
    for part in &p.parts {
        failed_parts.insert(format!("{}.{}", p.name.name, part.name.name));
    }
}

/// The body the runtime evaluates for a view that reads parts (ADR 0050):
/// each partition it reads becomes a leading `let (P.a, P.b) = source |>
/// split pred`, binding the part names, and each part reference becomes
/// that name.  The checker typed the original body; this one computes the
/// same table, since a two-part partition is exactly a `split` by its
/// first predicate.  The dotted names cannot collide with a binding.
pub(super) fn lower_parts(body: &Block, partitions: &[&PartitionDecl]) -> Block {
    let read: BTreeSet<String> = table_references(body)
        .into_iter()
        .map(|(name, _)| name)
        .collect();
    let mut lets = Vec::new();
    let mut renamed = BTreeSet::new();
    for p in partitions {
        let names: Vec<String> = p
            .parts
            .iter()
            .map(|part| format!("{}.{}", p.name.name, part.name.name))
            .collect();
        if !names.iter().any(|n| read.contains(n)) {
            continue;
        }
        let (Some(pred), [a, b]) = (&p.parts[0].predicate, names.as_slice()) else {
            continue;
        };
        let at = |kind| Expr { kind, span: p.span };
        let ident = |name: &String| Ident {
            name: name.clone(),
            span: p.span,
        };
        let split = at(ExprKind::App(
            Box::new(at(ExprKind::Name("split".to_string()))),
            Box::new(pred.clone()),
        ));
        let value = at(ExprKind::Binary(
            mensura_syntax::BinOp::Pipe,
            Box::new(at(ExprKind::Name(p.source.name.clone()))),
            Box::new(split),
        ));
        lets.push(Stmt::LetPair {
            left: ident(a),
            right: ident(b),
            value,
            span: p.span,
        });
        renamed.extend(names);
    }
    let mut out = body.clone();
    if lets.is_empty() {
        return out;
    }
    crate::pipe_check::rename_part_refs(&mut out, &renamed);
    lets.append(&mut out.stmts);
    out.stmts = lets;
    out
}

/// Lower a checked view into its [`ViewPlan`]: the output columns in storage
/// order (read off the checked table type), the computed cardinality, the
/// body (the runtime's, from [`lower_parts`]), and the stores and views it
/// reads.
pub(super) fn view_plan(
    v: &ViewDecl,
    body: Block,
    output: &TableType,
    table_names: &HashSet<&str>,
) -> ViewPlan {
    let mut columns = Vec::new();
    for c in &output.content.key {
        columns.push(Column {
            name: c.name.clone(),
            ty: c.domain.clone(),
            role: ColumnRole::Key,
            optional: false,
            span: v.name.span,
        });
    }
    for c in &output.content.columns {
        columns.push(Column {
            name: c.name.clone(),
            ty: c.domain.clone(),
            role: ColumnRole::Attr,
            optional: output.qualifiers.totality.is_optional(&c.name),
            span: v.name.span,
        });
    }
    ViewPlan {
        name: v.name.name.clone(),
        columns,
        cardinality: output.qualifiers.cardinality,
        sources: collect_sources(&body, table_names),
        body,
        span: v.span,
    }
}

/// The store and view names a view body reads, sorted (ADR 0042 decision 2).
fn collect_sources(body: &Block, tables: &HashSet<&str>) -> Vec<String> {
    let found: BTreeSet<String> = table_references(body)
        .into_iter()
        .map(|(name, _)| name)
        .filter(|name| tables.contains(name.as_str()))
        .collect();
    found.into_iter().collect()
}

/// Order the views so each comes after the views it reads (ADR 0042
/// decision 2), declaration order among independent ones.  A dependency
/// cycle is reported once, at the reference that closes it; the views on
/// it are left out of the order and returned as failed, so their readers
/// are skipped too.
pub(super) fn view_order<'a>(
    views: &[&'a ViewDecl],
    part_sources: &HashMap<String, &'_ str>,
    errors: &mut Vec<ResolveError>,
) -> (Vec<&'a ViewDecl>, HashSet<&'a str>) {
    let graph = ViewGraph {
        by_name: views
            .iter()
            .rev()
            .map(|v| (v.name.name.as_str(), *v))
            .collect(),
        part_sources,
    };
    let mut order = Vec::new();
    let mut done: HashSet<&str> = HashSet::new();
    let mut cyclic: HashSet<&str> = HashSet::new();
    for v in views {
        let mut stack = Vec::new();
        visit_view(
            v,
            &graph,
            &mut stack,
            &mut done,
            &mut cyclic,
            &mut order,
            errors,
        );
    }
    (order, cyclic)
}

/// The views by name, and the table each part reads (ADR 0050), for
/// [`visit_view`].
struct ViewGraph<'a, 's> {
    by_name: HashMap<&'a str, &'a ViewDecl>,
    part_sources: &'s HashMap<String, &'s str>,
}

/// Depth-first visit for [`view_order`]; `stack` is the path, for cycle
/// reporting.
fn visit_view<'a>(
    v: &'a ViewDecl,
    graph: &ViewGraph<'a, '_>,
    stack: &mut Vec<&'a str>,
    done: &mut HashSet<&'a str>,
    cyclic: &mut HashSet<&'a str>,
    order: &mut Vec<&'a ViewDecl>,
    errors: &mut Vec<ResolveError>,
) {
    let name = v.name.name.as_str();
    if done.contains(name) {
        return;
    }
    stack.push(name);
    for (dep, span) in table_references(&v.body) {
        // A part depends on its partition's source (ADR 0050).
        let dep = graph.part_sources.get(&dep).map_or(dep, |s| s.to_string());
        let Some((&dep_name, &dep_view)) = graph.by_name.get_key_value(dep.as_str()) else {
            continue;
        };
        if let Some(start) = stack.iter().position(|n| *n == dep_name) {
            let path = stack[start..]
                .iter()
                .chain(std::iter::once(&dep_name))
                .map(|n| format!("`{n}`"))
                .collect::<Vec<_>>()
                .join(" -> ");
            errors.push(ResolveError::new(
                format!(
                    // ADR 0042.
                    "view dependency cycle: {path}; a view is computed from its \
                     sources, so none may read itself"
                ),
                span,
            ));
            cyclic.extend(stack[start..].iter().copied());
            continue;
        }
        visit_view(dep_view, graph, stack, done, cyclic, order, errors);
    }
    stack.pop();
    done.insert(name);
    if !cyclic.contains(name) {
        order.push(v);
    }
}
