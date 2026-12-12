//! The type level: resolving type expressions, and the dimension aliases
//! they may apply.

use std::collections::HashMap;

use mensura_syntax::{EnumDecl, Ident, Span, TypeExpr, TypeKind, UnitDecl};

use crate::model::{ColumnType, RETIRED_STRING};
use crate::units::Dimension;

use super::naming::{Case, check_case};
use super::{ResolveError, type_name};

/// Collect one dimension alias declaration into the alias namespace
/// (ADR 0026, Decision 8): a lowercase name that does not shadow the
/// built-in type vocabulary, exactly one PascalCase backing parameter, and
/// no duplicates.  The body is validated after pass 1, once every alias is
/// known.
pub(super) fn collect_dim_alias<'a>(
    name: &'a Ident,
    params: &'a [Ident],
    body: &'a TypeExpr,
    aliases: &mut DimAliases<'a>,
    errors: &mut Vec<ResolveError>,
) {
    check_case(
        &name.name,
        name.span,
        Case::Snake,
        "dimension alias",
        errors,
    );
    let builtin = Dimension::base(&name.name).is_some()
        || matches!(
            name.name.as_str(),
            // `string` is retired but stays reserved, so its hint is
            // never shadowed by an alias.
            "text" | "string" | "int" | "real" | "bool" | "date" | "instant" | "datetime"
        );
    if builtin {
        errors.push(ResolveError::new(
            format!(
                "`{}` is a built-in type name and cannot be redeclared",
                name.name
            ),
            name.span,
        ));
        return;
    }
    let [param] = params else {
        errors.push(ResolveError::new(
            "a dimension alias takes exactly one backing parameter",
            name.span,
        ));
        return;
    };
    check_case(
        &param.name,
        param.span,
        Case::Pascal,
        "alias parameter",
        errors,
    );
    // A duplicate alias name is reported by the value-namespace pass (all
    // `let`s and imports share it), so the insert may overwrite silently.
    aliases.insert(
        &name.name,
        DimAliasDef {
            param: &param.name,
            body,
        },
    );
}

/// A collected dimension alias (`let name[T] = <type-level expr>`, ADR 0026
/// Decision 8): its single backing parameter and its unexpanded body.
/// Aliases are transparent, fully applied, and non-recursive; expansion
/// happens in `eval_tl` and a cycle is a diagnostic.
pub(crate) struct DimAliasDef<'a> {
    pub param: &'a str,
    pub body: &'a TypeExpr,
}

pub(crate) type DimAliases<'a> = HashMap<&'a str, DimAliasDef<'a>>;

/// What a type-level expression evaluates to
/// (`docs/language/11-physical-units.md`).
pub(super) enum TlValue {
    /// A plain scalar domain (`text`, `int`, an enum, ...).
    Plain(ColumnType),
    /// A bare dimension: not a column type until applied to a backing.
    Dim(Dimension),
    /// A dimension applied to a backing.
    Applied { dim: Dimension, backing: TlBacking },
}

/// The backing slot of an applied dimension: `real` today, or an alias's
/// backing parameter inside its body.
#[derive(Clone, PartialEq)]
pub(super) enum TlBacking {
    Real,
    Param(String),
}

/// The environment a type-level expression evaluates in.
pub(super) struct TlEnv<'a> {
    pub(super) units: &'a HashMap<&'a str, &'a UnitDecl>,
    pub(super) enums: &'a HashMap<&'a str, &'a EnumDecl>,
    pub(super) aliases: &'a DimAliases<'a>,
    /// Inside an alias body: the backing parameter's name and what it
    /// stands for at this expansion (the actual backing when the alias is
    /// applied, or itself when the declaration is being validated).
    pub(super) param: Option<(&'a str, TlBacking)>,
}

/// Resolve a type expression against the built-in vocabulary only (no
/// units, enums, or aliases in scope): the environment a bundled module's
/// ascriptions see (`crate::modules`).
pub(crate) fn resolve_type_builtin(ty: &TypeExpr) -> Result<ColumnType, ResolveError> {
    resolve_type(ty, &HashMap::new(), &HashMap::new(), &HashMap::new())
}

