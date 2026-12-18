//! Stores and registries: flattening unit keys, resolving each store's
//! columns, lateness, and `domain` block, and checking the store graph.

use std::collections::{BTreeMap, HashMap, HashSet};

use mensura_syntax::{
    Attr, EnumDecl, Field, NameSeg, NameTemplate, Span, StoreDecl, StoreKind, UnitDecl,
    is_identifier,
};

use crate::consts::{ConstValue, eval_const_expr};
use crate::model::{Column, ColumnRole, ColumnType, ForeignKey, Lateness, Schema};
use crate::modules::ModuleEnv;
use crate::table::Cardinality;
use crate::units::Dimension;

use super::naming::{case_collision, fold};
use super::shapes::{ResolvedShape, check_conformance};
use super::type_level::{DimAliases, resolve_type};
use super::{Declarations, ResolveError, ValueEnv, type_name};

/// Passes 3 to 3c: resolve each store into its [`Schema`], resolve the
/// `domain` blocks against every store's schema, and check the store graph.
pub(super) fn resolve_schemas(
    decls: &Declarations,
    resolved_shapes: &HashMap<&str, ResolvedShape>,
    flat_units: &FlatUnits,
    env: &ValueEnv,
    errors: &mut Vec<ResolveError>,
) -> Vec<Schema> {
    let Declarations {
        units,
        stores,
        shapes,
        enums,
        dim_aliases,
        ..
    } = decls;
    let ValueEnv {
        modules,
        const_values,
        ..
    } = env;

    // Pass 3: resolve each store, then check the shapes it claims.  A store
    // of a compound unit also reports its pending unit references, which
    // pass 3b resolves against its `domain` block once every store's
    // schema is known.
    let mut schemas = Vec::new();
    let mut pending_refs: Vec<(&StoreDecl, Vec<PendingRef>)> = Vec::new();
    for s in stores {
        match resolve_store(s, units, enums, dim_aliases, flat_units) {
            Ok((mut schema, pending)) => {
                check_conformance(s, &schema, shapes, resolved_shapes, units, errors);
                resolve_lateness(s, &mut schema, const_values, modules, errors);
                schemas.push(schema);
                pending_refs.push((s, pending));
            }
            Err(mut errs) => errors.append(&mut errs),
        }
    }

    // Pass 3b: validate each store's `domain` block against its pending
    // unit references and fill in the foreign keys (ADR 0032).
    resolve_domains(&mut schemas, &pending_refs, flat_units, errors);

    // Pass 3c: the store dependency graph must be acyclic (`02-stores.md`).
    check_store_graph(&schemas, errors);
    schemas
}

/// One flattened leaf of a unit's key (ADR 0032): its dotted path relative
/// to the unit and the scalar leaf field it came from.
pub(super) struct FlatField<'a> {
    pub(super) path: String,
    pub(super) field: &'a Field,
}

/// Every unit's key flattened depth-first (ADR 0032), or `None` for a unit
/// that has no finite key tree (a key-reference cycle, reported once).
pub(super) type FlatUnits<'a> = HashMap<&'a str, Option<Vec<FlatField<'a>>>>;

/// A unit-reference field awaiting `domain` resolution (ADR 0032): recorded
/// while a store's columns flatten, resolved by pass 3b.
pub(super) struct PendingRef {
    field: String,
    unit: String,
    role: ColumnRole,
    /// Where a missing `domain` entry is reported: the store's `unit { U }`
    /// clause for a key reference, the attribute's name for an attribute
    /// reference.
    span: Span,
}

/// Flatten every unit's key depth-first (ADR 0032).  A unit whose key
/// references itself, directly or through other units, has no finite key
/// tree: the cycle is reported once, at the field that closes it, and every
/// unit it makes unflattenable maps to `None` (uses fail silently, the
/// cycle having been reported).
pub(super) fn flatten_units<'a>(
    units: &HashMap<&'a str, &'a UnitDecl>,
    errors: &mut Vec<ResolveError>,
) -> FlatUnits<'a> {
    let mut memo: FlatUnits<'a> = HashMap::new();
    let mut names: Vec<&str> = units.keys().copied().collect();
    names.sort_unstable();
    for name in names {
        let mut stack = Vec::new();
        flatten_unit(name, units, &mut memo, &mut stack, errors);
    }
    memo
}

