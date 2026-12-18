//! Shapes: resolving a shape's structure and checking a store's or a view's
//! conformance with it (`docs/language/03-shapes.md`).

use std::collections::{HashMap, HashSet};

use mensura_syntax::{
    EnumDecl, NameSeg, NameTemplate, ShapeArg, ShapeDecl, ShapeRef, StoreDecl, UnitDecl, ViewDecl,
    is_identifier,
};

use crate::model::{ColumnType, RETIRED_STRING, Schema};
use crate::table::{Cardinality, TableType};

use super::naming::{Folded, case_collision};
use super::stores::{FlatUnits, declared_cardinality};
use super::type_level::{DimAliases, resolve_type};
use super::{Declarations, ResolveError, type_name};

/// Pass 2: resolve each shape's structure, for conformance checks below.
pub(super) fn resolve_shapes<'a>(
    decls: &Declarations<'a>,
    errors: &mut Vec<ResolveError>,
) -> HashMap<&'a str, ResolvedShape> {
    let Declarations {
        units,
        shapes,
        enums,
        dim_aliases,
        ..
    } = decls;
    let mut resolved_shapes: HashMap<&str, ResolvedShape> = HashMap::new();
    for (name, sh) in shapes {
        match resolve_shape(sh, units, enums, dim_aliases) {
            Ok(rs) => {
                resolved_shapes.insert(name, rs);
            }
            Err(mut errs) => errors.append(&mut errs),
        }
    }
    resolved_shapes
}

/// The kind of a shape parameter.  Only these two are supported; numeric and
/// predicate parameters are deferred.
enum ParamKind {
    Unit,
    Text,
}

/// How a shape constrains the unit of a conforming store.
enum ShapeUnit {
    /// No `unit { ... }` clause: any unit conforms.
    Agnostic,
    /// `unit { Person }`: the store must tabulate this concrete unit.
    Concrete(String),
    /// `unit { U }` where `U` is a `Unit` parameter: the store must tabulate
    /// the unit supplied for that parameter at the use site.
    Param(String),
}

/// One resolved shape attribute: its (possibly interpolated) name template
/// and resolved type.
struct ResolvedAttr {
    name: NameTemplate,
    ty: ColumnType,
    /// Value totality demanded of a conforming store's column (ADR 0010).
    optional: bool,
}

/// A shape resolved for conformance: its parameters in order (with kinds),
/// how it constrains the unit, its attributes, and the cardinality it
/// demands of a conforming table (ADR 0022, amending ADR 0012).  Attribute
/// names are kept as templates because they are not concrete until a claim
/// binds the shape's `text` parameters.
pub(super) struct ResolvedShape {
    params: Vec<(String, ParamKind)>,
    unit: ShapeUnit,
    attrs: Vec<ResolvedAttr>,
    /// `Singletons` when the shape has no `attr*` block (the strict reading:
    /// an all-`attr` shape requires a `singletons` target), `Bag` when its
    /// attributes are `attr*`.
    cardinality: Cardinality,
}