pub(super) fn resolve_type(
    ty: &TypeExpr,
    units: &HashMap<&str, &UnitDecl>,
    enums: &HashMap<&str, &EnumDecl>,
    aliases: &DimAliases,
) -> Result<ColumnType, ResolveError> {
    // Resolve only the base type here; optionality (`?`) is read from the
    // `TypeExpr` by the caller, which knows the column's role (a key field
    // may not be optional; ADR 0010).
    //
    // Every caller resolves a declared type (a store, registry, or shape
    // field, a const ascription), and none of those holds a failure
    // (ADR 0056 decision 5).
    if let Some(bang) = ty.failing {
        return Err(ResolveError::new(
            "a declared type takes no `!`: a failure lives only inside an \
             expression and is never stored",
            bang,
        ));
    }
    let env = TlEnv {
        units,
        enums,
        aliases,
        param: None,
    };
    let mut stack = Vec::new();
    match eval_tl(ty, &env, &mut stack)? {
        TlValue::Plain(ct) => Ok(ct),
        TlValue::Applied {
            dim,
            backing: TlBacking::Real,
        } => Ok(dim.applied()),
        // Unreachable from a column position (`param` is `None`), kept as a
        // diagnostic rather than a panic.
        TlValue::Applied { .. } => Err(ResolveError::new(
            "an alias parameter cannot appear outside its alias body",
            ty.span(),
        )),
        TlValue::Dim(d) => Err(ResolveError::new(
            format!(
                "a dimension is not a column type by itself: apply it to a backing, `{}`",
                d.type_name()
            ),
            ty.span(),
        )),
    }
}

/// Evaluate a type-level expression to a [`TlValue`], expanding aliases
/// transparently.  `stack` carries the alias-expansion chain for cycle
/// detection.
pub(super) fn eval_tl(
    ty: &TypeExpr,
    env: &TlEnv,
    stack: &mut Vec<String>,
) -> Result<TlValue, ResolveError> {
    match &ty.kind {
        TypeKind::Named(id) => eval_tl_name(id, env),
        TypeKind::Apply { base, backing } => {
            let b = eval_backing(backing, env)?;
            match &base.kind {
                TypeKind::Named(id) => apply_named(id, b, env, stack),
                _ => match eval_tl(base, env, stack)? {
                    TlValue::Dim(d) => Ok(TlValue::Applied { dim: d, backing: b }),
                    TlValue::Applied { .. } => Err(ResolveError::new(
                        "this type is already applied to a backing",
                        base.span(),
                    )),
                    TlValue::Plain(ct) => Err(ResolveError::new(
                        format!("`{}` is not a dimension", type_name(&ct)),
                        base.span(),
                    )),
                },
            }
        }
        TypeKind::Mul(a, b) | TypeKind::Div(a, b) => {
            let mul = matches!(ty.kind, TypeKind::Mul(..));
            let lhs = eval_tl(a, env, stack)?;
            let rhs = eval_tl(b, env, stack)?;
            combine_tl(lhs, rhs, mul, a.span(), b.span())
        }
        TypeKind::Pow(base, n) => match eval_tl(base, env, stack)? {
            TlValue::Dim(d) => Ok(TlValue::Dim(d.pow(*n))),
            TlValue::Applied { dim, backing } => Ok(TlValue::Applied {
                dim: dim.pow(*n),
                backing,
            }),
            TlValue::Plain(ct) => Err(ResolveError::new(
                format!("`{}` is not a dimension", type_name(&ct)),
                base.span(),
            )),
        },
    }
}

/// A lone identifier in type position: a base dimension, an alias (which
/// must be applied), a primitive, an enum, or a unit reference.
fn eval_tl_name(id: &Ident, env: &TlEnv) -> Result<TlValue, ResolveError> {
    let name = id.name.as_str();
    if let Some((p, _)) = &env.param
        && *p == name
    {
        return Err(ResolveError::new(
            format!(
                "`{name}` is this alias's backing parameter: it can appear only inside `[...]`"
            ),
            id.span,
        ));
    }
    if let Some(d) = Dimension::base(name) {
        return Ok(TlValue::Dim(d));
    }
    if env.aliases.contains_key(name) {
        return Err(ResolveError::new(
            format!("dimension alias `{name}` must be applied to a backing: write `{name}[real]`"),
            id.span,
        ));
    }
    match name {
        "text" => Ok(TlValue::Plain(ColumnType::Text)),
        "string" => Err(ResolveError::new(RETIRED_STRING, id.span)),
        "int" => Ok(TlValue::Plain(ColumnType::Int)),
        "real" => Ok(TlValue::Plain(ColumnType::Real)),
        "bool" => Ok(TlValue::Plain(ColumnType::Bool)),
        "date" => Ok(TlValue::Plain(ColumnType::Date)),
        "instant" => Ok(TlValue::Plain(ColumnType::Instant)),
        "datetime" => Ok(TlValue::Plain(ColumnType::DateTime)),
        other if env.enums.contains_key(other) => {
            let e = env.enums[other];
            Ok(TlValue::Plain(ColumnType::Enum {
                name: e.name.name.clone(),
                variants: e.variants.iter().map(|v| v.value.clone()).collect(),
                ordered: e.ordered,
            }))
        }
        // A unit reference is only meaningful as the *whole* type of a key
        // field or store attribute, where `add_column` intercepts it before
        // this evaluator runs (ADR 0032).  Reaching it here means it sits in
        // a type-level expression or an ascription, where it has no meaning.
        other if env.units.contains_key(other) => Err(ResolveError::new(
            format!(
                // ADR 0032.
                "`{other}` is a unit; a unit reference can only be the whole \
                 type of a unit key field or a store attribute"
            ),
            id.span,
        )),
        other => Err(ResolveError::new(
            format!("unknown type `{other}`"),
            id.span,
        )),
    }
}