/// Flatten one unit, memoized; returns whether it flattened.  `stack` is
/// the DFS path, for cycle reporting.
fn flatten_unit<'a>(
    name: &'a str,
    units: &HashMap<&'a str, &'a UnitDecl>,
    memo: &mut FlatUnits<'a>,
    stack: &mut Vec<&'a str>,
    errors: &mut Vec<ResolveError>,
) -> bool {
    if let Some(done) = memo.get(name) {
        return done.is_some();
    }
    stack.push(name);
    let unit = units[name];
    let mut leaves = Vec::new();
    let mut ok = true;
    for f in &unit.fields {
        // An interpolated field name in a unit is reported where the unit
        // is used (`add_column`); skip the leaf here.
        let Some(fname) = f.name.as_literal() else {
            continue;
        };
        match f.ty.named().map(|id| id.name.as_str()) {
            Some(other) if units.contains_key(other) => {
                if stack.contains(&other) {
                    let start = stack.iter().position(|n| *n == other).expect("on stack");
                    let path = stack[start..]
                        .iter()
                        .map(|n| format!("`{n}`"))
                        .chain(std::iter::once(format!("`{other}`")))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    errors.push(ResolveError::new(
                        format!(
                            // ADR 0032.
                            "unit key-reference cycle: {path}; a compound key \
                             must be a finite tree"
                        ),
                        f.span,
                    ));
                    ok = false;
                    continue;
                }
                if !flatten_unit(other, units, memo, stack, errors) {
                    ok = false;
                    continue;
                }
                let sub = memo[other].as_ref().expect("flattened above");
                if sub.is_empty() {
                    errors.push(empty_unit_reference(other, f.span));
                    ok = false;
                    continue;
                }
                leaves.extend(sub.iter().map(|l| FlatField {
                    path: format!("{fname}.{}", l.path),
                    field: l.field,
                }));
            }
            _ => leaves.push(FlatField {
                path: fname.to_string(),
                field: f,
            }),
        }
    }
    stack.pop();
    memo.insert(name, if ok { Some(leaves) } else { None });
    ok
}

/// A field typed by a unit with no fields flattens to no columns, so its
/// `domain` entry would be a foreign key over none: deferred (ADR 0067
/// decision 9).  A store or registry *of* such a unit is supported.
fn empty_unit_reference(unit: &str, span: Span) -> ResolveError {
    ResolveError::new(
        format!(
            "a field of type `{unit}`, a unit with no fields, is not yet \
             supported: it flattens to no columns, and a `domain` entry for it \
             would have none to constrain; a store of `{unit}` is supported"
        ),
        span,
    )
}

