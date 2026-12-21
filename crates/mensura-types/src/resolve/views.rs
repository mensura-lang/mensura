//! Views and partitions: ordering views by what they read, binding
//! partitions, and lowering a checked view into its plan.

use std::collections::{BTreeSet, HashMap, HashSet};

use mensura_syntax::{Block, Expr, ExprKind, Ident, PartitionDecl, Stmt, ViewDecl};

use crate::facts::TableFacts;
use crate::model::{Column, ColumnRole, Schema, ViewPlan};
use crate::pipe_check::{Sources, trace_view, view_demands};
use crate::refs::{rename_part_refs, table_references};
use crate::table::TableType;

use super::naming::Folded;
use super::shapes::{ResolvedShape, check_view_conformance};
use super::stores::FlatUnits;
use super::{Declarations, ResolveError, TableNames, ValueEnv};

/// Pass 4: type-check each view's body against the store schemas presented
/// as table sources (`docs/language/10-views.md`), and lower each checked
/// view into a `ViewPlan` for the processing layer
/// (`docs/toolkit/04-processing-layer.md`).
pub(super) fn check_views(
    decls: &Declarations,
    tables: &TableNames,
    schemas: &[Schema],
    env: &ValueEnv,
    resolved_shapes: &HashMap<&str, ResolvedShape>,
    flat_units: &FlatUnits,
    errors: &mut Vec<ResolveError>,
) -> (Vec<ViewPlan>, Vec<TableFacts>) {
    let Declarations {
        units,
        store_names,
        shapes,
        enums,
        views,
        partitions,
        dim_aliases,
        ..
    } = decls;
    let TableNames {
        view_names,
        part_sources,
    } = tables;
    let ValueEnv {
        modules,
        const_values,
        failed_consts,
        ambient,
        subst,
    } = env;
    let mut view_plans = Vec::new();
    let mut facts = Vec::new();
    if !views.is_empty() || !partitions.is_empty() {
        // Expression sites inside view bodies see the ambient environment:
        // the intrinsics, the top-level consts, and the imported modules.
        // The const *values* travel alongside, for the one argument
        // position that is a compile-time value rather than a selector:
        // `window`'s extents (ADR 0037 decision 3).
        let mut sources = Sources::new()
            .with_ambient(ambient.clone())
            .with_consts(const_values.clone(), modules.clone());
        for schema in schemas {
            sources = sources.with(&schema.store, TableType::from_store(schema));
        }
        // A partition is checked once its source is typed (ADR 0050): now,
        // for a store, and after its view otherwise.  The parts of one that
        // failed, or whose source did, fail their readers silently.
        let mut failed_parts: HashSet<String> = HashSet::new();
        // A store that is declared but did not resolve has had its error
        // reported; its readers fail silently rather than calling it an
        // unknown source, which would send the reader after the wrong name.
        let failed_stores: HashSet<&str> = store_names
            .iter()
            .copied()
            .filter(|n| !schemas.iter().any(|s| s.store == *n))
            .collect();
        let mut pending: Vec<&PartitionDecl> = Vec::new();
        for p in partitions {
            if failed_stores.contains(p.source.name.as_str()) {
                fail_parts(p, &mut failed_parts);
            } else if view_names.contains(p.source.name.as_str()) {
                pending.push(p);
            } else {
                sources = bind_partition(sources, p, errors, &mut failed_parts);
            }
        }
        // A view may read other views (ADR 0042): type them in dependency
        // order, each output joining the sources its readers see.  A view
        // on a cycle, or reading one that failed, is skipped without a
        // further diagnostic.
        let table_names: HashSet<&str> = store_names.union(view_names).copied().collect();
        let (order, mut failed) = view_order(views, part_sources, errors);
        failed.extend(failed_stores.iter().copied());
        for p in &pending {
            if failed.contains(p.source.name.as_str()) {
                fail_parts(p, &mut failed_parts);
            }
        }
        for v in order {
            let reads_failed_const = failed_consts
                .iter()
                .any(|c| crate::blocks::read_later(&v.body.stmts, c));
            if reads_failed_const
                || table_references(&v.body)
                    .iter()
                    .any(|(n, _)| failed.contains(n.as_str()) || failed_parts.contains(n.as_str()))
            {
                failed.insert(&v.name.name);
                for p in pending.iter().filter(|p| p.source.name == v.name.name) {
                    fail_parts(p, &mut failed_parts);
                }
                facts.push(TableFacts::of_view(v, None, None, None));
                continue;
            }
            // The literals the check reads as `real` (ADR 0074).
            let ((typed, trace), adapted) =
                crate::adapt::recording(|| trace_view(&sources, &v.body));
            // The output type, kept for the facts even when a demand fails.
            let mut output_type = None;
            let typed = typed.and_then(|output| {
                let errs = view_demands(&sources, &output, v.part.as_ref(), v.name.span);
                output_type = Some(output.clone());
                if errs.is_empty() {
                    Ok(output)
                } else {
                    Err(errs)
                }
            });
            let checked = typed.is_ok();
            let part = output_type.as_ref().and_then(|t| sources.part_of(t));
            let output_type = output_type.map(|mut t| {
                t.content = t.content.presented();
                t
            });
            let mut view_facts =
                TableFacts::of_view(v, Some(checked), output_type, Some((trace, part)));
            view_facts.partitions = sources.partition_splits();
            facts.push(view_facts);
            match typed {
                Ok(output) => {
                    // A view output has no single written column order, so
                    // it is stored in the canonical one (ADR 0043 decision
                    // 4).  Its readers see the presented order, so a view
                    // reading it keeps the key in source order too.
                    let presented = TableType {
                        content: output.content.presented(),
                        ..output.clone()
                    };
                    let mut output = output;
                    output.content = output.content.canonical();
                    check_column_case(v, &output, errors);
                    // Check the optional `: Shape` conformance clause against
                    // the view's computed output content (key + named
                    // columns by type/totality) and cardinality (10-views.md,
                    // ADR 0013, ADR 0022).
                    check_view_conformance(
                        v,
                        &output,
                        shapes,
                        resolved_shapes,
                        units,
                        enums,
                        dim_aliases,
                        flat_units,
                        errors,
                    );
                    // Spell each part the body reads as a split of its
                    // source, then constant-fold the body before it
                    // reaches the runtime (`crate::lower`).
                    let body = lower_parts(&v.body, partitions);
                    let mut plan = view_plan(v, body, &output, &table_names);
                    crate::lower::lower_view_body(&mut plan.body, &subst.for_view(adapted));
                    view_plans.push(plan);
                    sources = sources.with(&v.name.name, presented);
                    for p in pending.iter().filter(|p| p.source.name == v.name.name) {
                        sources = bind_partition(sources, p, errors, &mut failed_parts);
                    }
                }
                Err(errs) => {
                    failed.insert(&v.name.name);
                    for p in pending.iter().filter(|p| p.source.name == v.name.name) {
                        fail_parts(p, &mut failed_parts);
                    }
                    errors.extend(errs.into_iter().map(ResolveError::from));
                }
            }
        }
    }
    (view_plans, facts)
}

