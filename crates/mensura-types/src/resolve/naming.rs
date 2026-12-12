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
    /// Terms: `store` names, attributes, and `text`-kind parameters.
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
    // A field is what a file's header feeds, and a header is often not
    // snake_case: the field keeps a snake_case name and the bindings file
    // names its header (`docs/toolkit/08-batch-io.md`).
    let header = match (case, what) {
        (Case::Snake, "attribute") => format!(
            "; if `{name}` is a header in a data file, name the field `{snake}` \
             and bind it to that header in a bindings file, with \
             `{{ header = \"{name}\" }}` on the field under `[load.columns]`, \
             and run with `--load`",
            snake = to_snake_case(name),
        ),
        _ => String::new(),
    };
    errors.push(ResolveError::new(
        format!("{what} `{name}` must be {style}: {hint}{header}"),
        span,
    ));
}

/// A snake_case spelling of `name` for a suggestion: an uppercase letter
/// starts a new word unless it follows another uppercase letter or a `_`.
fn to_snake_case(name: &str) -> String {
    let mut out = String::new();
    let mut prev: Option<char> = None;
    for c in name.chars() {
        if c.is_uppercase() {
            if prev.is_some_and(|p| p != '_' && !p.is_uppercase()) {
                out.push('_');
            }
            out.extend(c.to_lowercase());
        } else {
            out.push(c);
        }
        prev = Some(c);
    }
    out
}