fn resolve_shape(
    sh: &ShapeDecl,
    units: &HashMap<&str, &UnitDecl>,
    enums: &HashMap<&str, &EnumDecl>,
    aliases: &DimAliases,
) -> Result<ResolvedShape, Vec<ResolveError>> {
    let mut errors = Vec::new();

    // Parameters.  `Unit` and `text` are supported; numeric/predicate
    // parameter types are deferred.
    let mut params: Vec<(String, ParamKind)> = Vec::new();
    let mut seen_params: HashSet<&str> = HashSet::new();
    for p in &sh.params {
        if !seen_params.insert(p.name.name.as_str()) {
            errors.push(ResolveError::new(
                format!("duplicate parameter `{}`", p.name.name),
                p.name.span,
            ));
        }
        let kind = match p.kind.name.as_str() {
            "Unit" => Some(ParamKind::Unit),
            "text" => Some(ParamKind::Text),
            "string" => {
                errors.push(ResolveError::new(RETIRED_STRING, p.kind.span));
                None
            }
            "int" | "real" | "bool" | "date" | "instant" | "datetime" => {
                errors.push(ResolveError::new(
                    format!(
                        "`{}` parameters are not yet supported; use `Unit` or `text`",
                        p.kind.name
                    ),
                    p.kind.span,
                ));
                None
            }
            other => {
                errors.push(ResolveError::new(
                    format!("unknown parameter kind `{other}`"),
                    p.kind.span,
                ));
                None
            }
        };
        if let Some(k) = kind {
            params.push((p.name.name.clone(), k));
        }
    }

    // Unit clause: optional; if it names a parameter, that must be a `Unit`.
    let unit = match &sh.unit {
        None => ShapeUnit::Agnostic,
        Some(u) => match params.iter().find(|(n, _)| n == &u.name) {
            Some((_, ParamKind::Unit)) => ShapeUnit::Param(u.name.clone()),
            Some((_, ParamKind::Text)) => {
                errors.push(ResolveError::new(
                    format!("`{}` is a `text` parameter, not a unit", u.name),
                    u.span,
                ));
                ShapeUnit::Agnostic
            }
            None if units.contains_key(u.name.as_str()) => ShapeUnit::Concrete(u.name.clone()),
            None => {
                errors.push(ResolveError::new(
                    format!("unknown unit `{}`", u.name),
                    u.span,
                ));
                ShapeUnit::Agnostic
            }
        },
    };

    // The `text` parameters, for validating template interpolation.
    let str_params: HashSet<&str> = params
        .iter()
        .filter(|(_, k)| matches!(k, ParamKind::Text))
        .map(|(n, _)| n.as_str())
        .collect();

    // The cardinality the shape demands of a conforming table (ADR 0022):
    // computed from its `attr` / `attr*` blocks exactly as for a store.
    let cardinality = declared_cardinality(&sh.attrs, "shape", &mut errors);

    // Attributes.  A name may interpolate `text` parameters; its type must
    // be a primitive or enum (compound types stay deferred via `resolve_type`).
    let mut attrs = Vec::new();
    // A shape describes a table's columns, so its literal attribute names
    // are distinct regardless of case as a store's are (ADR 0081).
    let mut seen_literals: HashSet<&str> = HashSet::new();
    let mut folded = Folded::default();
    for a in &sh.attrs {
        let f = &a.field;
        for seg in &f.name.segments {
            let NameSeg::Param(p) = seg else { continue };
            if !str_params.contains(p.name.as_str()) {
                errors.push(ResolveError::new(
                    format!("`{}` is not a `text` parameter of this shape", p.name),
                    p.span,
                ));
            }
        }
        // A literal attribute name is checked here; an interpolated one is
        // checked on the conforming store's resolved column instead.
        if let Some(lit) = f.name.as_literal() {
            if !seen_literals.insert(lit) {
                errors.push(ResolveError::new(
                    format!("duplicate attribute `{lit}`"),
                    f.name.span,
                ));
            } else if let Some(earlier) = folded.insert(lit) {
                errors.push(ResolveError::new(
                    case_collision(
                        "attribute",
                        lit,
                        earlier,
                        "a conforming table's columns do not tell case apart",
                    ),
                    f.name.span,
                ));
            }
        }
        // A unit-reference attribute is legal in a store (where a `domain`
        // block resolves it), but a shape has no `domain` block, so its
        // conformance semantics are unsettled (ADR 0032, deferred).
        if let Some(id) = f.ty.named()
            && units.contains_key(id.name.as_str())
        {
            errors.push(ResolveError::new(
                format!(
                    "a unit-reference attribute in a shape is not yet supported \
                     (references unit `{}`)",
                    id.name
                ),
                f.ty.span(),
            ));
            continue;
        }
        match resolve_type(&f.ty, units, enums, aliases) {
            Ok(ty) => attrs.push(ResolvedAttr {
                name: f.name.clone(),
                ty,
                optional: f.ty.is_optional(),
            }),
            Err(e) => errors.push(e),
        }
    }

    if errors.is_empty() {
        Ok(ResolvedShape {
            params,
            unit,
            attrs,
            cardinality,
        })
    } else {
        Err(errors)
    }
}