/// Check a partition against the sources typed so far and bind its parts,
/// or report it and mark its parts failed (ADR 0050).
fn bind_partition(
    sources: Sources,
    p: &PartitionDecl,
    errors: &mut Vec<ResolveError>,
    failed_parts: &mut HashSet<String>,
) -> Sources {
    match crate::pipe_check::type_partition(&sources, p) {
        Ok((info, parts)) => sources.with_partition(&p.name.name, info, parts),
        Err(errs) => {
            errors.extend(errs.into_iter().map(ResolveError::from));
            fail_parts(p, failed_parts);
            sources
        }
    }
}

fn fail_parts(p: &PartitionDecl, failed_parts: &mut HashSet<String>) {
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
fn lower_parts(body: &Block, partitions: &[&PartitionDecl]) -> Block {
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
    rename_part_refs(&mut out, &renamed);
    lets.append(&mut out.stmts);
    out.stmts = lets;
    out
}

/// The columns a view computes are distinct regardless of case
/// (ADR 0081 decision 4), as a store's declared ones are: the view
/// materializes as a table whose columns are database columns and file
/// headers.  Reported at the view's name, since the columns may come from
/// anywhere in its body.
fn check_column_case(v: &ViewDecl, output: &TableType, errors: &mut Vec<ResolveError>) {
    let mut folded = Folded::default();
    let content = &output.content;
    let names = content.key.iter().map(|c| c.name.as_str());
    for name in names.chain(content.columns.iter().map(|c| c.name.as_str())) {
        if let Some(earlier) = folded.insert(name) {
            errors.push(ResolveError::new(
                format!(
                    "view `{}` computes columns `{earlier}` and `{name}`, which differ \
                     only in case: a database column or a file header does not tell \
                     case apart, so rename one of them",
                    v.name.name,
                ),
                v.name.span,
            ));
        }
    }
}

/// Lower a checked view into its [`ViewPlan`]: the output columns in storage
/// order (read off the checked table type), the computed cardinality, the
/// body (the runtime's, from [`lower_parts`]), and the stores and views it
/// reads.
fn view_plan(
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
fn view_order<'a>(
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
