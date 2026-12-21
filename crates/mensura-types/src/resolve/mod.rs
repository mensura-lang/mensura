//! Name resolution: AST [`Program`] -> a resolved [`ResolvedProgram`].
//!
//! Resolution collects *all* diagnostics rather than failing on the first,
//! since stores and units are largely independent.  It enforces the current
//! "basic only" scope by rejecting compound units, compound fields, and
//! `domain` blocks with clear "not yet supported" errors.
//!
//! Shapes (`docs/language/03-shapes.md`) are validated here too: each store or
//! view that claims conformance with a `:` clause is checked against the shape's
//! structure and cardinality.  A store is checked against its declared columns;
//! a view against its computed output content and cardinality (ADR 0022 amends
//! ADR 0012: the shape's `attr` / `attr*` blocks now constrain cardinality,
//! `docs/language/10-views.md`).  Shapes carry no storage, so they produce no
//! [`Schema`]; a store yields a [`Schema`] and a view a [`ViewPlan`]
//! (`docs/toolkit/04-processing-layer.md`).
//!
//! [`Schema`]: crate::model::Schema
//! [`ViewPlan`]: crate::model::ViewPlan

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};

use mensura_syntax::{
    EnumDecl, Item, LetKind, PartitionDecl, Program, ShapeDecl, Span, StoreDecl, TypeExpr,
    UnitDecl, ViewDecl,
};

use crate::blocks::Item as BlockItem;
use crate::consts::{ConstDecl, ConstValue, eval_const_bindings};
use crate::expr_check::{Note, TypeError};
use crate::model::{ColumnType, ResolvedProgram};
use crate::modules::ModuleEnv;

mod naming;
mod shapes;
mod stores;
mod type_level;
mod views;

use shapes::resolve_shapes;
use stores::{flatten_units, resolve_schemas};
pub(crate) use type_level::resolve_type_builtin;
use type_level::{DimAliases, TlBacking, TlEnv, TlValue, collect_dim_alias, eval_tl, resolve_type};
use views::check_views;

// The names the tests reach through `use super::*`.
#[cfg(test)]
use crate::model::{ColumnRole, Schema};
#[cfg(test)]
use crate::units::Dimension;

/// A resolution failure, located by a source span.
#[derive(Clone, Debug, PartialEq)]
pub struct ResolveError {
    pub message: String,
    pub span: Span,
    /// Context for the error at other spans; see [`TypeError::notes`].
    pub notes: Vec<Note>,
}

impl ResolveError {
    pub(crate) fn new(message: impl Into<String>, span: Span) -> Self {
        ResolveError {
            message: message.into(),
            span,
            notes: Vec::new(),
        }
    }
}

impl From<TypeError> for ResolveError {
    fn from(e: TypeError) -> Self {
        ResolveError {
            message: e.message,
            span: e.span,
            notes: e.notes,
        }
    }
}

/// Resolve a parsed program into one [`Schema`](crate::model::Schema) per
/// store and one [`ViewPlan`](crate::model::ViewPlan) per view, or every
/// error found along the way.
pub fn resolve(program: &Program) -> Result<ResolvedProgram, Vec<ResolveError>> {
    resolve_with_facts(program).0
}

/// [`resolve`], with the facts of every table the resolver reached
/// (`docs/toolkit/09-mcp.md`, "The facts layer"): every store and registry
/// that resolved, and every view, whether it checked, failed, or was not
/// checked because a table it reads failed.
pub fn resolve_with_facts(
    program: &Program,
) -> (
    Result<ResolvedProgram, Vec<ResolveError>>,
    Vec<crate::facts::TableFacts>,
) {
    let mut errors = Vec::new();
    let mut facts = Vec::new();

    let decls = collect_declarations(program, &mut errors);
    check_dim_aliases(&decls, &mut errors);
    naming::check_type_names(program, &mut errors);
    check_value_names(program, &decls, &mut errors);
    let env = value_environment(&decls, &mut errors);
    let tables = check_table_names(&decls, &mut errors);
    check_unused_units(&decls, &mut errors);

    // Pass 1.5 (ADR 0032): flatten each unit's key depth-first, detecting
    // key-reference cycles.  The flattened form drives store columns,
    // `domain` resolution, and unit-fixing shape conformance alike.
    let flat_units = flatten_units(&decls.units, &mut errors);

    let resolved_shapes = resolve_shapes(&decls, &mut errors);
    let schemas = resolve_schemas(&decls, &resolved_shapes, &flat_units, &env, &mut errors);
    facts.extend(schemas.iter().map(crate::facts::TableFacts::of_store));
    let (view_plans, view_facts) = check_views(
        &decls,
        &tables,
        &schemas,
        &env,
        &resolved_shapes,
        &flat_units,
        &mut errors,
    );
    facts.extend(view_facts);

    let resolved = if errors.is_empty() {
        Ok(ResolvedProgram {
            schemas,
            views: view_plans,
            scope: crate::consts::Scope::new(&env.const_values, &env.modules),
        })
    } else {
        Err(errors)
    };
    (resolved, facts)
}

/// Every top-level declaration of a program, by kind.
struct Declarations<'a> {
    units: HashMap<&'a str, &'a UnitDecl>,
    store_names: HashSet<&'a str>,
    stores: Vec<&'a StoreDecl>,
    shapes: HashMap<&'a str, &'a ShapeDecl>,
    enums: HashMap<&'a str, &'a EnumDecl>,
    views: Vec<&'a ViewDecl>,
    partitions: Vec<&'a PartitionDecl>,
    dim_aliases: DimAliases<'a>,
    imports: Vec<&'a mensura_syntax::ImportDecl>,
    const_decls: Vec<ConstDecl<'a>>,
}

/// Pass 1: collect unit, store, shape, and enum names (separate namespaces).
fn collect_declarations<'a>(
    program: &'a Program,
    errors: &mut Vec<ResolveError>,
) -> Declarations<'a> {
    let mut units: HashMap<&str, &UnitDecl> = HashMap::new();
    let mut store_names: HashSet<&str> = HashSet::new();
    let mut stores: Vec<&StoreDecl> = Vec::new();
    let mut shapes: HashMap<&str, &ShapeDecl> = HashMap::new();
    let mut enums: HashMap<&str, &EnumDecl> = HashMap::new();
    let mut views: Vec<&ViewDecl> = Vec::new();
    let mut partitions: Vec<&PartitionDecl> = Vec::new();
    let mut dim_aliases: DimAliases = HashMap::new();
    let mut imports: Vec<&mensura_syntax::ImportDecl> = Vec::new();
    let mut const_decls: Vec<ConstDecl> = Vec::new();

    for item in &program.items {
        match item {
            Item::Unit(u) => {
                if units.insert(&u.name.name, u).is_some() {
                    errors.push(ResolveError::new(
                        format!("duplicate unit `{}`", u.name.name),
                        u.name.span,
                    ));
                }
            }
            // A registry shares the store's declaration, namespace, and
            // resolution; only its `kind` differs (ADR 0033).
            Item::Store(s) | Item::Registry(s) => {
                let noun = s.kind.keyword();
                if !store_names.insert(&s.name.name) {
                    errors.push(ResolveError::new(
                        format!("duplicate {noun} `{}`", s.name.name),
                        s.name.span,
                    ));
                }
                stores.push(s);
            }
            Item::Shape(sh) => {
                if shapes.insert(&sh.name.name, sh).is_some() {
                    errors.push(ResolveError::new(
                        format!("duplicate shape `{}`", sh.name.name),
                        sh.name.span,
                    ));
                }
            }
            Item::Enum(e) => {
                let mut seen = HashSet::new();
                for v in &e.variants {
                    if !seen.insert(v.value.as_str()) {
                        errors.push(ResolveError::new(
                            format!("duplicate enum variant `{}`", v.value),
                            v.span,
                        ));
                    }
                }
                if enums.insert(&e.name.name, e).is_some() {
                    errors.push(ResolveError::new(
                        format!("duplicate enum `{}`", e.name.name),
                        e.name.span,
                    ));
                }
            }
            Item::View(v) => {
                for (message, span) in crate::blocks::binding_errors(&v.body, BlockItem::View) {
                    errors.push(ResolveError::new(message, span));
                }
                views.push(v);
            }
            Item::Partition(p) => {
                partitions.push(p);
            }
            Item::Import(i) => {
                imports.push(i);
            }
            // Only a bundled module's source gives `export` a meaning
            // (ADR 0075 decision 3).
            Item::Export(e) => errors.push(ResolveError::new(
                "`export` in a program file is not yet supported: it marks what a \
                 module offers its importers, and a program file cannot be imported \
                 yet, so it has nothing to export; remove the word `export`",
                Span::new(e.span.start, e.span.start + "export".len()),
            )),
            Item::Let(l) => match &l.kind {
                LetKind::DimAlias { params, body } => {
                    collect_dim_alias(&l.name, params, body, &mut dim_aliases, errors);
                }
                LetKind::Value { ty, value } => {
                    for (message, span) in crate::blocks::binding_errors(value, BlockItem::Const) {
                        errors.push(ResolveError::new(message, span));
                    }
                    const_decls.push(ConstDecl {
                        name: &l.name,
                        ty: ty.as_ref(),
                        value,
                    });
                }
            },
        }
    }

    Declarations {
        units,
        store_names,
        stores,
        shapes,
        enums,
        views,
        partitions,
        dim_aliases,
        imports,
        const_decls,
    }
}

/// Validate each alias body in an environment where its parameter stands
/// for itself; this also catches cross-alias reference cycles.
fn check_dim_aliases(decls: &Declarations, errors: &mut Vec<ResolveError>) {
    let Declarations {
        units,
        enums,
        dim_aliases,
        ..
    } = decls;
    for (name, def) in dim_aliases {
        let env = TlEnv {
            units,
            enums,
            aliases: dim_aliases,
            param: Some((def.param, TlBacking::Param(def.param.to_string()))),
        };
        let mut stack = vec![name.to_string()];
        match eval_tl(def.body, &env, &mut stack) {
            Ok(TlValue::Dim(_) | TlValue::Applied { .. }) => {}
            Ok(TlValue::Plain(ct)) => errors.push(ResolveError::new(
                format!(
                    "the body of dimension alias `{name}` must be a dimension, found `{}`",
                    type_name(&ct)
                ),
                def.body.span(),
            )),
            Err(e) => errors.push(e),
        }
    }
}

/// The value namespace (`12-modules-and-imports.md`): imports, top-level
/// `let`s (both kinds), and the intrinsic base units form one namespace,
/// and a collision is an error, not a shadow (ADR 0027, Decision 3).  A
/// value name may not reuse a store or view name either: pipeline
/// positions resolve table names and expression positions resolve value
/// names, and one name in both would read ambiguously (and make constant
/// folding unsound).
fn check_value_names(program: &Program, decls: &Declarations, errors: &mut Vec<ResolveError>) {
    let Declarations {
        store_names, views, ..
    } = decls;
    let mut table_names: HashSet<&str> = store_names.clone();
    for v in views {
        table_names.insert(&v.name.name);
    }
    let mut value_names: HashSet<&str> = HashSet::new();
    for item in &program.items {
        let (name, what) = match item {
            Item::Import(i) => (&i.name, "import"),
            Item::Let(l) => (&l.name, "`let` binding"),
            _ => continue,
        };
        if crate::units::BASE_UNITS.contains(&name.name.as_str()) {
            errors.push(ResolveError::new(
                format!(
                    "`{}` is an intrinsic base unit and cannot be redeclared",
                    name.name
                ),
                name.span,
            ));
            continue;
        }
        // The expression-level builtins are ambient intrinsics (ADR 0027,
        // Decision 4) and join the collision rule: now that a binding can
        // be a function (ADR 0030), `let sum { |x| x }` would otherwise
        // silently shadow the aggregate in application head position.
        // The six aggregates have left (ADR 0031, Decision 8): they are const
        // bindings in `bag` now, so `sum`, `min`, `max`, `any`, `all`, and
        // `count` are ordinary names a user may declare.  The protection
        // shrinks with the intrinsics, and covers only what is still ambient.
        // ADR 0031 Decision 7 adds the ordered primitives and the `desc` order
        // marker; the derived window vocabulary (`cumsum`, `lag`, ...) stays out,
        // since it lives in the bundled `series` module.  ADR 0053 retires
        // `to_real` (an ordinary name again, like the aggregates) and adds
        // `cast`, whose bracketed head is never looked up but must not be
        // shadowed by a binding a reader would mistake for it.  ADR 0060
        // adds `try`, ADR 0057 `format` and `parse`, ADR 0069 `fold_by`, and
        // ADR 0071 `map_ranked`.
        const EXPR_BUILTINS: [&str; 11] = [
            "cast",
            "format",
            "parse",
            "fold",
            "map",
            "map_ranked",
            "scan",
            "prescan",
            "fold_by",
            "desc",
            "try",
        ];
        if EXPR_BUILTINS.contains(&name.name.as_str()) {
            errors.push(ResolveError::new(
                format!(
                    "`{}` is an ambient builtin and cannot be redeclared",
                    name.name
                ),
                name.span,
            ));
            continue;
        }
        if !value_names.insert(&name.name) {
            errors.push(ResolveError::new(
                format!("duplicate {what} `{}`", name.name),
                name.span,
            ));
        }
        if table_names.contains(name.name.as_str()) {
            errors.push(ResolveError::new(
                format!(
                    "{what} `{}` collides with a store or view of the same name",
                    name.name
                ),
                name.span,
            ));
        }
    }
}