fn resolve_store(
    s: &StoreDecl,
    units: &HashMap<&str, &UnitDecl>,
    enums: &HashMap<&str, &EnumDecl>,
    aliases: &DimAliases,
    flat_units: &FlatUnits,
) -> Result<(Schema, Vec<PendingRef>), Vec<ResolveError>> {
    let Some(unit) = units.get(s.unit.name.as_str()) else {
        return Err(vec![ResolveError::new(
            format!("unknown unit `{}`", s.unit.name),
            s.unit.span,
        )]);
    };

    let mut errors = Vec::new();

    let cardinality = declared_cardinality(&s.attrs, s.kind.keyword(), &mut errors);

    // Columns in storage order: key fields, then attributes in declaration
    // order.  A unit-reference field (a compound unit's key field, or a
    // unit-typed attribute) flattens to dotted columns and records a
    // pending reference, which pass 3b resolves against the `domain` block
    // (ADR 0032).
    let mut columns = Vec::new();
    let mut seen: HashMap<String, String> = HashMap::new();
    let mut pending = Vec::new();
    for f in &unit.fields {
        add_column(
            &mut columns,
            &mut seen,
            &mut errors,
            &mut pending,
            f,
            ColumnRole::Key,
            s.unit.span,
            units,
            enums,
            aliases,
            flat_units,
        );
    }
    for a in &s.attrs {
        add_column(
            &mut columns,
            &mut seen,
            &mut errors,
            &mut pending,
            &a.field,
            ColumnRole::Attr,
            a.field.name.span,
            units,
            enums,
            aliases,
            flat_units,
        );
    }

    if errors.is_empty() {
        Ok((
            Schema {
                store: s.name.name.clone(),
                kind: s.kind,
                unit: s.unit.name.clone(),
                columns,
                cardinality,
                foreign_keys: Vec::new(),
                // Filled by `resolve_lateness` once the const environment
                // has evaluated each declared bound (ADR 0037 decision 4).
                lateness: Vec::new(),
                span: s.span,
            },
            pending,
        ))
    } else {
        Err(errors)
    }
}

