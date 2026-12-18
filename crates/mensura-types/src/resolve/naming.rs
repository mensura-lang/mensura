//! What the naming rules guarantee now that casing is a style convention,
//! not a compile error (ADR 0081, `docs/language/05-naming-and-casing.md`):
//! table and column names distinct regardless of case, and type-level names
//! that never shadow a built-in or each other.

use std::collections::HashMap;

use mensura_syntax::{Item, LetKind, Program, Span};

use super::ResolveError;
use crate::units::BASE_DIMENSIONS;

/// The built-in scalar type names a user type may not take.  `string` is
/// retired but stays reserved, so its hint is never shadowed.
const BUILTIN_TYPES: [&str; 8] = [
    "text", "string", "int", "real", "bool", "date", "instant", "datetime",
];

/// True if `name` is a built-in type name or a base dimension.
pub(super) fn is_builtin_type(name: &str) -> bool {
    BUILTIN_TYPES.contains(&name) || BASE_DIMENSIONS.contains(&name)
}

/// The key two names share when they are equal under Unicode default case
/// folding.  The standard library has no fold, so it is composed from the
/// full case mappings, whose Unicode version is the pinned one: lowering
/// first, then upper and lower again, sends every member of a folding class
/// to one string (`ß`, `ẞ`, and `SS` all reach `ss`; `ς` and `Σ` reach
/// `σ`).  The result is renormalized, since case mapping can denormalize.
pub(super) fn fold(name: &str) -> String {
    crate::text::lower(&name.to_lowercase().to_uppercase())
}

/// The names declared so far in one namespace that must be distinct
/// regardless of case, keyed by their folded spelling.
#[derive(Default)]
pub(super) struct Folded<'a> {
    seen: HashMap<String, &'a str>,
}

impl<'a> Folded<'a> {
    /// Record `name`; if an earlier name differs from it only in case,
    /// return that earlier name.  An exact repeat returns `None`: it is a
    /// duplicate, which each namespace reports in its own words.
    pub(super) fn insert(&mut self, name: &'a str) -> Option<&'a str> {
        match self.seen.get(&fold(name)) {
            Some(&earlier) if earlier != name => Some(earlier),
            Some(_) => None,
            None => {
                self.seen.insert(fold(name), name);
                None
            }
        }
    }
}

/// The message for two names of one namespace that differ only in case.
pub(super) fn case_collision(what: &str, name: &str, earlier: &str, why: &str) -> String {
    format!(
        "{what} `{name}` differs from `{earlier}` only in case: {why}, \
         so they must differ in more than case"
    )
}

/// Type-level names do not shadow (ADR 0081 decision 5): a unit, shape,
/// enum, or dimension alias is not named like a built-in type or a base
/// dimension, no two of them share a name across those namespaces, and a
/// `Unit` shape parameter or an alias parameter is not named like a
/// built-in either.  A repeat within one namespace is that namespace's
/// duplicate, reported where it is collected; a dimension alias's own name
/// is checked where it is collected, too.
pub(super) fn check_type_names(program: &Program, errors: &mut Vec<ResolveError>) {
    let mut declared: HashMap<&str, &str> = HashMap::new();
    let builtin = |name: &str, span: Span, errors: &mut Vec<ResolveError>| {
        errors.push(ResolveError::new(
            format!("`{name}` is a built-in type name and cannot be redeclared"),
            span,
        ));
    };
    for item in &program.items {
        let (ident, what) = match item {
            Item::Unit(u) => (&u.name, "unit"),
            Item::Shape(sh) => {
                for p in &sh.params {
                    if p.kind.name == "Unit" && is_builtin_type(&p.name.name) {
                        builtin(&p.name.name, p.name.span, errors);
                    }
                }
                (&sh.name, "shape")
            }
            Item::Enum(e) => (&e.name, "enum"),
            Item::Let(l) => match &l.kind {
                LetKind::DimAlias { params, .. } => {
                    for p in params {
                        if is_builtin_type(&p.name) {
                            builtin(&p.name, p.span, errors);
                        }
                    }
                    (&l.name, "dimension alias")
                }
                LetKind::Value { .. } => continue,
            },
            _ => continue,
        };
        let name = ident.name.as_str();
        if is_builtin_type(name) {
            if what != "dimension alias" {
                builtin(name, ident.span, errors);
            }
            continue;
        }
        match declared.get(name) {
            None => {
                declared.insert(name, what);
            }
            Some(&earlier) if earlier != what => errors.push(ResolveError::new(
                format!(
                    "{what} `{name}` has the name of an earlier {earlier}: units, \
                     shapes, enums, and dimension aliases are all named in type \
                     positions, so they need distinct names"
                ),
                ident.span,
            )),
            Some(_) => {}
        }
    }
}