/// What an expression site may name: the imported modules, the evaluated
/// consts, the ambient environment they make, and the substitution that
/// folds them into a view body.
struct ValueEnv {
    modules: BTreeMap<String, &'static ModuleEnv>,
    const_values: BTreeMap<String, ConstValue>,
    /// The consts whose evaluation failed and was reported; a view reading
    /// one fails silently rather than calling the name unknown.
    failed_consts: BTreeSet<String>,
    ambient: crate::expr_check::Ambient,
    subst: crate::lower::Subst,
}

/// Resolve the imports and evaluate the consts into the [`ValueEnv`].
fn value_environment(decls: &Declarations, errors: &mut Vec<ResolveError>) -> ValueEnv {
    let Declarations {
        units,
        enums,
        dim_aliases,
        imports,
        const_decls,
        ..
    } = decls;

    // Resolve imports: a bare import is bundled-only (ADR 0027, Decision 6).
    // A bundled module's own diagnostics carry no usable span here (spans
    // have no file identity yet), so they report at the import site.
    let mut modules: BTreeMap<String, &'static ModuleEnv> = BTreeMap::new();
    for i in imports {
        match crate::modules::bundled(&i.name.name) {
            None => errors.push(ResolveError::new(
                format!(
                    "unknown module `{}`: a bare import resolves against the \
                     bundled modules only ({})",
                    i.name.name,
                    crate::modules::BUNDLED_MODULES
                        .iter()
                        .map(|m| format!("`{m}`"))
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
                i.name.span,
            )),
            Some(Err(messages)) => {
                for message in messages {
                    errors.push(ResolveError::new(message.clone(), i.span));
                }
            }
            Some(Ok(env)) => {
                modules.insert(i.name.name.clone(), env);
            }
        }
    }

    // Evaluate the const bindings: order-independent and non-recursive, so
    // evaluation is demand-driven with cycle detection (`crate::consts`).
    let ascription = |ty: &TypeExpr| -> Result<ColumnType, ResolveError> {
        resolve_type(ty, units, enums, dim_aliases)
    };
    let (const_values, const_errors) =
        eval_const_bindings(const_decls, &modules, &ascription, None);
    errors.extend(const_errors);

    // The ambient value environment every expression site sees: the
    // intrinsics, the consts, and each module as a record of its members
    // (`si.km` then types through ordinary member access).
    let mut ambient = crate::expr_check::intrinsics();
    for (name, value) in &const_values {
        // A function binding has no expression type yet (ADR 0030): it is
        // skipped, so a view referencing it reports an unknown name until
        // the checker's function type lands.
        if let Some(ty) = value.ty() {
            ambient.insert(name.clone(), ty);
        }
    }
    for (name, env) in &modules {
        ambient.insert(name.clone(), env.record());
    }
    // The enums, under names no program can write, so that a bracket naming
    // one types (`parse[Status!]`, ADR 0068) and its lowering can carry the
    // variants to the evaluator.
    let mut enum_types = BTreeMap::new();
    for e in enums.values() {
        let domain = ColumnType::Enum {
            name: e.name.name.clone(),
            variants: e.variants.iter().map(|v| v.value.clone()).collect(),
            ordered: e.ordered,
        };
        ambient.insert(
            crate::expr_check::enum_entry(&e.name.name),
            crate::expr_check::Ty::Value {
                domain: domain.clone(),
                opt: crate::expr_check::Optionality::Total,
                facts: crate::expr_check::Facts::NONE,
            },
        );
        enum_types.insert(e.name.name.clone(), domain);
    }
    let subst = crate::lower::Subst::new(&const_values, &modules, enum_types);
    let failed_consts = const_decls
        .iter()
        .map(|d| d.name.name.clone())
        .filter(|n| !const_values.contains_key(n))
        .collect();
    ValueEnv {
        modules,
        const_values,
        failed_consts,
        ambient,
        subst,
    }
}

/// The table namespace beyond the stores: the view names, and the table
/// each partition part reads.
struct TableNames<'a> {
    view_names: HashSet<&'a str>,
    part_sources: HashMap<String, &'a str>,
}

/// A unit that nothing names is an error (issue #130): a unit declares the
/// observations of stored data, so one no store, registry, or shape uses
/// is dead code or a mistake, and its field types would go unchecked.
/// A reference from another unit's field counts as a use.
fn check_unused_units<'a>(decls: &Declarations<'a>, errors: &mut Vec<ResolveError>) {
    fn named(ty: &TypeExpr) -> Option<&str> {
        match &ty.kind {
            mensura_syntax::TypeKind::Named(id) => Some(id.name.as_str()),
            _ => None,
        }
    }
    let unit_fields = decls.units.values().flat_map(|u| &u.fields);
    let store_fields = decls.stores.iter().flat_map(|s| &s.attrs);
    let shape_fields = decls.shapes.values().flat_map(|sh| &sh.attrs);
    let mut used: HashSet<&'a str> = unit_fields
        .chain(store_fields.chain(shape_fields).map(|a| &a.field))
        .filter_map(|f| named(&f.ty))
        .collect();
    used.extend(decls.stores.iter().map(|s| s.unit.name.as_str()));
    used.extend(
        decls
            .shapes
            .values()
            .filter_map(|sh| sh.unit.as_ref().map(|u| u.name.as_str())),
    );
    let mut unused: Vec<&UnitDecl> = decls
        .units
        .values()
        .filter(|u| !used.contains(u.name.name.as_str()))
        .copied()
        .collect();
    unused.sort_by_key(|u| u.name.span.start);
    for u in unused {
        errors.push(ResolveError::new(
            format!(
                "unit `{}` is never used: no store, registry, shape, or unit names it",
                u.name.name
            ),
            u.name.span,
        ));
    }
}

/// Stores and views share one table namespace at the storage level
/// (`docs/toolkit/04-processing-layer.md`): both materialize as a table
/// named after the declaration, so a collision is an error here, not a
/// surprise at runtime.
fn check_table_names<'a>(
    decls: &Declarations<'a>,
    errors: &mut Vec<ResolveError>,
) -> TableNames<'a> {
    let Declarations {
        store_names,
        views,
        partitions,
        ..
    } = decls;
    let mut view_names: HashSet<&str> = HashSet::new();
    for v in views {
        if !view_names.insert(&v.name.name) {
            errors.push(ResolveError::new(
                format!("duplicate view `{}`", v.name.name),
                v.name.span,
            ));
        }
        if store_names.contains(v.name.name.as_str()) {
            errors.push(ResolveError::new(
                format!(
                    "view `{}` collides with a store of the same name: stores and \
                     views share one table namespace",
                    v.name.name
                ),
                v.name.span,
            ));
        }
    }
    // A partition's name is the prefix of its parts' source names, so it
    // shares the table namespace too (ADR 0050).
    let mut partition_names: HashSet<&str> = HashSet::new();
    for p in partitions {
        let name = p.name.name.as_str();
        if !partition_names.insert(name) {
            errors.push(ResolveError::new(
                format!("duplicate partition `{name}`"),
                p.name.span,
            ));
        }
        if store_names.contains(name) || view_names.contains(name) {
            errors.push(ResolveError::new(
                format!(
                    "partition `{name}` collides with a store or view of the same name: \
                     they share one table namespace"
                ),
                p.name.span,
            ));
        }
    }
    // Tables are distinct regardless of case (ADR 0081 decision 3): a
    // table's name is its database name, which SQLite compares and Postgres
    // folds without regard to case, and its file name, on file systems that
    // may ignore case.  Checked in source order, so the later declaration
    // is the one reported.
    let mut tables: Vec<(&mensura_syntax::Ident, &str)> = Vec::new();
    tables.extend(decls.stores.iter().map(|s| (&s.name, s.kind.keyword())));
    tables.extend(views.iter().map(|v| (&v.name, "view")));
    tables.extend(partitions.iter().map(|p| (&p.name, "partition")));
    tables.sort_by_key(|(name, _)| name.span.start);
    let mut folded = naming::Folded::default();
    for (name, noun) in tables {
        if let Some(earlier) = folded.insert(&name.name) {
            errors.push(ResolveError::new(
                naming::case_collision(
                    noun,
                    &name.name,
                    earlier,
                    "a table's database and file names do not tell case apart",
                ),
                name.span,
            ));
        }
    }
    // The table each part reads, for view ordering: `partition.part` to the
    // partition's source.
    let part_sources: HashMap<String, &str> = partitions
        .iter()
        .flat_map(|p| {
            p.parts.iter().map(|part| {
                (
                    format!("{}.{}", p.name.name, part.name.name),
                    p.source.name.as_str(),
                )
            })
        })
        .collect();
    TableNames {
        view_names,
        part_sources,
    }
}