/// Resolve a declaration's `lateness` block onto its schema (ADR 0037
/// decision 4).  The contract belongs to a `registry`, because the argument
/// that makes `closed`'s establishment mechanism-grade is the sole
/// append-only intake; each entry names a total column whose domain has a
/// difference type (`instant` or `int`, ADR 0036 decision 4), and its bound
/// is a const expression of that difference type, positive, and (for
/// `instant`) a whole number of milliseconds, checked here so the intake
/// only ever sees an exact integer bound.
fn resolve_lateness(
    s: &StoreDecl,
    schema: &mut Schema,
    consts: &BTreeMap<String, ConstValue>,
    modules: &BTreeMap<String, &'static ModuleEnv>,
    errors: &mut Vec<ResolveError>,
) {
    if s.lateness.is_empty() {
        return;
    }
    if s.kind != StoreKind::Registry {
        errors.push(ResolveError::new(
            // ADR 0037.
            "`lateness` is an intake contract, so it belongs to a `registry`: \
             the sole append-only intake is what makes the bound enforceable, \
             while a store's rows can be revised by anyone",
            s.lateness[0].span,
        ));
        return;
    }
    let mut seen: HashSet<&str> = HashSet::new();
    for entry in &s.lateness {
        let column = entry.column.name.as_str();
        if !seen.insert(column) {
            errors.push(ResolveError::new(
                format!("`lateness` names `{column}` more than once"),
                entry.column.span,
            ));
            continue;
        }
        let Some(col) = schema.columns.iter().find(|c| c.name == column) else {
            errors.push(ResolveError::new(
                format!(
                    "`lateness` names `{column}`, which is not a column of \
                     `{}`",
                    schema.store
                ),
                entry.column.span,
            ));
            continue;
        };
        if col.optional {
            errors.push(ResolveError::new(
                format!(
                    "`lateness` on `{column}` needs a total column: the intake \
                     compares every accepted row's point against the \
                     watermark, and a missing point has no position"
                ),
                entry.column.span,
            ));
            continue;
        }
        let value = match eval_const_expr(&entry.bound, consts, modules) {
            Ok(v) => v,
            Err(errs) => {
                errors.extend(errs);
                continue;
            }
        };
        // The bound's type is `diff(domain(column))` (ADR 0036 decision 4):
        // `time[real]` for an `instant` point, `int` for `int`.
        let bound = match (&col.ty, &value) {
            (ColumnType::Instant, ConstValue::Real { magnitude, dim })
                if *dim == Dimension::base("time").expect("time is a base axis") =>
            {
                // Sign and whole milliseconds are compile-time checks
                // (ADR 0036 decision 6): the intake only ever sees an exact
                // integer count on the millisecond grid.  Zero is legal and
                // means monotone intake within a grain (ADR 0041 decision
                // 5); a negative bound would demand every row be strictly
                // *ahead* of the watermark and has no consumer.
                match crate::temporal::whole_milliseconds(*magnitude) {
                    Ok(ms) if ms >= 0 => ms,
                    Ok(_) => {
                        errors.push(ResolveError::new(
                            format!(
                                "`lateness` on `{column}` must not be negative \
                                 (zero is the monotone contract: no row older \
                                 than the newest already accepted)"
                            ),
                            entry.bound.span,
                        ));
                        continue;
                    }
                    Err(message) => {
                        errors.push(ResolveError::new(message, entry.bound.span));
                        continue;
                    }
                }
            }
            (ColumnType::Instant, other) => {
                errors.push(ResolveError::new(
                    format!(
                        "`lateness` on `{column}` must be a duration \
                         (`time[real]`, the difference type of `instant`), \
                         found `{}`",
                        other.describe()
                    ),
                    entry.bound.span,
                ));
                continue;
            }
            (ColumnType::Int, ConstValue::Int(n)) if *n >= 0 => *n,
            (ColumnType::Int, ConstValue::Int(_)) => {
                errors.push(ResolveError::new(
                    format!(
                        "`lateness` on `{column}` must not be negative (zero \
                         is the monotone contract: no row older than the \
                         newest already accepted)"
                    ),
                    entry.bound.span,
                ));
                continue;
            }
            (ColumnType::Int, other) => {
                errors.push(ResolveError::new(
                    format!(
                        "`lateness` on `{column}` must be an `int` (the \
                         difference type of `int`), found `{}`",
                        other.describe()
                    ),
                    entry.bound.span,
                ));
                continue;
            }
            (ColumnType::Date, _) => {
                errors.push(ResolveError::new(
                    format!(
                        // ADR 0036 decision 4.
                        "`lateness` on `{column}` is not yet supported: \
                         `diff(date)` is deferred"
                    ),
                    entry.column.span,
                ));
                continue;
            }
            (other, _) => {
                errors.push(ResolveError::new(
                    format!(
                        "`lateness` needs an orderable point column whose \
                         domain has a difference type (`instant` or `int`), \
                         and `{column}` is `{}`",
                        type_name(other)
                    ),
                    entry.column.span,
                ));
                continue;
            }
        };
        // The watermark grain (ADR 0041 decision 2): the declared key
        // minus the contracted column, in key order.  It is a consequence
        // of the unit rather than a separate declaration, which is why it
        // is computed here and not written by the author.  Empty when the
        // point *is* the whole key: one grain, ADR 0037's global
        // watermark recovered as the degenerate case.
        let grain = schema
            .columns
            .iter()
            .filter(|c| c.role == ColumnRole::Key && c.name != column)
            .map(|c| c.name.clone())
            .collect();
        schema.lateness.push(Lateness {
            column: column.to_string(),
            bound,
            grain,
            span: entry.span,
        });
    }
}