/// Check every shape a store claims with its `:` clause.  Arguments are bound
/// to parameters by position (a unit name to a `Unit` parameter, a string to
/// a `text` parameter), `text` bindings are interpolated into attribute
/// names, and the store must tabulate the required unit (if any) and carry
/// every attribute with the same name and type.  Each failure is a
/// separate diagnostic pointing at the claim.
pub(super) fn check_conformance(
    s: &StoreDecl,
    schema: &Schema,
    shapes: &HashMap<&str, &ShapeDecl>,
    resolved: &HashMap<&str, ResolvedShape>,
    units: &HashMap<&str, &UnitDecl>,
    errors: &mut Vec<ResolveError>,
) {
    for claim in &s.conforms {
        let name = claim.name.name.as_str();
        let Some(shape) = resolved.get(name) else {
            // A claimed shape that exists but failed to resolve already
            // reported its own errors; only an entirely unknown name is new.
            if !shapes.contains_key(name) {
                errors.push(ResolveError::new(
                    format!("unknown shape `{name}`"),
                    claim.span,
                ));
            }
            continue;
        };

        let subject = format!("store `{}`", s.name.name);
        let Some((unit_bind, str_bind)) = bind_shape_args(&subject, shape, claim, units, errors)
        else {
            continue;
        };

        // Unit check, unless the shape is unit-agnostic.  `required` is set
        // only when the shape pins a unit and the store disagrees.
        let required = match &shape.unit {
            ShapeUnit::Agnostic => None,
            ShapeUnit::Concrete(u) => Some(u.as_str()),
            ShapeUnit::Param(p) => Some(unit_bind[p.as_str()]),
        }
        .filter(|req| schema.unit != *req);
        if let Some(req) = required {
            errors.push(ResolveError::new(
                format!(
                    "store `{}` claims `{}`, which tabulates `{}`, but the store tabulates `{}`",
                    s.name.name,
                    shape_ref_label(claim),
                    req,
                    schema.unit
                ),
                claim.span,
            ));
            continue;
        }

        // Cardinality (ADR 0022, amending ADR 0012): a shape with no `attr*`
        // requires a `singletons` target; `attr*` attributes require the
        // columns be bag-valued, which in the uniform-store scope means a
        // `bag` store.
        if schema.cardinality != shape.cardinality {
            errors.push(ResolveError::new(
                format!(
                    "store `{}` claims `{}`, which requires a `{}` tabulation \
                     ({}), but the store is `{}`",
                    s.name.name,
                    shape_ref_label(claim),
                    cardinality_word(shape.cardinality),
                    attr_block_word(shape.cardinality),
                    cardinality_word(schema.cardinality)
                ),
                claim.span,
            ));
            continue;
        }

        for attr in &shape.attrs {
            let want = render_template(&attr.name, &str_bind);
            if !is_identifier(&want) {
                errors.push(ResolveError::new(
                    format!(
                        "store `{}` claims `{}`: interpolated attribute name `{}` is not a valid identifier",
                        s.name.name,
                        shape_ref_label(claim),
                        want
                    ),
                    claim.span,
                ));
                continue;
            }
            match schema.columns.iter().find(|c| c.name == want) {
                None => errors.push(ResolveError::new(
                    format!(
                        "store `{}` claims `{}` but is missing attribute `{}`",
                        s.name.name,
                        shape_ref_label(claim),
                        want
                    ),
                    claim.span,
                )),
                Some(have) if have.ty != attr.ty => errors.push(ResolveError::new(
                    format!(
                        "store `{}` claims `{}`: attribute `{}` has type `{}` in the shape but `{}` in the store",
                        s.name.name,
                        shape_ref_label(claim),
                        want,
                        type_name(&attr.ty),
                        type_name(&have.ty)
                    ),
                    claim.span,
                )),
                Some(have) if have.optional != attr.optional => errors.push(ResolveError::new(
                    format!(
                        "store `{}` claims `{}`: attribute `{}` is `{}` in the shape but `{}` in the store",
                        s.name.name,
                        shape_ref_label(claim),
                        want,
                        totality_word(attr.optional),
                        totality_word(have.optional)
                    ),
                    claim.span,
                )),
                Some(_) => {}
            }
        }
    }
}