pub(crate) fn type_name(ty: &ColumnType) -> String {
    match ty {
        ColumnType::Text => "text".into(),
        ColumnType::Int => "int".into(),
        ColumnType::Real => "real".into(),
        ColumnType::Quantity(dim) => dim.type_name(),
        ColumnType::Bool => "bool".into(),
        ColumnType::Date => "date".into(),
        ColumnType::Instant => "instant".into(),
        ColumnType::DateTime => "datetime".into(),
        ColumnType::Enum { name, .. } => name.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn resolve_program(src: &str) -> Result<ResolvedProgram, Vec<ResolveError>> {
        let tokens = mensura_syntax::tokenize(src).expect("should lex");
        let program = mensura_syntax::parse(&tokens).expect("should parse");
        resolve(&program)
    }

    fn resolve_str(src: &str) -> Result<Vec<Schema>, Vec<ResolveError>> {
        resolve_program(src).map(|p| p.schemas)
    }

    fn errors(src: &str) -> Vec<ResolveError> {
        resolve_str(src).expect_err("should fail to resolve")
    }

    const ATTENTION: &str = r#"
        unit Machine { id: text }
        enum MachineStatus { "operational" "degraded" "failure" }
        store machines {
          unit { Machine }
          attr {
            status: MachineStatus
            last_service: date?
          }
        }
        view attention_needed {
          machines |> filter |_, r| r.status == "degraded"
        }
    "#;

    /// The `lateness` contract resolves onto the schema (ADR 0037
    /// decision 4): the bound is a const expression of the column's
    /// difference type, held as an exact integer count in the column's
    /// storage grain so the intake compares whole milliseconds.
    #[test]
    fn a_lateness_bound_resolves_to_whole_milliseconds() {
        let schemas = resolve_str(
            r#"
            import si
            unit Reading { machine_id: text  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { temperature: real }
              lateness { taken_at: 10.0 * si.minute }
            }
            "#,
        )
        .expect("should resolve");
        assert_eq!(schemas[0].lateness.len(), 1);
        assert_eq!(schemas[0].lateness[0].column, "taken_at");
        assert_eq!(schemas[0].lateness[0].bound, 600_000);
        // The grain is the key minus the contracted column (ADR 0041
        // decision 2): one watermark per machine, not one per registry.
        assert_eq!(schemas[0].lateness[0].grain, vec!["machine_id".to_string()]);
        // `diff(int) = int`: a count-based bound needs no unit machinery.
        let schemas = resolve_str(
            r#"
            unit Tick { seq: int }
            registry ticks {
              unit { Tick }
              attr { level: real }
              lateness { seq: 5 }
            }
            "#,
        )
        .expect("should resolve");
        assert_eq!(schemas[0].lateness[0].bound, 5);
        // The point *is* the whole key, so there is exactly one grain:
        // ADR 0037's global watermark recovered as the degenerate case.
        assert!(schemas[0].lateness[0].grain.is_empty());
    }

    /// The grain of an attribute-borne point is the whole key, which for
    /// the two fleet shapes is the same `{machine_id}` a key-borne point
    /// gives (ADR 0041 decision 2).  The attribute-versus-key choice
    /// changes gradings and duplicate handling, not the intake's grain.
    #[test]
    fn an_attribute_point_grains_by_the_whole_key() {
        let schemas = resolve_str(
            r#"
            import si
            unit Sensor { machine_id: text }
            registry vibrations {
              unit { Sensor }
              attr* {
                sampled_at: instant
                amplitude:  real
              }
              lateness { sampled_at: 30.0 * second }
            }
            "#,
        )
        .expect("should resolve");
        assert_eq!(schemas[0].lateness[0].bound, 30_000);
        assert_eq!(schemas[0].lateness[0].grain, vec!["machine_id".to_string()]);
    }

    /// Zero is legal and means monotone intake within a grain (ADR 0041
    /// decision 5): no row older than the newest already accepted.  It is
    /// the family's endpoint, not a new spelling.
    #[test]
    fn a_zero_bound_is_the_monotone_contract() {
        let schemas = resolve_str(
            r#"
            import si
            unit MeterRead { machine_id: text  read_at: instant }
            registry meter_reads {
              unit { MeterRead }
              attr { kwh: real }
              lateness { read_at: 0.0 * second }
            }
            "#,
        )
        .expect("should resolve");
        assert_eq!(schemas[0].lateness[0].bound, 0);
        assert_eq!(schemas[0].lateness[0].grain, vec!["machine_id".to_string()]);
    }

    /// Each way a `lateness` entry can be wrong is its own diagnostic.
    #[test]
    fn lateness_rejections_name_their_rule() {
        for (body, needle) in [
            // The mechanism argument needs the sole append-only intake.
            (
                "store readings { unit { Reading } attr { t: real } \
                 lateness { taken_at: 10.0 * si.minute } }",
                "belongs to a `registry`",
            ),
            (
                "registry readings { unit { Reading } attr { t: real } \
                 lateness { bogus: 10.0 * si.minute } }",
                "not a column",
            ),
            (
                "registry readings { unit { Reading } attr { t: real } \
                 lateness { taken_at: 10.0 * si.minute } \
                 lateness { taken_at: 5.0 * si.minute } }",
                "more than once",
            ),
            // The bound's type is the column's difference type.
            (
                "registry readings { unit { Reading } attr { t: real } \
                 lateness { taken_at: 10 } }",
                "must be a duration",
            ),
            (
                "registry readings { unit { Reading } attr { t: real } \
                 lateness { taken_at: 10.0 * kelvin } }",
                "must be a duration",
            ),
            // Zero is legal (ADR 0041 decision 5); negative is not, since
            // it would demand every row be ahead of the watermark.
            (
                "registry readings { unit { Reading } attr { t: real } \
                 lateness { taken_at: -1.0 * si.minute } }",
                "must not be negative",
            ),
            (
                "registry ticks { unit { Reading } attr { t: real } \
                 lateness { taken_at: 0.0 * si.minute  } }
                 registry more { unit { Reading } attr { seq: int } \
                 lateness { seq: -1 } }",
                "must not be negative",
            ),
            (
                "registry readings { unit { Reading } attr { t: real } \
                 lateness { taken_at: 0.0001 * second } }",
                "not rounded",
            ),
            // A point column, not any column.
            (
                "registry readings { unit { Reading } attr { t: real } \
                 lateness { t: 10.0 * si.minute } }",
                "difference type",
            ),
            (
                "registry readings { unit { Reading } attr { day: date } \
                 lateness { day: 10.0 * si.minute } }",
                "deferred",
            ),
            (
                "registry readings { unit { Reading } attr { note: text? } \
                 lateness { note: 10.0 * si.minute } }",
                "total column",
            ),
        ] {
            let src = format!(
                "import si\nunit Reading {{ machine_id: text  taken_at: instant }}\n{body}"
            );
            let errs = errors(&src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "`{needle}` not found in {:?}",
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
    }

    #[test]
    fn view_lowers_to_a_plan() {
        let program = resolve_program(ATTENTION).expect("should resolve");
        assert_eq!(program.views.len(), 1);
        let plan = &program.views[0];
        assert_eq!(plan.name, "attention_needed");
        assert_eq!(plan.sources, vec!["machines".to_string()]);
        assert_eq!(plan.cardinality, crate::table::Cardinality::Singletons);

        // The key comes first; the attributes keep role and optionality, in
        // whatever order the checker produced them.
        assert_eq!(plan.columns[0].name, "id");
        assert_eq!(plan.columns[0].role, ColumnRole::Key);
        let mut attrs: Vec<(&str, ColumnRole, bool)> = plan.columns[1..]
            .iter()
            .map(|c| (c.name.as_str(), c.role, c.optional))
            .collect();
        attrs.sort_by_key(|c| c.0);
        assert_eq!(
            attrs,
            vec![
                ("last_service", ColumnRole::Attr, true),
                ("status", ColumnRole::Attr, false),
            ]
        );

        // A `singletons` view is keyed at the storage level.
        assert!(plan.shape().keyed);
    }

    /// A store the view-over-view tests coarsen: `promote status` then
    /// `demote id` is a genuine coarsening, so it clears completeness
    /// (ADR 0035) and a reducer over it has an obligation to discharge.
    const VIEW_SOURCES: &str = r#"
        unit Machine { id: text }
        enum MachineStatus { "operational" "degraded" "failure" }
        store machines {
          unit { Machine }
          attr {
            commissioned: date
            status: MachineStatus
          }
        }
    "#;

    #[test]
    fn a_view_reads_another_view_in_dependency_order() {
        // The reader is declared first (ADR 0042 decision 2).
        let src = format!(
            "{VIEW_SOURCES}
            view per_status {{
              by_status |> map_bags |k, b| (.n = #b)
            }}
            view by_status {{
              machines |> promote status |> demote id |> assume {{ complete }}
            }}"
        );
        let program = resolve_program(&src).expect("should resolve");
        let names: Vec<&str> = program.views.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, vec!["by_status", "per_status"]);
        assert_eq!(program.views[1].sources, vec!["by_status".to_string()]);
    }

    #[test]
    fn a_view_source_carries_its_qualifiers() {
        // Without the upstream `assume`, the completeness the coarsening
        // cleared stays cleared across the view name, so the reducer
        // downstream rejects exactly as it would inside one body.
        let src = format!(
            "{VIEW_SOURCES}
            view by_status {{
              machines |> promote status |> demote id
            }}
            view per_status {{
              by_status |> map_bags |k, b| (.n = #b)
            }}"
        );
        let errs = errors(&src);
        assert!(
            errs.iter().any(|e| e.message.contains("complete")),
            "expected the reducer's completeness demand, got: {errs:?}"
        );
    }

    #[test]
    fn a_view_dependency_cycle_is_reported_once() {
        let src = format!(
            "{VIEW_SOURCES}
            view a {{ b |> flat_map |_, r| r }}
            view b {{ a |> flat_map |_, r| r }}
            view c {{ a |> flat_map |_, r| r }}"
        );
        let errs = errors(&src);
        assert_eq!(errs.len(), 1, "one diagnostic for the cycle: {errs:?}");
        assert!(
            errs[0]
                .message
                .contains("view dependency cycle: `a` -> `b` -> `a`"),
            "got: {errs:?}"
        );
    }

    #[test]
    fn a_view_reading_itself_is_a_cycle() {
        let src = format!("{VIEW_SOURCES} view a {{ a |> flat_map |_, r| r }}");
        let errs = errors(&src);
        assert!(
            errs.iter()
                .any(|e| e.message.contains("view dependency cycle: `a` -> `a`")),
            "got: {errs:?}"
        );
    }

    #[test]
    fn a_reader_of_a_failed_view_adds_no_diagnostic() {
        let src = format!(
            "{VIEW_SOURCES}
            view broken {{ nowhere |> flat_map |_, r| r }}
            view reader {{ broken |> flat_map |_, r| r }}"
        );
        let errs = errors(&src);
        let reader = src.find("view reader").unwrap();
        assert!(
            errs.iter()
                .any(|e| e.message.contains("unknown source `nowhere`")),
            "got: {errs:?}"
        );
        assert!(
            errs.iter().all(|e| e.span.start < reader),
            "nothing reported against the reader: {errs:?}"
        );
    }

    // A store that is declared but failed to resolve is not an unknown
    // source: its own error is the one to fix, and its readers add none.
    #[test]
    fn a_reader_of_a_failed_store_adds_no_diagnostic() {
        let src = "unit Machine { id: text }
            store readings { unit { Machine } attr { temp: real  Temp: real } }
            store sites { unit { Machine } attr { name: text } }
            view direct { readings |> flat_map |_, r| r }
            view looked { sites |> lookup readings |k, _| (.machine = k.machine) }
            view later { direct |> flat_map |_, r| r }
            partition halves {
              source { readings }
              parts { a { |k| k.machine == \"m1\" } b { otherwise } }
              flow { a -> b }
            }
            view part { halves.a }";
        let errs = errors(src);
        assert!(
            errs.iter().any(|e| e.message.contains("only in case")),
            "the root error is kept: {errs:?}"
        );
        let first_view = src.find("view direct").unwrap();
        assert!(
            errs.iter().all(|e| e.span.start < first_view),
            "nothing reported against the readers: {errs:?}"
        );
        // A name declared nowhere is still an unknown source.
        let ms = messages("view v { nowhere |> flat_map |_, r| r }");
        assert!(ms.iter().any(|m| m.contains("unknown source `nowhere`")));
    }

    #[test]
    fn only_table_positions_are_view_references() {
        // `status` is a column selector in `by_status` and a `let` in
        // `shadowed`, so neither reads the view `status`, and there is no
        // cycle.
        let src = format!(
            "{VIEW_SOURCES}
            view status {{ by_status |> flat_map |_, r| r }}
            view by_status {{ machines |> promote status }}
            view shadowed {{
              let status = machines;
              status |> flat_map |_, r| r
            }}"
        );
        let program = resolve_program(&src).expect("should resolve");
        let shadowed = program.views.iter().find(|v| v.name == "shadowed").unwrap();
        assert_eq!(shadowed.sources, vec!["machines".to_string()]);
    }

    #[test]
    fn resolves_basic_example() {
        let src = r#"
            unit Person { id: text }
            unit Department { code: text }
            enum Status { "active" "inactive" }

            store departments {
              unit { Department }
              attr { name: text }
            }
            store persons {
              unit { Person }
              attr { birthdate: date }
              attr { last_name: text }
            }
            store students {
              unit { Person }
              attr { admission: date }
              attr { status: Status }
            }
        "#;
        let schemas = resolve_str(src).expect("should resolve");
        assert_eq!(schemas.len(), 3);

        let students = schemas.iter().find(|s| s.store == "students").unwrap();
        assert_eq!(students.unit, "Person");
        let cols: Vec<(&str, ColumnRole, &ColumnType)> = students
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.role, &c.ty))
            .collect();
        assert_eq!(
            cols,
            vec![
                ("id", ColumnRole::Key, &ColumnType::Text),
                ("admission", ColumnRole::Attr, &ColumnType::Date),
                (
                    "status",
                    ColumnRole::Attr,
                    &ColumnType::Enum {
                        name: "Status".into(),
                        variants: vec!["active".into(), "inactive".into()],
                        ordered: false,
                    },
                ),
            ]
        );
    }

    #[test]
    fn ordered_enum_resolves_with_its_declaration_order() {
        let src = r#"
            enum Severity ordered { "low" "medium" "high" }
            unit Ticket { id: text }
            store tickets { unit { Ticket } attr { severity: Severity } }
        "#;
        let schemas = resolve_str(src).expect("should resolve");
        let ty = &schemas[0].columns[1].ty;
        assert_eq!(
            ty,
            &ColumnType::Enum {
                name: "Severity".into(),
                variants: vec!["low".into(), "medium".into(), "high".into()],
                ordered: true,
            }
        );
        assert!(ty.is_orderable());
    }

    #[test]
    fn instant_resolves_in_key_and_attribute_positions() {
        // ADR 0036: `instant` is a contextual built-in type name (no new
        // token), usable wherever `date` is, `?` included.
        let src = r#"
            unit Reading { machine_id: text  taken_at: instant }
            registry readings {
              unit { Reading }
              attr { confirmed_at: instant? }
            }
        "#;
        let schemas = resolve_str(src).expect("should resolve");
        let readings = schemas.iter().find(|s| s.store == "readings").unwrap();
        let cols: Vec<(&str, ColumnRole, &ColumnType, bool)> = readings
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.role, &c.ty, c.optional))
            .collect();
        assert_eq!(
            cols,
            vec![
                ("machine_id", ColumnRole::Key, &ColumnType::Text, false),
                ("taken_at", ColumnRole::Key, &ColumnType::Instant, false),
                ("confirmed_at", ColumnRole::Attr, &ColumnType::Instant, true),
            ]
        );
    }

    /// Each source must fail to resolve with one diagnostic containing every
    /// needle; a failure names the case.
    fn assert_rejections(cases: &[(&str, &[&str])]) {
        for (src, needles) in cases {
            let errs = resolve_str(src).expect_err(src);
            assert!(
                errs.iter()
                    .any(|e| needles.iter().all(|n| e.message.contains(n))),
                "{needles:?} not found for:\n{src}\ngot: {:?}",
                errs.iter().map(|e| &e.message).collect::<Vec<_>>()
            );
        }
    }

    // Key moves on a flattened compound component are deferred (ADR 0032),
    // whichever stage asks for them: `demote` and `promote` by name or by
    // dotted component, and `group_by` (ADR 0084) through the move it
    // derives, including a target that would drop the group's columns.
    #[test]
    fn compound_component_key_moves_are_deferred() {
        let decls = "unit Machine { id: text }
             unit Reading { machine: Machine  ts: int }
             store machines { unit { Machine } }
             store readings { unit { Reading } domain { machine: machines } attr { v: int } }";
        let group: &[&str] = &["`machine` is a unit-reference group", "not yet supported"];
        let component: &[&str] = &["`machine.id` is a component", "not yet supported"];
        let cases: Vec<(String, &[&str])> = [
            ("readings |> demote machine", group),
            ("readings |> demote machine.id", component),
            ("readings |> promote machine.id", component),
            ("readings |> group_by machine", group),
            ("readings |> group_by ts", group),
            ("readings |> group_by ()", group),
            ("readings |> group_by machine.id", component),
        ]
        .into_iter()
        .map(|(body, needles)| (format!("{decls}\nview t {{ {body} }}"), needles))
        .collect();
        let cases: Vec<(&str, &[&str])> = cases.iter().map(|(s, n)| (s.as_str(), *n)).collect();
        assert_rejections(&cases);
    }

    #[test]
    fn declaration_rejections_name_their_rule() {
        assert_rejections(&[
            (
                "store s { unit { Ghost } attr { a: text } }",
                &["unknown unit `Ghost`"],
            ),
            (
                "unit U { x: widget } store s { unit { U } }",
                &["unknown type `widget`"],
            ),
            // ADR 0056 decision 5: no declared type holds a failure.
            (
                "unit U { id: text } store s { unit { U } attr { a: int! } }",
                &["takes no `!`"],
            ),
            (
                "unit U { id: text } registry s { unit { U } attr { a: real?! } }",
                &["takes no `!`"],
            ),
            (
                "unit U { id: text } unit V { u: U! } store s { unit { V } }",
                &["takes no `!`"],
            ),
            ("let x: int! { 1 }", &["takes no `!`"]),
            // A const expression has no failure either.
            ("let x { invalid \"never\" }", &["always invalid: never"]),
            ("let x { 1 !! 2 }", &["`!!`"]),
            // `id` is both the key field and a declared attribute.
            (
                "unit Person { id: text } store s { unit { Person } attr { id: text } }",
                &["duplicate column `id`"],
            ),
            // A store has no parameters, so a `{param}` name cannot resolve.
            (
                "unit Person { id: text } store s { unit { Person } attr { `{x}`: text } }",
                &["none to interpolate"],
            ),
            (r#"enum Bad { "a" "a" }"#, &["duplicate enum variant `a`"]),
            (
                "unit U { a: text } unit U { b: text }",
                &["duplicate unit `U`"],
            ),
            // Whether a row exists is cardinality, not missingness (ADR 0010).
            (
                "unit Machine { id: text? } store readings { unit { Machine } }",
                &["a key field cannot be optional"],
            ),
            // A dimensioned real is a measurement, not an identity.
            (
                "unit Probe { depth: length[real] }
                 store probes { unit { Probe } attr { note: text } }",
                &[
                    "a key field must be",
                    "`length[real]` cannot be a key",
                    "belongs in the store's `attr` block",
                    "`index = true`",
                ],
            ),
            // A bundled module is in scope only after its `import`.
            (
                "unit Machine { id: text }
                 store readings { unit { Machine } attr* { level: real } }
                 view v {
                   readings |> assume { complete } |> map_bags |_, b| (.m = stats.mean b.level)
                 }",
                &["unknown name `stats`", "add `import stats`"],
            ),
            ("let x { math.sqrt 2.0 }", &["unknown module `math`", "add `import math`"]),
            // A program file cannot be imported, so it has nothing to export.
            ("export let x { 1 }", &["not yet supported", "remove the word `export`"]),
            ("export second", &["not yet supported", "nothing to export"]),
            ("let x { 2.0 * unicode }", &["unknown name `unicode`", "add `import unicode`"]),
            (
                "let x { abs (-1.0) }",
                &["unknown name `abs`", "`math.abs` after `import math`"],
            ),
            // An `attr` column in a `bag` store is deferred (ADR 0022).
            (
                "unit Machine { id: text }
                 store readings { unit { Machine } attr { location: text } attr* { kelvin: real } }",
                &["cannot mix `attr` and `attr*`"],
            ),
            // A cycle between stores through unit-reference attributes, with
            // no unit cycle.
            (
                "unit Person { id: text }
                 unit Machine { serial: text }
                 store persons {
                   unit { Person } domain { favorite: machines } attr { favorite: Machine }
                 }
                 store machines {
                   unit { Machine } domain { owner: persons } attr { owner: Person }
                 }",
                &["store dependency cycle"],
            ),
            (
                "unit Person { id: text }
                 unit Program { code: text }
                 store persons { unit { Person } }
                 store programs {
                   unit { Program } domain { coordinator: persons } attr { coordinator: Person? }
                 }",
                &["optional unit-reference attribute"],
            ),
            (
                "unit Person { id: text } store s { unit { Person } domain { x: others } }",
                &["unknown field `x` in `domain` block"],
            ),
            // A reference to a unit with no fields is deferred (ADR 0067
            // decision 9): as an attribute, with or without its `domain`
            // entry, and as a compound key's component.
            (
                "unit Fleet {}
                 unit Machine { id: text }
                 store settings { unit { Fleet } attr { cap: real } }
                 store machines { unit { Machine } attr { fleet: Fleet } }",
                &["`Fleet`, a unit with no fields, is not yet supported"],
            ),
            (
                "unit Fleet {}
                 unit Machine { id: text }
                 store settings { unit { Fleet } attr { cap: real } }
                 store machines {
                   unit { Machine } domain { fleet: settings } attr { fleet: Fleet }
                 }",
                &["`Fleet`, a unit with no fields, is not yet supported"],
            ),
            (
                "unit Fleet {}
                 unit Slot { fleet: Fleet  n: int }
                 store slots { unit { Slot } attr { cap: real } }",
                &["`Fleet`, a unit with no fields, is not yet supported"],
            ),
            (
                "unit Machine { id: text }
                 store machines { unit { Machine } attr { commissioned: date } }
                 view machines { machines |> flat_map |_, r| r }",
                &["collides with a store"],
            ),
            (
                "unit Machine { id: text }
                 store machines { unit { Machine } attr { commissioned: date } }
                 view v { machines |> flat_map |_, r| r }
                 view v { machines |> flat_map |_, r| r }",
                &["duplicate view"],
            ),
            (
                "let km { 1000.0 * meter }
                 view v { km |> flat_map |_, r| r }",
                &["`km` is a constant, not a table"],
            ),
        ]);
    }

    #[test]
    fn compound_store_flattens_the_key() {
        // Two-level flattening (ADR 0032): Enrollment -> Course -> Department
        // becomes dotted key columns, in declaration order, with the store's
        // own attributes after them.
        let src = r#"
            unit Person { id: text }
            unit Department { code: text }
            unit Course {
              department: Department
              name: text
              year: int
            }
            unit Enrollment {
              student: Person
              course: Course
            }
            store students { unit { Person } }
            store departments { unit { Department } }
            store courses {
              unit { Course }
              domain { department: departments }
            }
            store student_grades {
              unit { Enrollment }
              domain {
                student: students
                course: courses
              }
              attr { grade: real }
            }
        "#;
        let schemas = resolve_str(src).expect("should resolve");
        let grades = schemas
            .iter()
            .find(|s| s.store == "student_grades")
            .expect("student_grades resolves");
        let cols: Vec<(&str, ColumnRole)> = grades
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.role))
            .collect();
        assert_eq!(
            cols,
            vec![
                ("student.id", ColumnRole::Key),
                ("course.department.code", ColumnRole::Key),
                ("course.name", ColumnRole::Key),
                ("course.year", ColumnRole::Key),
                ("grade", ColumnRole::Attr),
            ]
        );
        // The foreign keys pair the flattened child columns with the target
        // store's key columns, in flattening order.
        assert_eq!(grades.foreign_keys.len(), 2);
        let course_fk = grades
            .foreign_keys
            .iter()
            .find(|fk| fk.field == "course")
            .expect("course resolves");
        assert_eq!(course_fk.unit, "Course");
        assert_eq!(course_fk.store, "courses");
        assert_eq!(course_fk.role, ColumnRole::Key);
        assert_eq!(
            course_fk.columns,
            vec![
                (
                    "course.department.code".to_string(),
                    "department.code".to_string()
                ),
                ("course.name".to_string(), "name".to_string()),
                ("course.year".to_string(), "year".to_string()),
            ]
        );
    }

    #[test]
    fn compound_attribute_resolves_through_domain() {
        // A unit-reference *attribute* flattens and resolves the same way
        // (`02-stores.md`, the `programs`/`coordinator` example).
        let src = r#"
            unit Person { id: text }
            unit Program { code: text }
            store persons { unit { Person } }
            store programs {
              unit { Program }
              domain { coordinator: persons }
              attr {
                name:        text
                coordinator: Person
              }
            }
        "#;
        let schemas = resolve_str(src).expect("should resolve");
        let programs = schemas
            .iter()
            .find(|s| s.store == "programs")
            .expect("programs resolves");
        let cols: Vec<(&str, ColumnRole)> = programs
            .columns
            .iter()
            .map(|c| (c.name.as_str(), c.role))
            .collect();
        assert_eq!(
            cols,
            vec![
                ("code", ColumnRole::Key),
                ("name", ColumnRole::Attr),
                ("coordinator.id", ColumnRole::Attr),
            ]
        );
        assert_eq!(programs.foreign_keys.len(), 1);
        assert_eq!(programs.foreign_keys[0].role, ColumnRole::Attr);
        assert_eq!(
            programs.foreign_keys[0].columns,
            vec![("coordinator.id".to_string(), "id".to_string())]
        );
    }

    #[test]
    fn unit_key_reference_cycle_is_an_error() {
        let src = r#"
            unit A { b: B }
            unit B { a: A }
            store things { unit { A } domain { b: others } }
            store others { unit { B } domain { a: things } }
        "#;
        let errs = errors(src);
        assert!(
            errs.iter()
                .any(|e| e.message.contains("unit key-reference cycle")),
            "got: {errs:?}"
        );
        // The cycle is reported once, at the field closing it; the stores
        // using the cyclic units stay silent about it.
        assert_eq!(
            errs.iter()
                .filter(|e| e.message.contains("unit key-reference cycle"))
                .count(),
            1
        );
    }

    #[test]
    fn domain_entry_diagnostics() {
        // Missing entry.
        let errs = errors(
            r#"
            unit Person { id: text }
            unit Enrollment { student: Person }
            store students { unit { Person } }
            store grades { unit { Enrollment } }
        "#,
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("needs a `domain` entry")),
            "got: {errs:?}"
        );

        // Entry naming a scalar field.
        let errs = errors(
            r#"
            unit Person { id: text }
            store students { unit { Person } domain { id: students } }
        "#,
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("does not name a unit-reference field")),
            "got: {errs:?}"
        );

        // Target tabulating the wrong unit.
        let errs = errors(
            r#"
            unit Person { id: text }
            unit Machine { serial: text }
            unit Enrollment { student: Person }
            store machines { unit { Machine } }
            store students { unit { Person } }
            store grades { unit { Enrollment } domain { student: machines } }
        "#,
        );
        assert!(
            errs.iter().any(|e| e
                .message
                .contains("but store `machines` tabulates `Machine`")),
            "got: {errs:?}"
        );

        // Bag target (ADR 0032: a `domain` target must be `singletons`).
        let errs = errors(
            r#"
            unit Person { id: text }
            unit Enrollment { student: Person }
            store students { unit { Person } attr* { note: text } }
            store grades { unit { Enrollment } domain { student: students } }
        "#,
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("must be a `singletons` store")),
            "got: {errs:?}"
        );
    }

    #[test]
    fn backtick_literal_name_in_store_resolves() {
        // A backtick-quoted literal name is the same as the bare identifier.
        let src = r#"
            unit Person { id: text }
            store s { unit { Person } attr { `extra`: text } }
        "#;
        let schema = &resolve_str(src).expect("should resolve")[0];
        assert!(schema.columns.iter().any(|c| c.name == "extra"));
    }

    #[test]
    fn enum_variants_equal_after_normalization_are_duplicates() {
        // The lexer normalizes literals to NFC (ADR 0054), so a composed
        // and a decomposed `é` are one variant spelled twice.
        let src = "enum Bad { \"caf\u{e9}\" \"cafe\u{301}\" }";
        let errs = errors(src);
        assert_eq!(errs.len(), 1, "{errs:?}");
        assert!(
            errs[0]
                .message
                .contains("duplicate enum variant `caf\u{e9}`")
        );
    }

    #[test]
    fn independent_errors_are_all_reported() {
        // An unknown unit in one store and an unknown type in another: two
        // distinct diagnostics, not just the first.
        let src = r#"
            unit U { id: text }
            store a { unit { Ghost } }
            store b { unit { U } attr { x: widget } }
        "#;
        let errs = errors(src);
        assert_eq!(errs.len(), 2);
    }

    #[test]
    fn shape_conformance_rejections_name_their_rule() {
        const PERSON: &str = "unit Person { id: text }\n";
        let cases: Vec<(String, &[&str])> = vec![
            (
                "store students : Ghost { unit { Person } }".into(),
                &["unknown shape `Ghost`"],
            ),
            (
                "shape PersonRecord { unit { Person } attr { admission: date } }
                 store students : PersonRecord { unit { Person } }"
                    .into(),
                &["missing attribute `admission`"],
            ),
            (
                "unit Course { code: text }
                 shape PersonRecord { unit { Person } attr { admission: date } }
                 store courses : PersonRecord { unit { Course } attr { admission: date } }"
                    .into(),
                &["tabulates `Person`", "tabulates `Course`"],
            ),
            (
                "shape PersonRecord { unit { Person } attr { admission: date } }
                 store students : PersonRecord { unit { Person } attr { admission: text } }"
                    .into(),
                &["type `date` in the shape but `text`"],
            ),
            // A total shape attribute is not met by an optional column.
            (
                "shape PersonRecord { unit { Person } attr { admission: date } }
                 store students : PersonRecord { unit { Person } attr { admission: date? } }"
                    .into(),
                &["`total` in the shape but `optional`"],
            ),
            (
                "shape S { unit { Person } } shape S { unit { Person } }".into(),
                &["duplicate shape `S`"],
            ),
            // Parameters and arguments.
            (
                "unit Course { code: text }
                 shape Tabular[U: Unit] { unit { U } }
                 store s : Tabular[Course] { unit { Person } }"
                    .into(),
                &["tabulates `Course`", "tabulates `Person`"],
            ),
            (
                "shape Tabular[U: Unit] { unit { U } }
                 store s : Tabular { unit { Person } }"
                    .into(),
                &["with 0 argument(s)", "declares 1"],
            ),
            (
                "shape PersonRecord { unit { Person } }
                 store s : PersonRecord[Person] { unit { Person } }"
                    .into(),
                &["with 1 argument(s)", "declares 0"],
            ),
            (
                "shape Tabular[U: Unit] { unit { U } }
                 store s : Tabular[Ghost] { unit { Person } }"
                    .into(),
                &["unknown unit `Ghost`"],
            ),
            (
                "shape D[U: Unit, U: Unit] { unit { U } }".into(),
                &["duplicate parameter `U`"],
            ),
            // `Unit` and `text` are the supported parameter types.
            (
                "shape Weighted[n: real] { unit { Person } }".into(),
                &["`real` parameters are not yet supported"],
            ),
            (
                "shape Ageable[date_field: text] { attr { `{date_field}`: date } }
                 store persons : Ageable[\"birthdate\"] { unit { Person } }"
                    .into(),
                &["missing attribute `birthdate`"],
            ),
            (
                "shape Tabular[U: Unit] { unit { U } }
                 store s : Tabular[\"Person\"] { unit { Person } }"
                    .into(),
                &["expects a unit name, but a string was given"],
            ),
            (
                "shape Ageable[date_field: text] { attr { `{date_field}`: date } }
                 store persons : Ageable[birthdate] { unit { Person } attr { birthdate: date } }"
                    .into(),
                &["expects a string, but `birthdate` was given"],
            ),
            (
                "shape Bad[col: text] { attr { `{other}`: real } }".into(),
                &["`other` is not a `text` parameter"],
            ),
            // Shapes constrain cardinality (ADR 0022): a shape with no
            // `attr*` requires `singletons`, and the mirror image.
            (
                "shape Calibrated { attr { kelvin: real } }
                 store readings : Calibrated { unit { Person } attr* { kelvin: real } }"
                    .into(),
                &[
                    "requires a `singletons` tabulation",
                    "but the store is `bag`",
                ],
            ),
            (
                "shape SensorLog { attr* { kelvin: real } }
                 store calibration : SensorLog { unit { Person } attr { kelvin: real } }"
                    .into(),
                &[
                    "requires a `bag` tabulation",
                    "but the store is `singletons`",
                ],
            ),
            (
                "shape Confused { attr { a: int } attr* { b: int } }".into(),
                &["cannot mix `attr` and `attr*`"],
            ),
        ];
        let cases: Vec<(String, &[&str])> = cases
            .into_iter()
            .map(|(src, needles)| (format!("{PERSON}{src}"), needles))
            .collect();
        let cases: Vec<(&str, &[&str])> = cases.iter().map(|(s, n)| (s.as_str(), *n)).collect();
        assert_rejections(&cases);

        // The same `attr` contract spans views (ADR 0019); the view's key is
        // `id`, so a claim of `Tabular[Site]` fails structurally.
        let summary = "import bag
            unit Machine { id: text }
            store readings { unit { Machine } attr { temperature: real } }
            unit Site { code: text }
            shape Tabular[U: Unit] { unit { U } }
            shape HasMin { attr { temp_min: real } }
            shape HasMaxText { attr { temp_max: text } }";
        let view = |claim: &str| {
            format!(
                "{summary}
                view v : {claim} {{
                  readings |> map_bags |k, b| (.temp_max = bag.max b.temperature)
                }}"
            )
        };
        let views = [
            (
                view("Tabular[Site]"),
                &["tabulates `Site`", "rather than"][..],
            ),
            (view("HasMin"), &["missing attribute `temp_min`"][..]),
            (
                view("HasMaxText"),
                &["type `text` in the shape but `real` in the view"][..],
            ),
        ];
        let views: Vec<(&str, &[&str])> = views.iter().map(|(s, n)| (s.as_str(), *n)).collect();
        assert_rejections(&views);
    }

    #[test]
    fn unused_unit_is_rejected() {
        // Issue #130: nothing names `U`, so its bad field type would
        // otherwise go unchecked.
        let errs = errors("unit U { id: frobnicate }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("unit `U` is never used")),
            "{errs:?}"
        );
        // Each kind of use counts: a store's unit, a shape's unit, and a
        // unit-reference field.
        for src in [
            "unit U { id: text } store s { unit { U } }",
            "unit U { id: text } shape S { unit { U } attr { x: int } }",
            "unit U { id: text } unit V { u: U } store s { unit { V } domain { u: t } }
             store t { unit { U } }",
        ] {
            assert!(resolve_str(src).is_ok(), "{src}: {:?}", resolve_str(src));
        }
        let errs = errors("unit U { id: text } unit V { u: U }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("unit `V` is never used")),
            "{errs:?}"
        );
    }

    #[test]
    fn retired_string_points_at_text() {
        // ADR 0054, amendment: `string` is not an alias of `text`.  Every
        // place a type is named says so, and no alias may take the name.
        for src in [
            "unit U { id: string } store s { unit { U } }",
            "unit U { id: text } store s { unit { U } attr { note: string? } }",
            "shape S[p: string] { attr { `{p}_z`: real } }",
        ] {
            let errs = errors(src);
            assert!(
                errs.iter()
                    .any(|e| e.message.contains("`string` was renamed")),
                "{src}: {errs:?}"
            );
        }
        let errs = errors("let string[T] { (length / time)[T] }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("built-in type name")),
            "{errs:?}"
        );
    }

    #[test]
    fn repeated_attr_blocks_merge() {
        // Several `attr` blocks are equivalent to one listing all attributes
        // (ADR 0019); a duplicate across blocks is the within-block error.
        let ok = r#"
            unit Person { id: text }
            store students { unit { Person } attr { a: date } attr { b: text } }
        "#;
        let schemas = resolve_str(ok).expect("should resolve");
        let names: Vec<&str> = schemas[0].columns.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, ["id", "a", "b"]);

        let dup = r#"
            unit Person { id: text }
            store students { unit { Person } attr { a: date } attr { a: date } }
        "#;
        let errs = errors(dup);
        assert!(errs[0].message.contains("duplicate column `a`"));
    }

    #[test]
    fn optional_attribute_resolves() {
        // A `?` makes the column optional; a bare type stays total (ADR 0010).
        let src = r#"
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr { last_service: date? }
              attr { vibration: real }
            }
        "#;
        let schemas = resolve_str(src).expect("should resolve");
        let readings = schemas.iter().find(|s| s.store == "readings").unwrap();
        let by = |n: &str| readings.columns.iter().find(|c| c.name == n).unwrap();
        assert!(by("last_service").optional);
        assert!(!by("vibration").optional);
        // The key is total even though `?` was not (and may not be) written.
        assert!(!by("id").optional);
    }

    // --- Naming rules (ADR 0081, docs/language/05-naming-and-casing.md) ---

    // Casing is style: what the resolver checks is that tables and columns
    // are distinct regardless of case, and that type names do not shadow.
    #[test]
    fn naming_rejections_name_their_rule() {
        assert_rejections(&[
            // Tables, across stores, registries, views, and partitions.
            (
                "unit U { id: text } store readings { unit { U } } \
                 registry Readings { unit { U } }",
                &["registry `Readings` differs from `readings` only in case"],
            ),
            (
                "unit U { id: text } store readings { unit { U } } \
                 view READINGS { readings }",
                &["view `READINGS` differs from `readings` only in case"],
            ),
            (
                "unit U { id: text } store readings { unit { U } } \
                 partition Readings { source { readings } \
                   parts { a { |k| k.id == \"x\" } b { otherwise } } flow { a -> b } }",
                &["partition `Readings` differs from `readings` only in case"],
            ),
            // Folding, not lowering: `ß` and `SS` fold alike.
            (
                "unit U { id: text } store straße { unit { U } } store STRASSE { unit { U } }",
                &["store `STRASSE` differs from `straße` only in case"],
            ),
            // Columns, across the key and the attributes.
            (
                "unit U { id: text } store s { unit { U } attr { Id: text } }",
                &["column `Id` differs from `id` only in case"],
            ),
            (
                "unit U { id: text } store s { unit { U } attr { temp: real  Temp: real } }",
                &["column `Temp` differs from `temp` only in case"],
            ),
            (
                "unit U { id: text } shape S { attr { temp: real  TEMP: real } }",
                &["attribute `TEMP` differs from `temp` only in case"],
            ),
            // The columns a view computes.
            (
                "unit U { id: text } store s { unit { U } attr { temp: real } } \
                 view v { s |> flat_map |_, r| (.temp = r.temp, .Temp = r.temp) }",
                &["view `v` computes columns `Temp` and `temp`, which differ only in case"],
            ),
            // Type names do not shadow a built-in or a base dimension.
            (
                "unit real { id: text } store s { unit { real } }",
                &["`real` is a built-in type name"],
            ),
            (
                r#"enum time { "a" "b" }"#,
                &["`time` is a built-in type name"],
            ),
            (
                "unit U { id: text } shape string { unit { U } }",
                &["`string` is a built-in type name"],
            ),
            (
                "unit U { id: text } shape S[length: Unit] { unit { length } }",
                &["`length` is a built-in type name"],
            ),
            (
                "let speed[int] { (length / time)[int] }",
                &["`int` is a built-in type name"],
            ),
            // Nor each other, across namespaces.
            (
                r#"unit Status { id: text } store s { unit { Status } }
                   enum Status { "a" "b" }"#,
                &["enum `Status` has the name of an earlier unit"],
            ),
            (
                r#"enum Speed { "slow" "fast" } let Speed[T] { (length / time)[T] }"#,
                &["dimension alias `Speed` has the name of an earlier enum"],
            ),
        ]);
    }

    // --- Store cardinality (ADR 0022) ---

    // A bag store: the machine is the entity, its readings recur.
    const BAG_READINGS: &str = r#"
        import bag
        unit Machine { id: text }
        store readings {
          unit { Machine }
          attr* {
            kelvin: real
            rpm:    int
          }
        }
    "#;

    #[test]
    fn bag_store_resolves_with_bag_cardinality() {
        let schemas = resolve_str(BAG_READINGS).expect("should resolve");
        assert_eq!(schemas.len(), 1);
        assert_eq!(schemas[0].cardinality, crate::table::Cardinality::Bag);
        // The storage mapping follows: no primary key for a bag store.
        assert!(!schemas[0].shape().keyed);
    }

    #[test]
    fn plain_store_stays_singletons() {
        // The default is unchanged (ADR 0001): no `attr*` block, `card <= 1`.
        let src = r#"
            unit Machine { id: text }
            store machines { unit { Machine } attr { commissioned: date } }
        "#;
        let schemas = resolve_str(src).expect("should resolve");
        assert_eq!(
            schemas[0].cardinality,
            crate::table::Cardinality::Singletons
        );
        assert!(schemas[0].shape().keyed);
    }

    #[test]
    fn reducing_view_over_a_bag_store_demands_completeness() {
        // A bag store's groups can be partial, so the ADR 0023 reducer
        // obligation bites; `assume { complete }` (or a future source-level
        // fact) discharges it.
        let bad = format!(
            "{BAG_READINGS}
            view stats {{ readings |> map_bags |k, b| (.max_kelvin = bag.max b.kelvin) }}"
        );
        let errs = errors(&bad);
        assert!(
            errs.iter()
                .any(|e| e.message.contains("reducing `map_bags`")),
            "expected the reducer completeness demand, got: {errs:?}"
        );

        let ok = format!(
            "{BAG_READINGS}
            view stats {{
              readings |> assume {{ complete }}
                       |> map_bags |k, b| (.max_kelvin = bag.max b.kelvin)
            }}"
        );
        let program = resolve_program(&ok).expect("assume discharges the reducer");
        assert_eq!(
            program.views[0].cardinality,
            crate::table::Cardinality::Singletons
        );
    }

    #[test]
    fn split_on_a_bag_store_routes_whole_entities() {
        // The point of the entity-keyed bag (ADR 0022): `split` hashes the
        // entity key, so tracked disjointness coincides with the leakage
        // boundary and the split re-binds losslessly.
        let src = format!(
            "{BAG_READINGS}
            view roundtrip {{
              let parts = readings |> split |k| k.id == \"m1\";
              parts |> union
            }}"
        );
        let program = resolve_program(&src).expect("should resolve");
        assert_eq!(program.views[0].cardinality, crate::table::Cardinality::Bag);
    }

    #[test]
    fn view_cardinality_is_checked_against_the_claimed_shape() {
        // A bag-shaped view satisfies an `attr*` shape and fails an
        // all-`attr` one; the singletons summary is the mirror image.
        let ok = format!(
            "{BAG_READINGS}
            shape SensorLog {{ attr* {{ kelvin: real }} }}
            view log : SensorLog {{ readings |> flat_map |k, r| r }}"
        );
        resolve_program(&ok).expect("a bag view satisfies an attr* shape");

        let bad = format!(
            "{BAG_READINGS}
            shape Calibrated {{ attr {{ kelvin: real }} }}
            view log : Calibrated {{ readings |> flat_map |k, r| r }}"
        );
        let errs = errors(&bad);
        assert!(errs.iter().any(|e| {
            e.message.contains("requires a `singletons` table")
                && e.message.contains("but the view's output is `bag`")
        }));
    }

    // ADR 0026 (`11-physical-units.md`): dimensioned column types and
    // dimension aliases.

    fn quantity(dim: &str) -> ColumnType {
        ColumnType::Quantity(Dimension::base(dim).unwrap())
    }

    #[test]
    fn dimensioned_columns_resolve() {
        let schemas = resolve_str(
            r#"
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* {
                temperature: temperature[real]
                vibration:   (length / time^2)[real]
              }
            }
        "#,
        )
        .expect("should resolve");
        let cols = &schemas[0].columns;
        assert_eq!(cols[1].ty, quantity("temperature"));
        let accel = Dimension::base("length").unwrap() / Dimension::base("time").unwrap().pow(2);
        assert_eq!(cols[2].ty, ColumnType::Quantity(accel));
    }

    #[test]
    fn dimension_aliases_expand_transparently() {
        let schemas = resolve_str(
            r#"
            let speed[T] { (length / time)[T] }
            let accel[T] { speed[T] / time[T] }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* {
                vibration: accel[real]
                velocity:  speed[real]
              }
            }
        "#,
        )
        .expect("should resolve");
        let cols = &schemas[0].columns;
        let length = Dimension::base("length").unwrap();
        let time = Dimension::base("time").unwrap();
        assert_eq!(cols[1].ty, ColumnType::Quantity(length / time.pow(2)));
        assert_eq!(cols[2].ty, ColumnType::Quantity(length / time));
    }

    #[test]
    fn dimension_type_errors_are_pointed() {
        // A bare dimension is not a column type.
        let errs = errors("unit U { id: text } store s { unit { U } attr { t: temperature } }");
        assert!(errs.iter().any(|e| {
            e.message
                .contains("apply it to a backing, `temperature[real]`")
        }));
        // `int` is never dimensioned.
        let errs =
            errors("unit U { id: text } store s { unit { U } attr { t: temperature[int] } }");
        assert!(errs.iter().any(|e| e.message.contains("never dimensioned")));
        // The backing must be `real`.
        let errs =
            errors("unit U { id: text } store s { unit { U } attr { t: temperature[bogus] } }");
        assert!(errs.iter().any(|e| {
            e.message
                .contains("the backing of a dimension must be `real`")
        }));
        // An alias must be applied.
        let errs = errors(
            "let speed[T] { (length / time)[T] }
             unit U { id: text } store s { unit { U } attr { v: speed } }",
        );
        assert!(errs.iter().any(|e| {
            e.message
                .contains("must be applied to a backing: write `speed[real]`")
        }));
        // Only dimensions combine under the type-level operators.
        let errs =
            errors("unit U { id: text } store s { unit { U } attr { t: (text / time)[real] } }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("`text` is not a dimension"))
        );
    }

    #[test]
    fn dimension_alias_declarations_are_validated() {
        // Recursive aliases are cycles.
        let errs = errors(
            "let a[T] { b[T] }
             let b[T] { a[T] }",
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("recursive dimension alias"))
        );
        // Exactly one backing parameter.
        let errs = errors("let speed[T, U] { (length / time)[T] }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("exactly one backing parameter"))
        );
        // An alias may not shadow the built-in type vocabulary.
        let errs = errors("let length[T] { (time / time)[T] }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("built-in type name"))
        );
    }

    #[test]
    fn view_preserves_column_dimensions() {
        // The dimension rides the domain through the pipeline checker: a
        // `max` rollup of a dimensioned column stays dimensioned, and unit
        // intrinsics type inside view bodies.
        let program = resolve_program(
            r#"
            import bag
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { temperature: temperature[real] }
            }
            view hottest {
              readings |> assume { complete }
                       |> map_bags |_, b| (.max_temperature = bag.max b.temperature)
            }
        "#,
        )
        .expect("should resolve");
        let plan = &program.views[0];
        let max_t = plan
            .columns
            .iter()
            .find(|c| c.name == "max_temperature")
            .expect("the rollup column");
        assert_eq!(max_t.ty, quantity("temperature"));
    }

    // ADR 0027 (`12-modules-and-imports.md`): imports, top-level consts,
    // and constant lowering.

    /// A lowered expression as fully parenthesized, span-free source, so a
    /// test states the exact structure it expects.
    fn render(e: &mensura_syntax::Expr) -> String {
        use mensura_syntax::{BinOp as B, ExprKind as K, UnOp};
        let op = |o: &B| match o {
            B::Pipe => "|>",
            B::Or => "or",
            B::And => "and",
            B::Eq => "==",
            B::Ne => "!=",
            B::Lt => "<",
            B::Le => "<=",
            B::Gt => ">",
            B::Ge => ">=",
            B::In => "in",
            B::Coalesce => "??",
            B::Recover => "!!",
            B::Min => "<<",
            B::Max => ">>",
            B::KeepLeft => "<:",
            B::KeepRight => ":>",
            B::Add => "+",
            B::Sub => "-",
            B::Mul => "*",
            B::Div => "/",
            B::Pow => "^",
        };
        match &e.kind {
            K::Int(n) => n.to_string(),
            K::Float(x) => format!("{x:?}"),
            K::Str(s) => format!("{s:?}"),
            K::Bool(b) => b.to_string(),
            K::Name(n) => n.clone(),
            K::Combiner(c) => format!("`{c}`"),
            K::Member(a, f) => format!("{}.{}", render(a), f.name),
            K::App(f, a) => format!("({} {})", render(f), render(a)),
            K::Unary(UnOp::Not, a) => format!("(not {})", render(a)),
            K::Unary(UnOp::Neg, a) => format!("(-{})", render(a)),
            K::Unary(UnOp::Card, a) => format!("(#{})", render(a)),
            K::Binary(o, a, b) => format!("({} {} {})", render(a), op(o), render(b)),
            K::Lambda { params, body, .. } => {
                let ps: Vec<&str> = params.iter().map(|p| p.name.as_str()).collect();
                format!("(|{}| {})", ps.join(", "), render(body))
            }
            K::Tuple(items) => {
                let items: Vec<String> = items.iter().map(render).collect();
                format!("({})", items.join(", "))
            }
            K::If { cond, then, els } => format!(
                "(if {} then {} else {})",
                render(cond),
                render(then),
                render(els)
            ),
            other => panic!("`render` does not cover {other:?}"),
        }
    }

    /// The body of the last pipeline stage's lambda in view `i`, as in
    /// `src |> op |_, r| BODY`.
    fn last_stage_body(program: &ResolvedProgram, i: usize) -> &mensura_syntax::Expr {
        use mensura_syntax::{BinOp, ExprKind, Stmt, flatten_app};
        let Some(Stmt::Expr(e)) = program.views[i].body.stmts.last() else {
            panic!("the view ends in an expression");
        };
        let ExprKind::Binary(BinOp::Pipe, _, stage) = &e.kind else {
            panic!("the view ends in a pipeline stage");
        };
        let (_, args) = flatten_app(stage);
        let Some(ExprKind::Lambda { body, .. }) = args.last().map(|a| &a.kind) else {
            panic!("the stage takes a lambda");
        };
        body
    }

    /// The rendered condition of a `filter |_, r| COND` in view `i`.
    fn filter_condition(program: &ResolvedProgram, i: usize) -> String {
        render(last_stage_body(program, i))
    }

    #[test]
    fn imports_and_consts_resolve_and_lower() {
        let program = resolve_program(
            r#"
            import si
            let limit { 350.0 * kelvin }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* {
                temperature: temperature[real]
                distance:    length[real]
              }
            }
            view hot {
              readings |> filter |_, r|
                r.temperature > limit and r.distance > 2.0 * si.km
            }
        "#,
        )
        .expect("should resolve");
        // The lowered body carries only literals for the consts: `limit`
        // folded to 350.0, `si.km` to 1000.0, and no name references remain.
        assert_eq!(
            filter_condition(&program, 0),
            "((r.temperature > 350.0) and (r.distance > (2.0 * 1000.0)))"
        );
    }

    #[test]
    fn unicode_folds_at_const_time() {
        // ADR 0061: constant text computes; a calendar call has no
        // constant date to fold.
        let program = resolve_program(
            r#"
            import unicode
            let tag { unicode.upper (unicode.trim " straße ") }
            let width { unicode.code_points tag }
            unit Machine { id: text }
            store readings { unit { Machine } attr* { site: text  n: int } }
            view near {
              readings |> filter |_, r| r.site == tag and r.n < width
            }
        "#,
        )
        .expect("should resolve");
        assert_eq!(
            filter_condition(&program, 0),
            "((r.site == \"STRASSE\") and (r.n < 7))"
        );
    }

    #[test]
    fn math_folds_at_const_time() {
        // ADR 0061: a const application computes, with the same rules.
        let program = resolve_program(
            r#"
            import math
            let side { math.sqrt (2.25 * meter * meter) }
            let half { math.div 7 2 }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { distance: length[real]  n: int }
            }
            view near {
              readings |> filter |_, r|
                r.distance < side and r.n > half
            }
        "#,
        )
        .expect("should resolve");
        assert_eq!(
            filter_condition(&program, 0),
            "((r.distance < 1.5) and (r.n > 3))"
        );
        for (src, needle) in [
            // A const expression is never failed or unrepresentable.
            (
                "import math\nlet bad { math.sqrt (-1.0) }",
                "`math.sqrt` of a negative number",
            ),
            (
                "import math\nlet bad { math.exp 1000.0 }",
                "real overflow in `math.exp`",
            ),
            (
                "import math\nlet bad { math.round_even (-308) 1.7976931348623157e308 }",
                "real overflow in `math.round_even`",
            ),
            (
                "import math\nlet bad { math.div 1 0 }",
                "`math.div` by zero",
            ),
            (
                "import math\nlet bad { math.sqrt (2.0 * meter) }",
                "every exponent even",
            ),
        ] {
            // The failure is inside the module's body, but it is reported
            // at the call, in the program's own source.
            let call = src.find("math.").expect("a call")..src.len() - 2;
            let errs = errors(src);
            assert!(
                errs.iter().any(|e| e.message.contains(needle)
                    && call.contains(&e.span.start)
                    && e.span.end <= call.end),
                "{src}: {errs:?}"
            );
        }
    }

    #[test]
    fn consts_are_order_independent_but_not_recursive() {
        // `km` is declared after its user: order-independence.
        resolve_program(
            "let two_km { 2.0 * km }
             let km { 1000.0 * meter }",
        )
        .expect("order-independent bindings");
        // A cycle is a diagnostic.
        let errs = errors(
            "let a { b + 1.0 }
             let b { a + 1.0 }",
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("recursive const binding"))
        );
    }

    #[test]
    fn a_failed_const_is_reported_once() {
        // Its readers, direct or through another binding, fail silently.
        let errs = errors(
            "let a { 1.0 + \"x\" }
             let b { a * 2.0 }
             let c { b + a }",
        );
        assert_eq!(errs.len(), 1, "{errs:?}");
    }

    #[test]
    fn const_blocks_host_local_lets() {
        // The value body is the ordinary statement block (ADR 0027,
        // Decision 1 as revised): local `let`s scope lexically and the
        // trailing expression is the result.
        let program = resolve_program(
            "let overheat: temperature[real] {
                 let base = 300.0 * kelvin;
                 base + 50.0 * kelvin
             }",
        )
        .expect("a const block with locals resolves");
        assert!(program.schemas.is_empty());
        // An `assert` in a const block is deferred.
        let errs = errors("let x { assert true; 1.0 }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("`assert` in a const binding"))
        );
        // A block without a trailing result has no value.
        let errs = errors("let x { let y = 1.0; }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("must end in its result expression"))
        );
    }

    #[test]
    fn const_ascriptions_are_checked() {
        resolve_program("let limit: temperature[real] { 350.0 * kelvin }")
            .expect("a correct ascription");
        let errs = errors("let limit: temperature[real] { 350.0 }");
        assert!(errs.iter().any(|e| {
            e.message
                .contains("declared `temperature[real]` but its value is `real`")
        }));
    }

    #[test]
    fn const_lambdas_apply_and_curry() {
        // The ADR 0030 motivating program: currying is explicit, partial
        // binding is ordinary application, `three` folds to 3.
        let program = resolve_program(
            r#"
            let add { |a| |b| a + b }
            let add1 { add 1 }
            let three { add1 2 }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view sized {
              readings |> filter |_, r| r.size > three
            }
        "#,
        )
        .expect("const lambdas evaluate");
        assert_eq!(filter_condition(&program, 0), "(r.size > 3)");
        // A two-argument spine on a curried function is two ordinary
        // applications, no over-application mechanism.
        resolve_program("let add { |a| |b| a + b }\nlet v { add 1 2 }")
            .expect("a curried spine saturates one step at a time");
    }

    #[test]
    fn tupled_lambdas_take_exactly_their_tuple() {
        // `|a, b|` binds one 2-tuple parameter (ADR 0030, Decision 2).
        resolve_program(
            "let addt { |a, b| a + b }
             let add1t { |a| addt (1, a) }
             let threet { add1t 2 }",
        )
        .expect("a tupled application saturates");
        // Partial binding of a tupled function is an error, with the
        // currying hint.
        let errs = errors("let addt { |a, b| a + b }\nlet bad { addt 1 }");
        assert!(errs.iter().any(|e| {
            e.message.contains("expects a tuple of 2 values")
                && e.message.contains("currying is written")
        }));
        // A tuple of the wrong width names both sides.
        let errs = errors("let addt { |a, b| a + b }\nlet bad { addt (1, 2, 3) }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("expects a tuple of 2 values, found 3"))
        );
    }

    #[test]
    fn applying_a_non_function_is_an_error() {
        let errs = errors("let x { 1 }\nlet y { x 2 }");
        assert!(errs.iter().any(|e| {
            e.message
                .contains("cannot apply a value of type `int`: it is not a function")
        }));
        // Over-applying a saturated tupled call applies its scalar result.
        let errs = errors("let addt { |a, b| a + b }\nlet bad { addt (1, 2) 3 }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("cannot apply a value of type `int`"))
        );
    }

    // ADR 0074: a literal reads as `real` only where it is written, so a
    // binding keeps its `int`, at const time too; and one literal cannot
    // stand for both types in one view.
    #[test]
    fn a_bound_int_is_not_read_as_real() {
        let stores = "unit Sensor { id: text }
            store readings { unit { Sensor } attr { celsius: real  count: int } }\n";
        for (src, needle) in [
            (
                "let limit { 80 }\n\
                 view v { readings |> flat_map |k, r| (.hot = r.celsius > limit) }",
                "same type",
            ),
            (
                "view v { readings |> flat_map |k, r| \
                 { let limit = 80; (.hot = r.celsius > limit) } }",
                "same type",
            ),
            ("let k { 3 }\nlet bad { 2.5 * k }", "is not defined on"),
            (
                "let cap { |v| if v > 3 then 0 else v }\n\
                 view v { readings |> flat_map |k, r| (.a = cap r.celsius, .b = cap r.count) }",
                "at one use of its function and for an `int` at another",
            ),
        ] {
            let errs = errors(&format!("{stores}{src}"));
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "{src}: {errs:?}"
            );
        }
    }

    // ADR 0072: every `let` is read, and inside a lambda none rebinds a
    // name already bound there.
    #[test]
    fn every_binding_is_read_and_none_rebinds_inside_a_lambda() {
        let stores = "unit Sensor { id: text }
            store readings { unit { Sensor } attr { celsius: real } }\n";
        let unread = "is bound but never read";
        let rebound = "is already bound in this lambda";
        for (src, needle) in [
            ("let a { let b = 1; 2 }", unread),
            ("view v { let t = readings; readings }", unread),
            (
                "view v { let (hot, cold) = readings |> split |k| k.id == \"a\"; hot }",
                unread,
            ),
            (
                "view v { readings |> flat_map |k, r| { let c = r.celsius; (.f = 1.0) } }",
                unread,
            ),
            (
                "view v { readings |> flat_map |k, r| { let r = r.celsius; (.f = r) } }",
                rebound,
            ),
            (
                "view v { readings |> flat_map |k, r| \
                 { let c = r.celsius; let c = c * 2.0; (.f = c) } }",
                rebound,
            ),
            (
                "view v { readings |> flat_map |k, r| { let c = r.celsius; \
                 (.f = { let c = 2.0; c }) } }",
                rebound,
            ),
            ("let f { |x| { let x = 1; x } }", rebound),
        ] {
            let errs = errors(&format!("{stores}{src}"));
            assert!(
                errs.iter().any(|e| e.message.contains(needle)),
                "{src}: {errs:?}"
            );
        }
        // A discarded side is `_`, and a later `let` may read an earlier one.
        resolve_program(&format!(
            "{stores}view v {{ let (hot, _) = readings |> split |k| k.id == \"a\"; \
             let warm = hot; warm }}"
        ))
        .expect("every binding read");
    }

    // A forgotten `;` before a block's result lets the last `let` swallow the
    // result line as an argument: reported once, as the `;` at the end of
    // the `let`'s line, and not as an unread binding.
    #[test]
    fn a_let_that_swallows_the_result_line_asks_for_its_semicolon() {
        let stores = "unit Sensor { id: text }
            store readings { unit { Sensor } attr { celsius: real } }\n";
        for (src, last) in [
            ("view v {\n  let t = readings\n  t }", "readings"),
            (
                "view v {\n  readings\n    |> demote id\n    |> assume { complete }\n    \
                 |> map_bags |_, b| {\n      let n = #b\n      (.n = n) }\n}",
                "b",
            ),
            ("let x {\n  let y = 1.0\n  (y) }", "0"),
        ] {
            let program = format!("{stores}{src}");
            let errs = errors(&program);
            let semi: Vec<_> = errs
                .iter()
                .filter(|e| e.message.contains("expected `;` after this"))
                .collect();
            assert_eq!(semi.len(), 1, "{src}: {errs:?}");
            assert!(
                program[semi[0].span.start..semi[0].span.end].ends_with(last),
                "{src}: {errs:?}"
            );
            assert!(
                !errs
                    .iter()
                    .any(|e| e.message.contains("bound but never read")),
                "{src}: {errs:?}"
            );
        }
    }

    #[test]
    fn closures_capture_by_value_and_shadow_lexically() {
        // A closure escaping its block keeps the block's locals.
        let program = resolve_program(
            r#"
            let f { let y = 1; |x| x + y }
            let v { f 2 }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view sized {
              readings |> filter |_, r| r.size > v
            }
        "#,
        )
        .expect("capture by value");
        assert_eq!(filter_condition(&program, 0), "(r.size > 3)");
        // A parameter shadows a captured local of the same name...
        resolve_program("let f { let x = 10; let g = |x| x; g x }\nlet v { f }")
            .expect("parameter shadows a captured local");
        // ...and a top-level binding; the body still reaches unshadowed
        // top-level names on demand.
        resolve_program(
            "let c { 5 }
             let f { |c| c + 0 }
             let g { |x| x + c }
             let v { f 1 + g 1 }",
        )
        .expect("parameter shadows a top-level binding");
    }

    #[test]
    fn dimensions_flow_through_const_functions() {
        // The ascription checks the *result* of applying the function.
        resolve_program(
            "let vel[T] { (length / time)[T] }
             let per_s { |x| x / second }
             let speed: vel[real] { per_s (100.0 * meter) }",
        )
        .expect("a dimensioned result type-checks its ascription");
        let errs = errors(
            "let per_s { |x| x / second }
             let bad { per_s (100.0 * meter) + 1.0 }",
        );
        assert!(errs.iter().any(|e| e.message.contains("dimensions differ")));
    }

    #[test]
    fn recursive_const_functions_hit_the_depth_limit() {
        // Dynamic recursion escapes the definitional cycle detector (a
        // lambda defers the reference), so the depth guard catches it.
        let errs = errors("let f { |x| f x }\nlet v { f 1 }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("application depth limit"))
        );
    }

    #[test]
    fn const_lambda_shape_errors() {
        // Zero parameters: nothing to apply.
        let errs = errors("let f { || 1 }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("at least one parameter"))
        );
        // Duplicate parameter names.
        let errs = errors("let f { |a, a| a }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("duplicate lambda parameter `a`"))
        );
        // A `: type` ascription on a function binding.
        let errs = errors("let f: real { |x| x }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("cannot carry a `: type` ascription"))
        );
        // A const expression is never failed, so `try` has nothing to do
        // there (ADR 0060 decision 2).
        let errs = errors("let bad { try 1 }");
        assert!(errs.iter().any(|e| {
            e.message
                .contains("`try` cannot be evaluated in a const binding")
        }));
        // Arithmetic on a function names it in the diagnostic.
        let errs = errors("let f { |x| x }\nlet bad { f + 1 }");
        assert!(errs.iter().any(|e| {
            e.message
                .contains("`+` is not defined on `function` and `int`")
        }));
    }

    #[test]
    fn const_functions_type_in_view_bodies() {
        // A view body applies a const function (ADR 0030): the body
        // re-types per call site, so `add 1 2` is an `int` here.
        resolve_program(
            r#"
            let add { |a| |b| a + b }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view sized {
              readings |> filter |_, r| r.size > add 1 2
            }
        "#,
        )
        .expect("a const function application types in a view body");
        // A bare (unapplied) function in scalar position is an error.
        let errs = errors(
            r#"
            let add { |a| |b| a + b }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view sized {
              readings |> filter |_, r| r.size > add
            }
        "#,
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("found a function (apply it)"))
        );
    }

    #[test]
    fn const_function_bodies_retype_per_call_site() {
        // Exact per-site checking: the same function serves a dimensioned
        // column, and a domain error inside the body reports with the
        // call-site note appended (ADR 0030, Consequences).
        resolve_program(
            r#"
            let warmer { |x| x + 1.0 * kelvin }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { temperature: temperature[real] }
            }
            view hot {
              readings |> filter |_, r|
                warmer r.temperature > 300.0 * kelvin
            }
        "#,
        )
        .expect("the body types at the call site's dimension");
        let errs = errors(
            r#"
            let warmer { |x| x + 1.0 * kelvin }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view hot {
              readings |> filter |_, r| warmer r.size > 2
            }
        "#,
        );
        // The body diagnostic (definition-site span), carrying the call as a
        // note rather than as an error of its own.
        assert!(errs.iter().any(|e| {
            e.message
                .contains("operands of the same type, found int and temperature[real]")
                && e.notes
                    .iter()
                    .any(|n| n.message.contains("while applying `warmer` here"))
        }));
        assert!(
            errs.iter().all(|e| !e.message.contains("while applying")),
            "{errs:?}"
        );
    }

    #[test]
    fn const_function_applications_beta_reduce_at_lowering() {
        // ADR 0030, Decision 5: `add1 r.size` reaches the runtime as
        // `1 + r.size`; no function name and no residual lambda beyond the
        // pipeline op's own remain in the lowered body.
        let program = resolve_program(
            r#"
            let add { |a| |b| a + b }
            let add1 { add 1 }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view sized {
              readings |> filter |_, r| r.size > add1 r.size
            }
        "#,
        )
        .expect("should resolve");
        assert_eq!(filter_condition(&program, 0), "(r.size > (1 + r.size))");
        // A value-level pipe into a const function reduces the same way.
        let program = resolve_program(
            r#"
            let add1 { |b| b + 1 }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view sized {
              readings |> filter |_, r| (r.size |> add1) > 0
            }
        "#,
        )
        .expect("should resolve");
        assert_eq!(filter_condition(&program, 0), "((r.size + 1) > 0)");
    }

    #[test]
    fn a_qualified_module_function_beta_reduces() {
        // ADR 0031, Decision 8.  `bag.max b.x` must reach the runtime as the
        // `fold` spine the module defines, with no residual qualified name:
        // `si` exports only scalars, so lowering used to assume every module
        // member had a literal, and `bag` is the first to break that.
        let program = resolve_program(
            r#"
            import bag
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr { size: int }
            }
            view summary {
              readings |> assume { complete } |> map_bags |_, b| (.m = bag.max b.size)
            }
        "#,
        )
        .expect("should resolve");
        use mensura_syntax::{ExprKind, RecordItem, flatten_app};
        let ExprKind::Record(items) = &last_stage_body(&program, 0).kind else {
            panic!("the `map_bags` body is a record");
        };
        let [RecordItem::Field(m)] = &items[..] else {
            panic!("one field, `.m`");
        };
        // The spine is the module's `fold` at `>>`, and the eta-expansion's
        // parameter is applied away: the bag argument is the caller's own.
        let (head, args) = flatten_app(&m.value);
        let rendered: Vec<String> = args.iter().map(|a| render(a)).collect();
        assert_eq!(render(head), "fold", "{rendered:?}");
        assert_eq!(rendered.len(), 3, "{rendered:?}");
        assert_eq!(rendered[0], "`>>`");
        assert_eq!(rendered[2], "b.size");
    }

    #[test]
    fn beta_reduction_avoids_capturing_the_callers_names() {
        // Substituting `r.size` under the function's own `|r|` binder must
        // not capture the caller's `r`: the binder alpha-renames, and full
        // application then eliminates the renamed parameter entirely.
        let program = resolve_program(
            r#"
            let pick { |x| |r| r + x }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view sized {
              readings |> filter |_, r| (pick r.size 2) > 0
            }
        "#,
        )
        .expect("should resolve");
        // Captured, the inner `r` would bind the caller's and reduce to
        // `2 + 2.size`; avoided, the caller's `r.size` survives.
        assert_eq!(filter_condition(&program, 0), "((2 + r.size) > 0)");
    }

    #[test]
    fn mutually_recursive_functions_hit_the_checker_depth_guard() {
        // Each binding evaluates fine in isolation (a lambda defers the
        // reference), so the recursion only manifests while typing an
        // application in a view body.
        let errs = errors(
            r#"
            let f { |x| g x }
            let g { |x| f x }
            unit Machine { id: text }
            store readings {
              unit { Machine }
              attr* { size: int }
            }
            view sized {
              readings |> filter |_, r| r.size > f 1
            }
        "#,
        );
        assert!(errs.iter().any(|e| e.message.contains("nest too deeply")));
    }

    #[test]
    fn expression_builtins_cannot_be_redeclared() {
        // A binding that would shadow an ambient builtin in head position is
        // an error (ADR 0027, Decision 3).  The protection covers exactly
        // what is still ambient, which after ADR 0031 Decision 8 and
        // ADR 0053 is the primitives and `cast`, and `try` (ADR 0060).
        for name in [
            "cast",
            "format",
            "parse",
            "fold",
            "map",
            "map_ranked",
            "try",
        ] {
            let errs = errors(&format!("let {name} {{ |x| x }}"));
            assert!(
                errs.iter().any(|e| e
                    .message
                    .contains(&format!("`{name}` is an ambient builtin"))),
                "`{name}` should still be protected"
            );
        }
        // And the six aggregates are *not* protected any more: they left the
        // initial environment with the `bag` module, so their names returned
        // to users (ADR 0031, Decision 8, and its "Positive" consequence).
        // `docs/language/03-shapes.md`'s `let count = ...` example is legal
        // again because of exactly this.
        // `to_real` joined them when `cast` replaced it (ADR 0053).
        for name in ["sum", "min", "max", "count", "any", "all", "to_real"] {
            assert!(
                resolve_str(&format!("let {name} {{ |x| x }}")).is_ok(),
                "`{name}` should be an ordinary name now"
            );
        }
    }

    #[test]
    fn value_namespace_collisions_are_errors() {
        // An intrinsic cannot be redeclared.
        let errs = errors("let meter { 2.0 }");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("intrinsic base unit"))
        );
        // Imports and lets share one namespace.
        let errs = errors(
            "import si
             let si { 1.0 }",
        );
        assert!(errs.iter().any(|e| e.message.contains("duplicate")));
        // A value name may not reuse a table name.
        let errs = errors(
            "unit Machine { id: text }
             store readings { unit { Machine } attr* { kelvin_r: real } }
             let readings { 1.0 }",
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("collides with a store or view"))
        );
    }

    #[test]
    fn unknown_module_and_member_are_pointed() {
        let errs = errors("import geo");
        assert!(
            errs.iter()
                .any(|e| e.message.contains("unknown module `geo`"))
        );
        let errs = errors(
            "import si
             let x { si.bogus }",
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("module `si` has no member `bogus`"))
        );
        // A module name is not a value.
        let errs = errors(
            "import si
             let x { si }",
        );
        assert!(
            errs.iter()
                .any(|e| e.message.contains("`si` is a module, not a value"))
        );
    }

    // --- partitions and a view's part (ADR 0050) ---------------------------

    const PATIENTS: &str = r#"
        import bag
        unit Patient { cohort: text  id: int }
        store patients { unit { Patient } attr { age: real } }
    "#;

    fn partition(parts: &str, flow: &str) -> String {
        format!(
            "{PATIENTS}\npartition by_patient {{ source {{ patients }} parts {{ {parts} }} \
             flow {{ {flow} }} }}\n"
        )
    }

    fn messages(src: &str) -> Vec<String> {
        resolve_program(src)
            .expect_err("should fail to resolve")
            .into_iter()
            .map(|e| e.message)
            .collect()
    }

    #[test]
    fn a_flow_must_be_closed_and_one_way() {
        let two = "train { |k| k.id < 500 } test { otherwise }";
        assert!(
            messages(&partition(two, "train -> test test -> train"))
                .iter()
                .any(|m| m.contains("runs both ways"))
        );
        assert!(
            messages(&partition(two, "train -> train"))
                .iter()
                .any(|m| m.contains("every part reads itself"))
        );
        assert!(
            messages(&partition(two, "train -> nope"))
                .iter()
                .any(|m| m.contains("unknown part `nope`"))
        );
        // Closure is checked even where the part count is not yet admitted.
        let three = "a { |k| k.id < 5 } b { |k| k.id < 7 } c { otherwise }";
        let ms = messages(&partition(three, "a -> b b -> c"));
        assert!(ms.iter().any(|m| m.contains("must also state `a -> c`")));
        assert!(
            ms.iter()
                .any(|m| m.contains("3 parts is not yet supported"))
        );
    }

    #[test]
    fn part_names_are_distinct() {
        let ms = messages(&partition(
            "train { |k| k.id < 500 } train { otherwise }",
            "",
        ));
        assert!(ms.iter().any(|m| m.contains("duplicate part `train`")));
    }

    #[test]
    fn a_partition_may_divide_a_view() {
        // The parts of a partition over a view depend on that view, so the
        // view is checked and materialized first, wherever it is written.
        let src = format!(
            "{PATIENTS}
            view adults_feat in by_adult.train {{
              by_adult.train
            }}
            partition by_adult {{
              source {{ adults }}
              parts {{ train {{ |k| k.id < 500 }} test {{ otherwise }} }}
              flow {{ }}
            }}
            view adults {{
              patients |> flat_map |_, r| (.age = r.age)
            }}"
        );
        let program = resolve_program(&src).expect("should resolve");
        let names: Vec<&str> = program.views.iter().map(|v| v.name.as_str()).collect();
        assert_eq!(names, ["adults", "adults_feat"]);
        // The runtime body reads the source through a split.
        assert_eq!(program.views[1].sources, ["adults"]);
    }

    #[test]
    fn a_failed_const_fails_its_view_readers_silently() {
        // The const's own error is the only one: a view reading it, and a
        // view reading that view, are skipped.
        let src = format!(
            "{PATIENTS}
            let cap {{ 1.0 + \"x\" }}
            view capped {{ patients |> flat_map |_, r| (.x = cap) }}
            view again {{ capped }}"
        );
        let ms = messages(&src);
        assert_eq!(ms.len(), 1, "{ms:?}");
    }

    #[test]
    fn a_failed_partition_fails_its_readers_silently() {
        let src = format!(
            "{PATIENTS}
            partition by_patient {{
              source {{ patients }}
              parts {{ train {{ otherwise }} test {{ otherwise }} }}
              flow {{ }}
            }}
            view f {{ by_patient.train }}"
        );
        let ms = messages(&src);
        assert!(ms.iter().all(|m| !m.contains("unknown source")));
    }

    #[test]
    fn a_partition_shares_the_table_namespace() {
        let src = format!(
            "{PATIENTS}
            partition patients {{
              source {{ patients }}
              parts {{ a {{ |k| k.id < 5 }} b {{ otherwise }} }}
              flow {{ }}
            }}"
        );
        assert!(
            messages(&src)
                .iter()
                .any(|m| m.contains("collides with a store or view"))
        );
    }

    #[test]
    fn an_unknown_part_lists_the_parts() {
        let src = format!(
            "{}view f {{ by_patient.validation }}",
            partition(
                "train { |k| k.id < 500 } test { otherwise }",
                "train -> test"
            )
        );
        let ms = messages(&src);
        assert!(
            ms.iter().any(|m| m.contains("no part `validation`")
                && m.contains("`train`")
                && m.contains("`test`")),
            "{ms:?}"
        );
    }

    const COHORT_MEAN: &str = "
        view cohort_mean {
          patients |> demote id
                   |> assume { complete }
                   |> map_bags |k, b| (.mean_age = bag.sum b.age / cast[real] #b)
        }";

    fn two_parts(flow: &str) -> String {
        partition("train { |k| k.id < 500 } test { otherwise }", flow) + COHORT_MEAN
    }

    #[test]
    fn a_view_of_a_part_is_confined_to_it_without_a_require() {
        let src = two_parts("train -> test")
            + "view train_features {
                 by_patient.train |> lookup cohort_mean |k, r| (.cohort = k.cohort)
               }";
        let ms = messages(&src);
        // The hint offers the aligned statistic, which serves every part.
        assert!(
            ms.iter().any(|m| m.contains("rows come from part `train`")
                && m.contains("does not flow into `train`")
                && m.contains("`.id = k.id`")),
            "{ms:?}"
        );
        // The note points at the stage that brought the dependency in.
        assert!(
            ms.iter().any(|m| m.contains("depend on part `test`")),
            "{ms:?}"
        );
    }

    #[test]
    fn a_statistic_demoted_past_the_predicate_still_demands_its_part() {
        // `demote id` loses support at the predicate's field, not the part
        // the rows came from.
        let src = two_parts("train -> test")
            + "view train_mean {
                 by_patient.train |> lookup_total cohort_mean |k, _| (.cohort = k.cohort)
                                  |> demote id
                                  |> assume { complete }
                                  |> map_bags |k, b| (.m = bag.sum b.mean_age)
               }";
        assert!(
            messages(&src)
                .iter()
                .any(|m| m.contains("this view's rows come from part `train`"))
        );
    }

    #[test]
    fn the_flow_decides_the_default_demand() {
        let body = "view train_mean {
                      by_patient.train |> demote id
                                       |> assume { complete }
                                       |> map_bags |k, b| (.m = bag.sum b.age)
                    }
                    view test_features {
                      by_patient.test |> lookup train_mean |k, r| (.cohort = k.cohort)
                    }";
        resolve_program(&(two_parts("train -> test") + body)).expect("train flows into test");
        assert!(
            messages(&(two_parts("") + body))
                .iter()
                .any(|m| m.contains("this view's rows come from part `test`"))
        );
    }

    #[test]
    fn reading_the_source_or_mixing_parts_demands_nothing() {
        let src = two_parts("")
            + "view whole {
                 patients |> lookup cohort_mean |k, r| (.cohort = k.cohort)
               }
               view both {
                 (by_patient.train, by_patient.test) |> union
               }";
        resolve_program(&src).expect("no part to be confined to");
    }

    #[test]
    fn keyless_tables_keep_the_partition_and_completeness_rules() {
        // ADR 0067 decisions 5, 6, and 9.
        let whole_mean = "view whole_mean {
               patients |> demote cohort id
                        |> assume { complete }
                        |> map_bags |_, b| (.mean_age = bag.sum b.age / cast[real] #b)
             }";
        let fleet = "unit Fleet {}
             store settings { unit { Fleet } attr { cap: real } }
             store log { unit { Fleet } attr* { note: text } }";
        assert_rejections(&[
            // A statistic of the whole source reads every part, so a view in
            // a part the others do not flow into cannot look it up.
            (
                &(two_parts("train -> test")
                    + whole_mean
                    + "view train_features in by_patient.train {
                         by_patient.train |> lookup_total whole_mean
                       }"),
                &[
                    "depends on rows of part `test`",
                    "does not flow into `train`",
                ],
            ),
            (
                &format!(
                    "{fleet}
                     view v {{ log |> map_bags |_, b| (.n = #b) }}"
                ),
                &["needs completeness"],
            ),
            (
                &format!(
                    "{PATIENTS}{fleet}
                     view v {{ patients |> lookup settings |k, _| (.id = k.id) }}"
                ),
                &["`settings` has no key"],
            ),
        ]);
    }

    #[test]
    fn the_confinement_hint_offers_a_per_field_statistic_only_when_it_groups() {
        // A predicate over the source's whole key leaves nothing to group:
        // the hint names only the part to compute the statistic from.
        let src = "import bag
             unit Item { id: int }
             store items { unit { Item } attr { x: real } }
             partition by_item {
               source { items }
               parts { fit { |k| k.id < 500 } rest { otherwise } }
               flow { fit -> rest }
             }
             view whole {
               items |> demote id
                     |> assume { complete }
                     |> map_bags |_, b| (.m = bag.sum b.x)
             }
             view features in by_item.fit {
               by_item.fit |> lookup_total whole
             }";
        let ms = messages(src);
        assert!(
            ms.iter()
                .any(|m| m.contains("compute the statistic from `by_item.fit`")),
            "{ms:?}"
        );
        assert!(!ms.iter().any(|m| m.contains("lookup key")), "{ms:?}");
        // A predicate over part of the key groups several rows per value,
        // so the per-field statistic is offered.
        let src = two_parts("train -> test")
            + "view train_features in by_patient.train {
                 by_patient.train |> lookup_total cohort_mean |k, _| (.cohort = k.cohort)
               }";
        let ms = messages(&src);
        assert!(
            ms.iter().any(
                |m| m.contains("compute the statistic from `by_patient.train`")
                    && m.contains("one statistic per `id`")
            ),
            "{ms:?}"
        );
    }

    #[test]
    fn an_in_clause_names_a_part_of_a_partition() {
        let base = two_parts("train -> test");
        let ms = messages(&(base.clone() + "view v in nope.train { by_patient.train }"));
        assert!(ms.iter().any(|m| m.contains("unknown partition `nope`")));
        let ms = messages(&(base.clone() + "view v in patients.train { by_patient.train }"));
        assert!(
            ms.iter()
                .any(|m| m.contains("`patients` is a table, not a partition"))
        );
        let ms = messages(&(base + "view v in by_patient.validation { by_patient.train }"));
        assert!(
            ms.iter()
                .any(|m| m.contains("partition `by_patient` has no part `validation`"))
        );
    }

    #[test]
    fn a_view_in_a_part_has_no_rows_of_another() {
        // Without the `in`, mixed rows name no part and demand nothing.
        let body = "{ (by_patient.train, by_patient.test) |> union }";
        resolve_program(&(two_parts("") + "view v " + body)).expect("no part inferred");
        let ms = messages(&(two_parts("") + "view v in by_patient.train " + body));
        assert!(
            ms.iter()
                .any(|m| m.contains("in part `train`") && m.contains("rows outside it")),
            "{ms:?}"
        );
        let ms = messages(
            &(two_parts("train -> test") + "view v in by_patient.train { by_patient.test }"),
        );
        assert!(
            ms.iter()
                .any(|m| m.contains("its rows come from part `test`"))
        );
    }

    #[test]
    fn assume_confined_takes_only_a_splits_own_pair() {
        // The claim is recorded by position, so a swapped or repeated side
        // would be recorded as the other one, and a test statistic could
        // then enter a view in the training part.
        let split = "let (a, b) = patients |> split |k| k.id < 500; ";
        let view = |pair: &str| {
            two_parts("train -> test")
                + "view v { "
                + split
                + "let (x, _) = "
                + pair
                + " |> assume { confined }; x }"
        };
        resolve_program(&view("(a, b)")).expect("the split's pair, in order");
        for pair in [
            "(b, a)",
            "(a, a)",
            "(by_patient.train, by_patient.test)",
            "(by_patient.test, by_patient.train)",
        ] {
            let ms = messages(&view(pair));
            assert!(
                ms.iter()
                    .any(|m| m.contains("must follow the `split` directly")),
                "{pair}: {ms:?}"
            );
        }
    }
}