/// Pass 3b (ADR 0032): validate each store's `domain` block against its
/// pending unit references and fill in the schema's foreign keys.  Every
/// failure is its own collected diagnostic: a duplicate entry, an entry
/// naming no unit-reference field, an unknown target store, a target of
/// the wrong unit, a `bag` target, and a missing entry.
fn resolve_domains(
    schemas: &mut [Schema],
    pending_refs: &[(&StoreDecl, Vec<PendingRef>)],
    flat_units: &FlatUnits,
    errors: &mut Vec<ResolveError>,
) {
    let store_info: HashMap<String, (String, Cardinality)> = schemas
        .iter()
        .map(|sc| (sc.store.clone(), (sc.unit.clone(), sc.cardinality)))
        .collect();
    for (i, (s, pending)) in pending_refs.iter().enumerate() {
        let mut seen_fields: HashSet<&str> = HashSet::new();
        let mut fks = Vec::new();
        for entry in &s.domain {
            let fname = entry.field.name.as_str();
            if !seen_fields.insert(fname) {
                errors.push(ResolveError::new(
                    format!("duplicate `domain` entry for field `{fname}`"),
                    entry.span,
                ));
                continue;
            }
            let Some(p) = pending.iter().find(|p| p.field == fname) else {
                let msg = if schemas[i].columns.iter().any(|c| c.name == fname) {
                    format!(
                        "`domain` entry `{fname}` does not name a unit-reference \
                         field: `{fname}` is a scalar column"
                    )
                } else {
                    format!(
                        "unknown field `{fname}` in `domain` block: neither the \
                         unit's key nor the store's attributes declare it"
                    )
                };
                errors.push(ResolveError::new(msg, entry.field.span));
                continue;
            };
            let tname = entry.store.name.as_str();
            let Some((tunit, tcard)) = store_info.get(tname) else {
                errors.push(ResolveError::new(
                    format!("unknown store `{tname}` in `domain` entry for `{fname}`"),
                    entry.store.span,
                ));
                continue;
            };
            if tunit != &p.unit {
                errors.push(ResolveError::new(
                    format!(
                        "field `{fname}` references unit `{}`, but store \
                         `{tname}` tabulates `{tunit}`",
                        p.unit
                    ),
                    entry.store.span,
                ));
                continue;
            }
            if *tcard == Cardinality::Bag {
                errors.push(ResolveError::new(
                    format!(
                        // ADR 0032.
                        "a `domain` target must be a `singletons` store: \
                         `{tname}` is a `bag` store"
                    ),
                    entry.store.span,
                ));
                continue;
            }
            // The referenced unit failed to flatten: the cycle was already
            // reported at the unit declaration.
            let Some(Some(leaves)) = flat_units.get(p.unit.as_str()) else {
                continue;
            };
            fks.push(ForeignKey {
                field: p.field.clone(),
                unit: p.unit.clone(),
                store: tname.to_string(),
                columns: leaves
                    .iter()
                    .map(|l| (format!("{fname}.{}", l.path), l.path.clone()))
                    .collect(),
                role: p.role,
                span: entry.span,
            });
        }
        for p in pending {
            if !seen_fields.contains(p.field.as_str()) {
                errors.push(ResolveError::new(
                    format!(
                        "unit-reference field `{}` (unit `{}`) needs a `domain` \
                         entry naming the store it resolves into",
                        p.field, p.unit
                    ),
                    p.span,
                ));
            }
        }
        schemas[i].foreign_keys = fks;
    }
}

/// Pass 3c: the store dependency graph, one edge per resolved `domain`
/// entry, must be acyclic (`02-stores.md`).  A depth-first search reports
/// each back edge as a cycle, at the `domain` entry that closes it.
fn check_store_graph(schemas: &[Schema], errors: &mut Vec<ResolveError>) {
    #[derive(Clone, Copy, PartialEq)]
    enum Color {
        White,
        Gray,
        Black,
    }
    fn dfs(
        i: usize,
        schemas: &[Schema],
        index: &HashMap<&str, usize>,
        colors: &mut [Color],
        stack: &mut Vec<usize>,
        errors: &mut Vec<ResolveError>,
    ) {
        colors[i] = Color::Gray;
        stack.push(i);
        for fk in &schemas[i].foreign_keys {
            let Some(&j) = index.get(fk.store.as_str()) else {
                continue;
            };
            match colors[j] {
                Color::White => dfs(j, schemas, index, colors, stack, errors),
                Color::Gray => {
                    let start = stack.iter().position(|&k| k == j).expect("on stack");
                    let path = stack[start..]
                        .iter()
                        .map(|&k| format!("`{}`", schemas[k].store))
                        .chain(std::iter::once(format!("`{}`", schemas[j].store)))
                        .collect::<Vec<_>>()
                        .join(" -> ");
                    errors.push(ResolveError::new(
                        format!(
                            "store dependency cycle: {path}; the `domain` graph \
                             must be acyclic (`02-stores.md`)"
                        ),
                        fk.span,
                    ));
                }
                Color::Black => {}
            }
        }
        stack.pop();
        colors[i] = Color::Black;
    }
    let index: HashMap<&str, usize> = schemas
        .iter()
        .enumerate()
        .map(|(i, sc)| (sc.store.as_str(), i))
        .collect();
    let mut colors = vec![Color::White; schemas.len()];
    let mut stack = Vec::new();
    for i in 0..schemas.len() {
        if colors[i] == Color::White {
            dfs(i, schemas, &index, &mut colors, &mut stack, errors);
        }
    }
}