/// Apply a named base to a backing: `temperature[real]` (a base dimension)
/// or `speed[real]` (an alias, expanded transparently with its parameter
/// bound to the actual backing).
fn apply_named(
    id: &Ident,
    backing: TlBacking,
    env: &TlEnv,
    stack: &mut Vec<String>,
) -> Result<TlValue, ResolveError> {
    let name = id.name.as_str();
    if let Some(d) = Dimension::base(name) {
        return Ok(TlValue::Applied { dim: d, backing });
    }
    if let Some(alias) = env.aliases.get(name) {
        if stack.iter().any(|n| n == name) {
            return Err(ResolveError::new(
                format!("recursive dimension alias `{name}`"),
                id.span,
            ));
        }
        stack.push(name.to_string());
        let inner = TlEnv {
            units: env.units,
            enums: env.enums,
            aliases: env.aliases,
            param: Some((alias.param, backing.clone())),
        };
        let value = eval_tl(alias.body, &inner, stack);
        stack.pop();
        return match value? {
            // A body that never mentions its parameter is a bare dimension;
            // the application supplies the backing.
            TlValue::Dim(d) => Ok(TlValue::Applied { dim: d, backing }),
            applied @ TlValue::Applied { .. } => Ok(applied),
            TlValue::Plain(ct) => Err(ResolveError::new(
                format!(
                    "the body of dimension alias `{name}` is `{}`, not a dimension",
                    type_name(&ct)
                ),
                id.span,
            )),
        };
    }
    Err(ResolveError::new(
        format!("`{name}` is not a dimension, so it cannot take a backing"),
        id.span,
    ))
}

/// The backing slot of a type application: `real`, or the enclosing alias's
/// backing parameter.
fn eval_backing(id: &Ident, env: &TlEnv) -> Result<TlBacking, ResolveError> {
    let name = id.name.as_str();
    if let Some((p, b)) = &env.param
        && *p == name
    {
        return Ok(b.clone());
    }
    match name {
        "real" => Ok(TlBacking::Real),
        "int" => Err(ResolveError::new(
            // ADR 0014.
            "`int` is never dimensioned: the backing of a dimension must be `real`",
            id.span,
        )),
        other => Err(ResolveError::new(
            format!("the backing of a dimension must be `real`, found `{other}`"),
            id.span,
        )),
    }
}

/// Combine two type-level operands under `*` or `/`: dimensions combine
/// with dimensions, applied types with same-backing applied types.
fn combine_tl(
    lhs: TlValue,
    rhs: TlValue,
    mul: bool,
    lspan: Span,
    rspan: Span,
) -> Result<TlValue, ResolveError> {
    let combine = |a: Dimension, b: Dimension| if mul { a * b } else { a / b };
    match (lhs, rhs) {
        (TlValue::Dim(a), TlValue::Dim(b)) => Ok(TlValue::Dim(combine(a, b))),
        (
            TlValue::Applied {
                dim: a,
                backing: ba,
            },
            TlValue::Applied {
                dim: b,
                backing: bb,
            },
        ) => {
            if ba == bb {
                Ok(TlValue::Applied {
                    dim: combine(a, b),
                    backing: ba,
                })
            } else {
                Err(ResolveError::new(
                    "the two sides of a type-level `*`/`/` have different backings",
                    rspan,
                ))
            }
        }
        (TlValue::Plain(ct), _) => Err(ResolveError::new(
            format!("`{}` is not a dimension", type_name(&ct)),
            lspan,
        )),
        (_, TlValue::Plain(ct)) => Err(ResolveError::new(
            format!("`{}` is not a dimension", type_name(&ct)),
            rspan,
        )),
        _ => Err(ResolveError::new(
            "cannot mix an applied type and a bare dimension in one type-level expression",
            rspan,
        )),
    }
}