/// Positional argument bindings for a shape claim: the `Unit`-parameter map and
/// the `text`-parameter map, each from parameter name to the bound value.
type ShapeBindings<'a> = (HashMap<&'a str, &'a str>, HashMap<&'a str, &'a str>);

/// Bind a conformance claim's arguments to a shape's parameters by position,
/// checking arity and each argument's kind.  Shared by store and view
/// conformance.  `subject` names the claiming construct for the arity
/// diagnostic (for example ``store `persons` `` or ``view `machine_temp` ``).
/// Returns the unit and `text` bindings, or `None` if any check failed (each
/// failure is recorded on `errors`).
fn bind_shape_args<'a>(
    subject: &str,
    shape: &'a ResolvedShape,
    claim: &'a ShapeRef,
    units: &HashMap<&str, &UnitDecl>,
    errors: &mut Vec<ResolveError>,
) -> Option<ShapeBindings<'a>> {
    if claim.args.len() != shape.params.len() {
        errors.push(ResolveError::new(
            format!(
                "{subject} claims `{}` with {} argument(s), but the shape declares {}",
                shape_ref_label(claim),
                claim.args.len(),
                shape.params.len()
            ),
            claim.span,
        ));
        return None;
    }

    // Bind arguments to parameters by position, checking each kind.
    let mut unit_bind: HashMap<&str, &str> = HashMap::new();
    let mut str_bind: HashMap<&str, &str> = HashMap::new();
    let mut args_ok = true;
    for ((pname, pkind), arg) in shape.params.iter().zip(&claim.args) {
        match (pkind, arg) {
            (ParamKind::Unit, ShapeArg::Unit(id)) => {
                if !units.contains_key(id.name.as_str()) {
                    errors.push(ResolveError::new(
                        format!("unknown unit `{}`", id.name),
                        id.span,
                    ));
                    args_ok = false;
                }
                unit_bind.insert(pname.as_str(), id.name.as_str());
            }
            (ParamKind::Text, ShapeArg::Str(lit)) => {
                str_bind.insert(pname.as_str(), lit.value.as_str());
            }
            (ParamKind::Unit, ShapeArg::Str(_)) => {
                errors.push(ResolveError::new(
                    format!("parameter `{pname}` expects a unit name, but a string was given"),
                    arg.span(),
                ));
                args_ok = false;
            }
            (ParamKind::Text, ShapeArg::Unit(id)) => {
                errors.push(ResolveError::new(
                    format!(
                        "parameter `{pname}` expects a string, but `{}` was given",
                        id.name
                    ),
                    arg.span(),
                ));
                args_ok = false;
            }
        }
    }
    if args_ok {
        Some((unit_bind, str_bind))
    } else {
        None
    }
}