/// The cardinality a store or shape declares through its attribute blocks
/// (ADR 0022): `Singletons` when every attribute is `attr`, `Bag` when every
/// attribute is `attr*`.  Mixing the two is the ADR's deferred refinement (a
/// singleton column inside a `bag` store needs bag-construction syntax that
/// does not exist yet), so it is rejected here; per-entity constants belong
/// in a companion `singletons` store joined via `domain`.  `what` names the
/// construct for the diagnostic ("store" or "shape").
pub(super) fn declared_cardinality(
    attrs: &[Attr],
    what: &str,
    errors: &mut Vec<ResolveError>,
) -> Cardinality {
    let many = attrs.iter().filter(|a| a.many.is_some()).count();
    if many == 0 {
        Cardinality::Singletons
    } else if many == attrs.len() {
        Cardinality::Bag
    } else {
        let star = attrs
            .iter()
            .find_map(|a| a.many)
            .expect("a mixed attribute list has an `attr*` block");
        errors.push(ResolveError::new(
            format!(
                // ADR 0022.
                "a {what} cannot mix `attr` and `attr*` blocks: an `attr` column \
                 inside a `bag` {what} is not yet supported; keep per-entity \
                 constants in a companion `singletons` store"
            ),
            star,
        ));
        Cardinality::Bag
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn add_column(
    columns: &mut Vec<Column>,
    seen: &mut HashMap<String, String>,
    errors: &mut Vec<ResolveError>,
    pending: &mut Vec<PendingRef>,
    field: &Field,
    role: ColumnRole,
    ref_span: Span,
    units: &HashMap<&str, &UnitDecl>,
    enums: &HashMap<&str, &EnumDecl>,
    aliases: &DimAliases,
    flat_units: &FlatUnits,
) {
    // Units and stores carry no parameters, so a field name must render to a
    // plain identifier with no interpolation.
    let name = match literal_field_name(&field.name) {
        Ok(name) => name,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    // Columns are distinct regardless of case (ADR 0081 decision 4): a
    // column's name is a database column and a file header.  The map is
    // keyed by the folded name and holds the spelling first declared.
    match seen.get(&fold(&name)) {
        Some(earlier) if *earlier == name => {
            errors.push(ResolveError::new(
                format!("duplicate column `{name}`"),
                field.name.span,
            ));
            return;
        }
        Some(earlier) => {
            errors.push(ResolveError::new(
                case_collision(
                    "column",
                    &name,
                    earlier,
                    "a database column or a file header does not tell case apart",
                ),
                field.name.span,
            ));
            return;
        }
        None => {
            seen.insert(fold(&name), name.clone());
        }
    }
    let is_key = role == ColumnRole::Key;

    // A unit-reference field (ADR 0032): expand the referenced unit's
    // flattened key into dotted columns and record the pending reference
    // for `domain` resolution (pass 3b).  The base name reserves its whole
    // prefix (`seen` above), and identifiers cannot contain `.`, so the
    // dotted names cannot collide with declared columns.
    if let Some(id) = field.ty.named()
        && units.contains_key(id.name.as_str())
    {
        // ADR 0056 decision 5, as `resolve_type` says for a plain field.
        if let Some(bang) = field.ty.failing {
            errors.push(ResolveError::new(
                "a declared type takes no `!`: a failure lives only inside \
                 an expression and is never stored",
                bang,
            ));
        }
        if let Some(span) = field.ty.optional {
            if is_key {
                errors.push(ResolveError::new(
                    format!("a key field cannot be optional: drop the `?` on `{name}`"),
                    span,
                ));
            } else {
                // The group's columns would be missing all-or-nothing, a
                // constraint per-column nullability cannot express.
                errors.push(ResolveError::new(
                    format!(
                        // ADR 0032.
                        "an optional unit-reference attribute is not yet \
                         supported: drop the `?` on `{name}`"
                    ),
                    span,
                ));
            }
        }
        // A unit that failed to flatten already reported its cycle.
        let Some(Some(leaves)) = flat_units.get(id.name.as_str()) else {
            return;
        };
        if leaves.is_empty() {
            // A key field's reference was reported at its unit.
            if !is_key {
                errors.push(empty_unit_reference(&id.name, field.name.span));
            }
            return;
        }
        for leaf in leaves {
            let full = format!("{name}.{}", leaf.path);
            let ct = match resolve_type(&leaf.field.ty, units, enums, aliases) {
                Ok(ct) => ct,
                Err(e) => {
                    errors.push(e);
                    continue;
                }
            };
            // The flattened columns are key values of the referenced unit,
            // whatever their role here, so they must be key-eligible.
            if !ct.is_key_eligible() {
                errors.push(ResolveError::new(
                    format!(
                        "a key field must be a key-eligible type: `{}` cannot \
                         be a key (`{full}` flattens from unit `{}`)",
                        type_name(&ct),
                        id.name
                    ),
                    leaf.field.ty.span(),
                ));
            }
            columns.push(Column {
                name: full,
                ty: ct,
                role,
                optional: false,
                span: field.name.span,
            });
        }
        pending.push(PendingRef {
            field: name,
            unit: id.name.clone(),
            role,
            span: ref_span,
        });
        return;
    }

    // A key field is always known: whether the row exists at all is
    // cardinality, a separate axis from value missingness (ADR 0010).  `?` on
    // a key field is rejected; an attribute may be optional.
    if is_key && let Some(span) = field.ty.optional {
        errors.push(ResolveError::new(
            format!("a key field cannot be optional: drop the `?` on `{name}`"),
            span,
        ));
    }
    let ct = match resolve_type(&field.ty, units, enums, aliases) {
        Ok(ct) => ct,
        Err(e) => {
            errors.push(e);
            return;
        }
    };
    // A key is identified by equality, so a key field must be key-eligible
    // (ADR 0014); `real` is a continuous measurement, not an identity.
    if is_key && !ct.is_key_eligible() {
        errors.push(ResolveError::new(
            format!(
                "a key field must be a key-eligible type: `{}` cannot be a key; \
                 a unit's fields identify a row, so a measurement belongs in \
                 the store's `attr` block (a file with no identifying column \
                 can number its rows with an `int` field bound with \
                 `index = true`)",
                type_name(&ct)
            ),
            field.ty.span(),
        ));
    }
    columns.push(Column {
        name,
        ty: ct,
        role,
        optional: field.ty.is_optional() && !is_key,
        span: field.name.span,
    });
}

/// Render a name template that may not interpolate: units and stores have no
/// parameters in scope.  Errors if the name has a `{param}` hole or does not
/// render to a valid identifier.
fn literal_field_name(name: &NameTemplate) -> Result<String, ResolveError> {
    let mut rendered = String::new();
    for seg in &name.segments {
        match seg {
            NameSeg::Lit(s) => rendered.push_str(s),
            NameSeg::Param(p) => {
                return Err(ResolveError::new(
                    format!(
                        "`{}` is a shape parameter, but units and stores have none to interpolate",
                        p.name
                    ),
                    p.span,
                ));
            }
        }
    }
    let rendered = mensura_syntax::unicode::to_nfc(&rendered);
    if !is_identifier(&rendered) {
        return Err(ResolveError::new(
            format!("`{rendered}` is not a valid attribute name"),
            name.span,
        ));
    }
    Ok(rendered)
}
