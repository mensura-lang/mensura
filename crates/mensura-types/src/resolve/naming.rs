//! The naming conventions: which declarations are PascalCase and which
//! snake_case (`docs/language/05-naming-and-casing.md`).

use mensura_syntax::Span;

use super::ResolveError;

/// The casing convention a declared name must follow
/// (`docs/language/05-naming-and-casing.md`).
#[derive(Clone, Copy)]
pub(super) enum Case {
    /// Types: `unit`, `shape`, and `Unit`-kind shape parameters.
    Pascal,
    /// Terms: `store` names, attributes, and `string`-kind parameters.
    Snake,
}

/// True if `name` has at least one character with a case distinction.  A
/// caseless identifier (for example a CJK name such as `温度`) is exempt from
/// the convention, so the check returns early for it.
fn has_cased(name: &str) -> bool {
    name.chars().any(|c| c.is_uppercase() || c.is_lowercase())
}

/// snake_case: no uppercase character (every character is lowercase or
/// caseless), with `_` allowed as a separator.
fn is_snake_case(name: &str) -> bool {
    !name.chars().any(char::is_uppercase)
}

/// PascalCase: the first cased character is uppercase, and there is no `_`.
fn is_pascal_case(name: &str) -> bool {
    if name.contains('_') {
        return false;
    }
    match name.chars().find(|c| c.is_uppercase() || c.is_lowercase()) {
        Some(c) => c.is_uppercase(),
        None => false,
    }
}

/// Check a declared name against the casing convention, recording a
/// diagnostic when it is violated.  Caseless names are exempt.  `what` names
/// the construct for the message (e.g. "store", "unit", "attribute").
pub(super) fn check_case(
    name: &str,
    span: Span,
    case: Case,
    what: &str,
    errors: &mut Vec<ResolveError>,
) {
    if !has_cased(name) {
        return;
    }
    let ok = match case {
        Case::Pascal => is_pascal_case(name),
        Case::Snake => is_snake_case(name),
    };
    if ok {
        return;
    }
    let (style, hint) = match case {
        Case::Pascal => (
            "PascalCase",
            "start with an uppercase letter and use no underscores",
        ),
        Case::Snake => ("snake_case", "use lowercase words separated by `_`"),
    };
    errors.push(ResolveError::new(
        format!("{what} `{name}` must be {style}: {hint}"),
        span,
    ));
}