/// Check every shape a view claims with its `:` clause against the view's
/// computed output (`docs/language/10-views.md`, "Constraining a view with a
/// shape").  Unlike a store, a view has no declared unit, so the structural
/// check is content-based:
///
/// - a unit-fixing shape requires the output's key to be exactly the unit's
///   key fields, by name and type;
/// - each shape attribute must appear among the output columns, key or
///   non-key, with a matching type and totality;
/// - the shape's cardinality (its `attr` / `attr*` blocks, ADR 0022 amending
///   ADR 0012) must match the output's computed cardinality: an all-`attr`
///   shape requires `singletons`, an `attr*` shape requires `bag`.
#[allow(clippy::too_many_arguments)]
pub(super) fn check_view_conformance(
    view: &ViewDecl,
    output: &TableType,
    shapes: &HashMap<&str, &ShapeDecl>,
    resolved: &HashMap<&str, ResolvedShape>,
    units: &HashMap<&str, &UnitDecl>,
    enums: &HashMap<&str, &EnumDecl>,
    aliases: &DimAliases,
    flat_units: &FlatUnits,
    errors: &mut Vec<ResolveError>,
) {
    for claim in &view.conforms {
        let name = claim.name.name.as_str();
        let Some(shape) = resolved.get(name) else {
            // As for stores: a shape that resolved with errors already reported
            // them; only an entirely unknown name is new here.
            if !shapes.contains_key(name) {
                errors.push(ResolveError::new(
                    format!("unknown shape `{name}`"),
                    claim.span,
                ));
            }
            continue;
        };

        let subject = format!("view `{}`", view.name.name);
        let Some((unit_bind, str_bind)) = bind_shape_args(&subject, shape, claim, units, errors)
        else {
            continue;
        };

        // A unit-fixing shape constrains the output's key structurally: a
        // view carries no declared unit, so conformance is that the output's
        // key columns are exactly the unit's key fields (10-views.md, "The
        // unit clause").
        let required_unit = match &shape.unit {
            ShapeUnit::Agnostic => None,
            ShapeUnit::Concrete(u) => Some(u.as_str()),
            ShapeUnit::Param(p) => Some(unit_bind[p.as_str()]),
        };
        if let Some(uname) = required_unit
            && units.contains_key(uname)
        {
            let expected = unit_key_columns(uname, flat_units, units, enums, aliases);
            let actual: Vec<(String, ColumnType)> = output
                .content
                .key
                .iter()
                .map(|c| (c.name.clone(), c.domain.clone()))
                .collect();
            if !same_columns(&expected, &actual) {
                errors.push(ResolveError::new(
                    format!(
                        "view `{}` claims `{}`, which tabulates `{}`, but its key is {} rather than {}",
                        view.name.name,
                        shape_ref_label(claim),
                        uname,
                        render_columns(&actual),
                        render_columns(&expected)
                    ),
                    claim.span,
                ));
                continue;
            }
        }

        // Cardinality (ADR 0022, amending ADR 0012): the shape's `attr` /
        // `attr*` blocks constrain the output's computed cardinality.
        if output.qualifiers.cardinality != shape.cardinality {
            errors.push(ResolveError::new(
                format!(
                    "view `{}` claims `{}`, which requires a `{}` table ({}), \
                     but the view's output is `{}`",
                    view.name.name,
                    shape_ref_label(claim),
                    cardinality_word(shape.cardinality),
                    attr_block_word(shape.cardinality),
                    cardinality_word(output.qualifiers.cardinality)
                ),
                claim.span,
            ));
            continue;
        }

        // Content attributes: each must appear somewhere in the output (key
        // or non-key), with a matching type and totality.
        for attr in &shape.attrs {
            let want = render_template(&attr.name, &str_bind);
            if !is_identifier(&want) {
                errors.push(ResolveError::new(
                    format!(
                        "view `{}` claims `{}`: interpolated attribute name `{}` is not a valid identifier",
                        view.name.name,
                        shape_ref_label(claim),
                        want
                    ),
                    claim.span,
                ));
                continue;
            }
            let found = output
                .content
                .key
                .iter()
                .chain(output.content.columns.iter())
                .find(|c| c.name == want);
            match found {
                None => errors.push(ResolveError::new(
                    format!(
                        "view `{}` claims `{}` but is missing attribute `{}`",
                        view.name.name,
                        shape_ref_label(claim),
                        want
                    ),
                    claim.span,
                )),
                Some(have) if have.domain != attr.ty => errors.push(ResolveError::new(
                    format!(
                        "view `{}` claims `{}`: attribute `{}` has type `{}` in the shape but `{}` in the view",
                        view.name.name,
                        shape_ref_label(claim),
                        want,
                        type_name(&attr.ty),
                        type_name(&have.domain)
                    ),
                    claim.span,
                )),
                Some(_) if output.qualifiers.totality.is_optional(&want) != attr.optional => errors
                    .push(ResolveError::new(
                        format!(
                            "view `{}` claims `{}`: attribute `{}` is `{}` in the shape but `{}` in the view",
                            view.name.name,
                            shape_ref_label(claim),
                            want,
                            totality_word(attr.optional),
                            totality_word(output.qualifiers.totality.is_optional(&want))
                        ),
                        claim.span,
                    )),
                Some(_) => {}
            }
        }
    }
}

/// A unit's key as flattened `(name, type)` pairs (ADR 0032), for structural
/// conformance of a view claiming a unit-fixing shape.  Leaves whose type
/// fails to resolve are skipped: such a unit cannot back a store either, and
/// its error surfaces where it is used.
fn unit_key_columns(
    unit_name: &str,
    flat_units: &FlatUnits,
    units: &HashMap<&str, &UnitDecl>,
    enums: &HashMap<&str, &EnumDecl>,
    aliases: &DimAliases,
) -> Vec<(String, ColumnType)> {
    let Some(Some(leaves)) = flat_units.get(unit_name) else {
        return Vec::new();
    };
    leaves
        .iter()
        .filter_map(|l| {
            let ty = resolve_type(&l.field.ty, units, enums, aliases).ok()?;
            Some((l.path.clone(), ty))
        })
        .collect()
}

/// Two column lists match iff they carry the same names, each with the same
/// type.  Order is not significant: a view's key is a set of key columns, and
/// pipeline stages may present them in any order.
fn same_columns(a: &[(String, ColumnType)], b: &[(String, ColumnType)]) -> bool {
    a.len() == b.len()
        && a.iter()
            .all(|(name, ty)| b.iter().any(|(bn, bt)| bn == name && bt == ty))
}

/// Render a column list as ``a: int, b: text`` for diagnostics.
fn render_columns(cols: &[(String, ColumnType)]) -> String {
    if cols.is_empty() {
        return "empty".into();
    }
    cols.iter()
        .map(|(name, ty)| format!("`{name}: {}`", type_name(ty)))
        .collect::<Vec<_>>()
        .join(", ")
}

/// Concatenate a name template, substituting each `text` parameter with its
/// bound argument.  The bindings are complete by the time this runs (arity and
/// declaration validation guarantee every parameter is a bound `text`).
fn render_template(name: &NameTemplate, str_bind: &HashMap<&str, &str>) -> String {
    let mut out = String::new();
    for seg in &name.segments {
        match seg {
            NameSeg::Lit(s) => out.push_str(s),
            NameSeg::Param(p) => out.push_str(str_bind.get(p.name.as_str()).copied().unwrap_or("")),
        }
    }
    // A concatenation of NFC strings need not be NFC.
    mensura_syntax::unicode::to_nfc(&out)
}

/// Render a conformance claim for diagnostics: `Tabular[Person]`,
/// `Ageable["birthdate"]`, or, with no arguments, just `PersonRecord`.
fn shape_ref_label(r: &ShapeRef) -> String {
    if r.args.is_empty() {
        r.name.name.clone()
    } else {
        let args = r
            .args
            .iter()
            .map(|a| match a {
                ShapeArg::Unit(id) => id.name.clone(),
                ShapeArg::Str(s) => format!("\"{}\"", s.value),
            })
            .collect::<Vec<_>>()
            .join(", ");
        format!("{}[{}]", r.name.name, args)
    }
}

/// The total/optional axis as a word for diagnostics (ADR 0010).
fn totality_word(optional: bool) -> &'static str {
    if optional { "optional" } else { "total" }
}

/// The cardinality axis as a word for diagnostics (ADR 0022).
fn cardinality_word(c: Cardinality) -> &'static str {
    match c {
        Cardinality::Singletons => "singletons",
        Cardinality::Bag => "bag",
    }
}

/// The attribute-block spelling that declares a cardinality, for diagnostics
/// (ADR 0022).
fn attr_block_word(c: Cardinality) -> &'static str {
    match c {
        Cardinality::Singletons => "its attributes are `attr`",
        Cardinality::Bag => "its attributes are `attr*`",
    }
}
