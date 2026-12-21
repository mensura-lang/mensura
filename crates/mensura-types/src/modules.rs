//! Bundled module resolution (`docs/language/12-modules-and-imports.md`,
//! ADR 0027, ADR 0075).
//!
//! A bare `import name` resolves against the modules that ship with the
//! toolchain, and only those (ADR 0027, Decision 6): no manifest, no
//! filesystem, no network.  A module is ordinary Mensura source embedded
//! at compile time, restricted to `let`, `export`, and `import` items; it
//! resolves to a [`ModuleEnv`] of evaluated const bindings, memoized for
//! the process (the environment depends only on the intrinsics and the
//! module's own imports, never on the importer).
//!
//! A module's bindings are defined in the module's own scope
//! ([`ModuleScope`]): its siblings, its imports, its own primitives, and
//! the intrinsics.  A closure carries that scope, so its body is typed,
//! evaluated, and inlined there, and the caller's names never capture it
//! (ADR 0075 decisions 1 and 2).
//!
//! Spans carry no file identity yet, so a diagnostic from inside a bundled
//! module is reported as a message prefixed with the module name; the
//! importer attaches it to the `import` item's span.  Bundled modules are
//! compiled in this repository's CI, so such an error is effectively
//! internal.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::{Arc, OnceLock};

use mensura_syntax::{Exported, Item, LetDecl, LetKind, parse, tokenize_bundled};

use crate::consts::{ConstDecl, ConstValue, eval_const_bindings};
use crate::expr_check::{Ambient, Builtin, Ty};
use crate::model::ColumnType;
use crate::resolve::ResolveError;
use crate::units::Dimension;

/// A resolved module: its exported const bindings, and the names of its
/// private ones.  (Type-level exports, i.e. dimension aliases, wait for
/// module-qualified names in type position; see
/// `12-modules-and-imports.md`, "Deferred".)
#[derive(Debug)]
pub struct ModuleEnv {
    /// What an importer sees: the `export`ed bindings and re-exports.
    pub values: BTreeMap<String, ConstValue>,
    /// The bindings the module keeps to itself, named only so that
    /// `stats.n` can say it is not exported.
    pub private: BTreeSet<String>,
}

impl ModuleEnv {
    /// The module as a value in an importer's ambient: a record of its
    /// exported members, so `si.km` types through ordinary member access.
    pub(crate) fn record(&self) -> Ty {
        Ty::Record(
            self.values
                .iter()
                .filter_map(|(n, v)| Some((n.clone(), v.ty()?.from_module())))
                .collect(),
        )
    }

    /// Why `module.member` does not resolve: a private binding says so
    /// (ADR 0075 decision 3), and a suggestion draws on the exports only:
    /// one close spelling, else the nearest few.
    pub(crate) fn missing_member(&self, module: &str, member: &str) -> String {
        if self.private.contains(member) {
            return format!("`{member}` is not exported by `{module}`");
        }
        let exports = self.values.keys().cloned();
        let hint = match crate::suggest::did_you_mean(member, exports.clone()) {
            Some(c) => format!("; did you mean `{c}`?"),
            None => {
                let near = crate::suggest::nearest(member, exports, 3);
                if near.is_empty() {
                    String::new()
                } else {
                    let list: Vec<String> = near.iter().map(|c| format!("`{c}`")).collect();
                    format!("; its nearest members are {}", list.join(", "))
                }
            }
        };
        format!("module `{module}` has no member `{member}`{hint}")
    }
}

/// The scope a module's bindings are defined in (ADR 0075 decision 1).
/// Its siblings are not here: a closure captures the ones it names, by
/// value, when it is made, since the bindings form a DAG.
pub struct ModuleScope {
    pub name: String,
    /// The modules this one imports, never re-exported.
    pub imports: BTreeMap<String, &'static ModuleEnv>,
    /// What a body types against before its captures: the intrinsics, the
    /// module's own primitives, and its imports as records.
    pub ambient: Ambient,
}

// Scopes are compared and printed by name: one per module, and a closure
// that prints its scope's ambient would print every builtin.
impl PartialEq for ModuleScope {
    fn eq(&self, other: &ModuleScope) -> bool {
        self.name == other.name
    }
}

impl std::fmt::Debug for ModuleScope {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "ModuleScope({})", self.name)
    }
}

// A bundled module is reached as `&'static` through a `OnceLock`, which is
// only `Sync` if its contents are.  `ConstValue::Closure` holds an `Arc`
// (never `Rc`) exactly so this holds; the assertion keeps it from
// regressing silently (ADR 0030).
const _: () = {
    const fn assert_sync<T: Sync>() {}
    assert_sync::<ModuleEnv>()
};

/// The `si` standard library (ADR 0028), embedded at compile time.  The
/// oracle test in `stdlib_si` pins each binding's resolved dimension and
/// magnitude.
const SI_SOURCE: &str = include_str!("../stdlib/si.mensura");

/// The `bag` standard library (ADR 0031, Decision 8): the fold-derived
/// reductions, each a partial application of `fold` at one row of the closed
/// combiner table.  The oracle test in `bag_matches_its_oracle` pins each
/// binding's combiner.
const BAG_SOURCE: &str = include_str!("../stdlib/bag.mensura");

/// The `series` standard library (ADR 0031, Decision 8): the scan-derived
/// window operations, each a partial application of `scan` or `prescan` at one
/// row of the closed combiner table.  Gated by ADR 0029's Stage 2, proved in
/// `formal/Mensura/Arranged.lean`.  The oracle test in
/// `series_matches_its_oracle` pins each binding's primitive and combiner.
const SERIES_SOURCE: &str = include_str!("../stdlib/series.mensura");

/// The `stats` standard library: the descriptive statistics (mean,
/// variance, standard deviation, correlation, the moment ratios, order
/// statistics), each a definition over several `fold`s rather than one.
/// The oracle test in `stats_matches_its_oracle` pins each binding's name.
const STATS_SOURCE: &str = include_str!("../stdlib/stats.mensura");

/// The `math` standard library (ADR 0061): the scalar functions on numbers.
/// Its six primitives are named only here (ADR 0075 decision 4).  The
/// oracle test in `math_matches_its_oracle` pins each binding's name and
/// arity.
const MATH_SOURCE: &str = include_str!("../stdlib/math.mensura");

/// The `calendar` standard library (ADR 0061): functions on civil dates.
/// The oracle test in `calendar_matches_its_oracle` pins each binding.
const CALENDAR_SOURCE: &str = include_str!("../stdlib/calendar.mensura");

/// The `unicode` standard library (ADR 0061): functions on text.  The
/// oracle test in `unicode_matches_its_oracle` pins each binding.
const UNICODE_SOURCE: &str = include_str!("../stdlib/unicode.mensura");

/// Every bundled module, for the "unknown module" diagnostic.  Kept beside
/// [`bundled`] so a new module cannot be added without appearing in the
/// suggestion.
pub(crate) const BUNDLED_MODULES: [&str; 7] = [
    "si", "bag", "series", "stats", "math", "calendar", "unicode",
];

/// The bundled modules that export `name`, for the hint on an unqualified
/// use (`abs` for `math.abs`).
pub(crate) fn exporting(name: &str) -> Vec<&'static str> {
    BUNDLED_MODULES
        .iter()
        .copied()
        .filter(|m| matches!(bundled(m), Some(Ok(env)) if env.values.contains_key(name)))
        .collect()
}

/// The hint for an unqualified name a bundled module exports: write it
/// qualified, after an `import` when `imported` says the module is not in
/// scope.
pub(crate) fn member_hint(name: &str, imported: &dyn Fn(&str) -> bool) -> String {
    let forms: Vec<String> = exporting(name)
        .into_iter()
        .map(|m| {
            if imported(m) {
                format!("`{m}.{name}`")
            } else {
                format!("`{m}.{name}` after `import {m}`")
            }
        })
        .collect();
    if forms.is_empty() {
        String::new()
    } else {
        format!("; did you mean {}?", forms.join(" or "))
    }
}

/// A bundled module's source.
fn source(name: &str) -> Option<&'static str> {
    Some(match name {
        "si" => SI_SOURCE,
        "bag" => BAG_SOURCE,
        "series" => SERIES_SOURCE,
        "stats" => STATS_SOURCE,
        "math" => MATH_SOURCE,
        "calendar" => CALENDAR_SOURCE,
        "unicode" => UNICODE_SOURCE,
        _ => return None,
    })
}

/// Resolve a bundled module by name, memoized.  `None` means no bundled
/// module has that name (the importer's "unknown module" case); `Err` is
/// the module's own diagnostics, already prefixed with its name.
pub(crate) fn bundled(name: &str) -> Option<&'static Result<ModuleEnv, Vec<String>>> {
    type Slot = OnceLock<Result<ModuleEnv, Vec<String>>>;
    static SLOTS: [Slot; 7] = [const { OnceLock::new() }; 7];
    let i = BUNDLED_MODULES.iter().position(|m| *m == name)?;
    let src = source(name)?;
    Some(SLOTS[i].get_or_init(|| load(name, src)))
}

/// A bundled module's binding as written: its definition, from `let` to
/// the closing brace, and the first sentence of the comment just above it,
/// if there is one.  `None` when the module has no such `let`.
pub(crate) fn member_source(module: &str, name: &str) -> Option<(String, Option<String>)> {
    let lines: Vec<&str> = source(module)?.lines().collect();
    let names = |l: &str| {
        let l = l.trim_start();
        let l = l.strip_prefix("export ").unwrap_or(l);
        l.strip_prefix("let ")
            .and_then(|rest| rest.trim_start().strip_prefix(name))
            .is_some_and(|rest| !rest.starts_with(|c: char| c.is_alphanumeric() || c == '_'))
    };
    let start = lines.iter().position(|l| names(l))?;
    let mut depth = 0i32;
    let mut definition = Vec::new();
    for line in &lines[start..] {
        definition.push(line.trim());
        depth += line.matches('{').count() as i32 - line.matches('}').count() as i32;
        if depth <= 0 {
            break;
        }
    }
    let comment: Vec<&str> = lines[..start]
        .iter()
        .rev()
        .map_while(|l| l.trim().strip_prefix("//"))
        .collect();
    let comment = comment
        .iter()
        .rev()
        .map(|l| l.trim())
        .collect::<Vec<_>>()
        .join(" ");
    let first = match comment.find(". ") {
        Some(i) => &comment[..=i],
        None => comment.as_str(),
    };
    // A sentence citing a design record is for maintainers.
    let doc = (!first.is_empty() && !first.contains("ADR")).then(|| first.to_string());
    Some((definition.join("\n"), doc))
}

/// The modules a source imports, read without resolving anything.
fn imports_of(src: &str) -> Vec<String> {
    let Ok(tokens) = tokenize_bundled(src) else {
        return Vec::new();
    };
    let Ok(program) = parse(&tokens) else {
        return Vec::new();
    };
    program
        .items
        .iter()
        .filter_map(|item| match item {
            Item::Import(i) => Some(i.name.name.clone()),
            _ => None,
        })
        .collect()
}

/// An import cycle through `start`, as the path that closes it
/// (`a -> b -> a`), or `None`.  Checked before a module loads its imports,
/// so a cycle is a diagnostic rather than a re-entrant load.
fn cycle_through(start: &str, edges: &dyn Fn(&str) -> Vec<String>) -> Option<Vec<String>> {
    fn walk(
        at: &str,
        start: &str,
        edges: &dyn Fn(&str) -> Vec<String>,
        path: &mut Vec<String>,
        seen: &mut BTreeSet<String>,
    ) -> bool {
        for next in edges(at) {
            if next == start {
                path.push(next);
                return true;
            }
            if seen.insert(next.clone()) {
                path.push(next.clone());
                if walk(&next, start, edges, path, seen) {
                    return true;
                }
                path.pop();
            }
        }
        false
    }
    let mut path = vec![start.to_string()];
    let mut seen = BTreeSet::new();
    walk(start, start, edges, &mut path, &mut seen).then_some(path)
}

/// Compile one bundled module's source into its environment.
fn load(name: &str, src: &str) -> Result<ModuleEnv, Vec<String>> {
    let prefixed = |msg: &str| format!("in module `{name}`: {msg}");
    // A bundled source alone may spell a reserved `__` name: the
    // primitives it wraps (ADR 0075 decision 4).
    let tokens = tokenize_bundled(src).map_err(|e| vec![prefixed(&e.message)])?;
    let program = parse(&tokens).map_err(|e| vec![prefixed(&e.message)])?;
    let edges = |m: &str| source(m).map(imports_of).unwrap_or_default();
    if let Some(cycle) = cycle_through(name, &edges) {
        return Err(vec![prefixed(&format!(
            "import cycle: `{}`",
            cycle.join("` -> `")
        ))]);
    }

    let mut lets: Vec<(&LetDecl, bool)> = Vec::new();
    let mut reexports = Vec::new();
    let mut imports: BTreeMap<String, &'static ModuleEnv> = BTreeMap::new();
    let mut errors = Vec::new();
    for item in &program.items {
        match item {
            Item::Let(l) => lets.push((l, false)),
            Item::Export(e) => match &e.exported {
                Exported::Let(l) => lets.push((l, true)),
                Exported::Name(n) => reexports.push(n),
            },
            // An import is resolved in the module's own environment and
            // never re-exported (ADR 0075 decision 5).
            Item::Import(i) => match bundled(&i.name.name) {
                None => errors.push(prefixed(&format!("unknown module `{}`", i.name.name))),
                Some(Err(messages)) => errors.extend(messages.iter().cloned()),
                Some(Ok(env)) => {
                    imports.insert(i.name.name.clone(), env);
                }
            },
            _ => errors.push(prefixed(
                "a module exports only `let` bindings; it cannot declare stores, views, \
                 units, shapes, or enums",
            )),
        }
    }
    let mut decls = Vec::new();
    let mut exported = BTreeSet::new();
    for (l, export) in lets {
        let LetKind::Value { ty, value } = &l.kind else {
            errors.push(prefixed(
                "module type-level exports (dimension aliases) are not yet supported",
            ));
            continue;
        };
        for (message, _) in crate::blocks::binding_errors(value, crate::blocks::Item::Const) {
            errors.push(prefixed(&message));
        }
        if export {
            exported.insert(l.name.name.clone());
        }
        decls.push(ConstDecl {
            name: &l.name,
            ty: ty.as_ref(),
            value,
        });
    }
    // A module's names are a disjoint union, as a program's are
    // (ADR 0027 decision 3).  A member may reuse a base unit's name, read
    // qualified (`calendar.second`, ADR 0073).
    let mut seen = BTreeSet::new();
    for n in decls
        .iter()
        .map(|d| d.name.name.as_str())
        .chain(imports.keys().map(String::as_str))
    {
        if !seen.insert(n) || Builtin::from_name(n).is_some() {
            errors.push(prefixed(&format!(
                "`{n}` is declared twice or collides with a built-in"
            )));
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    let scope = Arc::new(ModuleScope {
        name: name.to_string(),
        ambient: module_ambient(name, &imports),
        imports,
    });
    // No units, enums, or aliases exist inside a module, so an ascription
    // resolves against the built-in vocabulary only.
    let no_names = |ty: &mensura_syntax::TypeExpr| -> Result<ColumnType, ResolveError> {
        crate::resolve::resolve_type_builtin(ty)
    };
    let (mut all, errs) =
        eval_const_bindings(&decls, &scope.imports, &no_names, Some(scope.clone()));
    if !errs.is_empty() {
        return Err(errs.iter().map(|e| prefixed(&e.message)).collect());
    }

    let mut values = BTreeMap::new();
    let mut private = BTreeSet::new();
    for d in &decls {
        let n = &d.name.name;
        if exported.contains(n) {
            values.extend(all.remove_entry(n));
        } else {
            private.insert(n.clone());
        }
    }
    // A re-export names a built-in in scope; it binds nothing, so it
    // cannot collide (ADR 0075 decision 3a).
    for n in reexports {
        let name = &n.name;
        let error = if private.contains(name) || values.contains_key(name) {
            Some(format!(
                "`{name}` is defined in this module: mark its `let` with `export`"
            ))
        } else if let Some(dim) = Dimension::of_base_unit(name) {
            values.insert(
                name.clone(),
                ConstValue::Real {
                    magnitude: 1.0,
                    dim,
                },
            );
            None
        } else if Builtin::from_name(name).is_some() {
            Some(format!(
                "re-exporting the primitive `{name}` is not yet supported"
            ))
        } else {
            Some(format!(
                "`{name}` is not in scope: a re-export names a built-in the module \
                 does not define"
            ))
        };
        errors.extend(error.map(|e| prefixed(&e)));
    }
    if errors.is_empty() {
        Ok(ModuleEnv { values, private })
    } else {
        Err(errors)
    }
}

/// The ambient a module's bodies type against (ADR 0075 decisions 1, 4,
/// and 5): the intrinsics, the primitives the module wraps, and its
/// imports, each a record of its exports.
fn module_ambient(name: &str, imports: &BTreeMap<String, &'static ModuleEnv>) -> Ambient {
    let mut ambient = crate::expr_check::intrinsics();
    ambient.extend(crate::expr_check::primitives_of(name));
    for (m, env) in imports {
        ambient.insert(m.clone(), env.record());
    }
    ambient
}

#[cfg(test)]
mod tests {
    use super::*;

    // ADR 0075: a module's own rules, on sources the repository does not
    // ship.  Each must fail to load with a diagnostic naming its rule.
    #[test]
    fn module_rejections_name_their_rule() {
        for (src, needle) in [
            (
                "export let a { 1 }\nexport a",
                "mark its `let` with `export`",
            ),
            ("export fold", "not yet supported"),
            ("export nope", "not in scope"),
            ("export let a { __sqrt }", "`math`'s primitive"),
            (
                "export let f { |x| |y| __abs (x - y) }",
                "`math`'s primitive",
            ),
            ("export let f { |x| f x }", "recursive const binding"),
            (
                "let g { |x| f x }\nexport let f { |x| g x }",
                "recursive const binding",
            ),
            (
                "import stats\nexport let f { stats.n }",
                "not exported by `stats`",
            ),
            ("import ghost", "unknown module `ghost`"),
            ("let a { 1 }\nexport let a { 2 }", "declared twice"),
        ] {
            let errs = load("test", src).expect_err(src);
            assert!(
                errs.iter().any(|e| e.contains(needle)),
                "{needle:?} not found for:\n{src}\ngot: {errs:?}"
            );
        }
    }

    #[test]
    fn a_module_exports_only_what_it_marks() {
        let env = load(
            "test",
            "import math\nlet n { 2.0 }\nexport let twice { |x| math.abs x * n }\nexport second",
        )
        .expect("loads");
        assert_eq!(
            env.values.keys().collect::<Vec<_>>(),
            ["second", "twice"],
            "an import and a private binding are not exports"
        );
        assert_eq!(env.private.iter().collect::<Vec<_>>(), ["n"]);
    }

    #[test]
    fn an_import_cycle_is_found_before_loading() {
        let edges = |m: &str| -> Vec<String> {
            let next: &[&str] = match m {
                "a" => &["b"],
                "b" => &["c", "d"],
                "c" => &["a"],
                _ => &[],
            };
            next.iter().map(|s| s.to_string()).collect()
        };
        assert_eq!(cycle_through("a", &edges).unwrap(), ["a", "b", "c", "a"]);
        assert_eq!(cycle_through("d", &edges), None);
        // Every bundled module loads: their imports form a DAG.
        for m in BUNDLED_MODULES {
            assert!(
                cycle_through(m, &|n| source(n).map(imports_of).unwrap_or_default()).is_none(),
                "{m}"
            );
        }
    }

    /// The `si` oracle (ADR 0028, Decision 2 as revised): each binding's
    /// expected dimension exponent vector and base-unit magnitude, checked
    /// bidirectionally against the resolved module.  This pins the
    /// *checker's output* for the shipped units, which generation could
    /// not; edit this table together with `stdlib/si.mensura`.
    ///
    /// Axis order (`crate::units::BASE_DIMENSIONS`):
    /// time, length, mass, current, temperature, amount, luminosity.
    /// Magnitudes are written as the same f64 expressions the module
    /// evaluates, so equality is exact.
    fn si_oracle() -> Vec<(&'static str, [i32; 7], f64)> {
        const TIME: [i32; 7] = [1, 0, 0, 0, 0, 0, 0];
        const LENGTH: [i32; 7] = [0, 1, 0, 0, 0, 0, 0];
        const MASS: [i32; 7] = [0, 0, 1, 0, 0, 0, 0];
        const FREQ: [i32; 7] = [-1, 0, 0, 0, 0, 0, 0];
        const FORCE: [i32; 7] = [-2, 1, 1, 0, 0, 0, 0];
        const PRESSURE: [i32; 7] = [-2, -1, 1, 0, 0, 0, 0];
        const ENERGY: [i32; 7] = [-2, 2, 1, 0, 0, 0, 0];
        const POWER: [i32; 7] = [-3, 2, 1, 0, 0, 0, 0];
        const CHARGE: [i32; 7] = [1, 0, 0, 1, 0, 0, 0];
        const VOLTAGE: [i32; 7] = [-3, 2, 1, -1, 0, 0, 0];
        let gram = 0.001;
        vec![
            // The re-exported base units.
            ("second", TIME, 1.0),
            ("meter", LENGTH, 1.0),
            ("kilogram", MASS, 1.0),
            ("ampere", [0, 0, 0, 1, 0, 0, 0], 1.0),
            ("kelvin", [0, 0, 0, 0, 1, 0, 0], 1.0),
            ("mole", [0, 0, 0, 0, 0, 1, 0], 1.0),
            ("candela", [0, 0, 0, 0, 0, 0, 1], 1.0),
            // Base-unit symbols.
            ("s", TIME, 1.0),
            ("m", LENGTH, 1.0),
            ("kg", MASS, 1.0),
            ("mol", [0, 0, 0, 0, 0, 1, 0], 1.0),
            ("cd", [0, 0, 0, 0, 0, 0, 1], 1.0),
            // The gram.
            ("gram", MASS, gram),
            ("g", MASS, gram),
            // Time units.
            ("minute", TIME, 60.0),
            ("hour", TIME, 3600.0),
            ("day", TIME, 86400.0),
            ("h", TIME, 3600.0),
            // Named derived units.
            ("hertz", FREQ, 1.0),
            ("newton", FORCE, 1.0),
            ("pascal", PRESSURE, 1.0),
            ("joule", ENERGY, 1.0),
            ("watt", POWER, 1.0),
            ("coulomb", CHARGE, 1.0),
            ("volt", VOLTAGE, 1.0),
            // Prefixed seconds.
            ("nanosecond", TIME, 0.000000001),
            ("microsecond", TIME, 0.000001),
            ("millisecond", TIME, 0.001),
            ("ns", TIME, 0.000000001),
            ("us", TIME, 0.000001),
            ("ms", TIME, 0.001),
            // Prefixed meters.
            ("nanometer", LENGTH, 0.000000001),
            ("micrometer", LENGTH, 0.000001),
            ("millimeter", LENGTH, 0.001),
            ("centimeter", LENGTH, 0.01),
            ("kilometer", LENGTH, 1000.0),
            ("nm", LENGTH, 0.000000001),
            ("um", LENGTH, 0.000001),
            ("mm", LENGTH, 0.001),
            ("cm", LENGTH, 0.01),
            ("km", LENGTH, 1000.0),
            // Prefixed grams.
            ("nanogram", MASS, 0.000000001 * gram),
            ("microgram", MASS, 0.000001 * gram),
            ("milligram", MASS, 0.001 * gram),
            ("ng", MASS, 0.000000001 * gram),
            ("ug", MASS, 0.000001 * gram),
            ("mg", MASS, 0.001 * gram),
            // Conventional prefixed derived units.
            ("kilopascal", PRESSURE, 1000.0),
            ("megapascal", PRESSURE, 1000000.0),
            ("kilojoule", ENERGY, 1000.0),
            ("kilowatt", POWER, 1000.0),
            ("kilohertz", FREQ, 1000.0),
            ("megahertz", FREQ, 1000000.0),
            ("gigahertz", FREQ, 1000000000.0),
        ]
    }

    #[test]
    fn si_matches_its_oracle() {
        let env = bundled("si")
            .expect("si is bundled")
            .as_ref()
            .expect("si resolves cleanly");
        let oracle = si_oracle();
        // Every oracle row is a binding with the expected dimension and
        // exact base-unit magnitude.
        for (name, exps, magnitude) in &oracle {
            let value = env
                .values
                .get(*name)
                .unwrap_or_else(|| panic!("si has no binding `{name}`: stale oracle row"));
            let ConstValue::Real { magnitude: m, dim } = value else {
                panic!("`{name}` is not a dimensioned real");
            };
            assert_eq!(
                dim.exponents(),
                *exps,
                "`{name}` has dimension `{dim}`, not the oracle's"
            );
            assert_eq!(m, magnitude, "`{name}` has magnitude {m}, not {magnitude}");
        }
        // And every binding has an oracle row (no unlisted binding).
        for name in env.values.keys() {
            assert!(
                oracle.iter().any(|(n, ..)| n == name),
                "binding `{name}` has no oracle row: add it to `si_oracle`"
            );
        }
    }

    /// The `bag` oracle (ADR 0031, Decision 8): each binding, the fold it
    /// is (`fold`, or `fold_by` for the ordered pair of ADR 0080), and the
    /// combiner it folds with.  Editing `stdlib/bag.mensura` without editing
    /// this fails the test in both directions, exactly as `si_oracle` does.
    fn bag_oracle() -> Vec<(&'static str, &'static str, &'static str)> {
        vec![
            ("sum", "fold", "+"),
            ("prod", "fold", "*"),
            ("min", "fold", "<<"),
            ("max", "fold", ">>"),
            ("any", "fold", "or"),
            ("all", "fold", "and"),
            ("count_known", "fold", "+"),
            ("count_true", "fold", "+"),
            ("count_if", "fold", "+"),
            ("first_by", "fold_by", "<:"),
            ("last_by", "fold_by", ":>"),
        ]
    }

    #[test]
    fn bag_matches_its_oracle() {
        let env = bundled("bag")
            .expect("bag is bundled")
            .as_ref()
            .expect("bag resolves cleanly");
        let oracle = bag_oracle();
        for (name, primitive, combiner) in &oracle {
            let value = env
                .values
                .get(*name)
                .unwrap_or_else(|| panic!("bag has no binding `{name}`: stale oracle row"));
            // Each binding is a partial `fold` or `fold_by`, eta-expanded to
            // a closure at const evaluation; the combiner is the backticked
            // token inside.
            let ConstValue::Closure(c) = value else {
                panic!("`{name}` is not a function binding");
            };
            let rendered = format!("{:?}", c.body);
            assert!(
                rendered.contains(&format!("Combiner(\"{combiner}\")")),
                "`{name}` does not fold with `{combiner}`"
            );
            assert!(
                rendered.contains(&format!("Name(\"{primitive}\")")),
                "`{name}` is not a `{primitive}` (the per-row siblings live \
                 in `series`)"
            );
        }
        for name in env.values.keys() {
            assert!(
                oracle.iter().any(|(n, ..)| n == name),
                "binding `{name}` has no oracle row: add it to `bag_oracle`"
            );
        }
    }

    /// The `series` oracle (ADR 0031, Decision 8).  Triples rather than the
    /// pairs `bag_oracle` uses, because `series` mixes the two primitives and
    /// that distinction carries the whole optionality story: a `prescan` at an
    /// identity-free row is where `lag`'s missing first value comes from.
    fn series_oracle() -> Vec<(&'static str, &'static str, &'static str)> {
        vec![
            ("cumsum", "scan", "+"),
            ("running_min", "scan", "<<"),
            ("running_max", "scan", ">>"),
            ("first_value", "scan", "<:"),
            ("last_value", "scan", "<:"),
            ("rank", "scan", "+"),
            ("lag", "prescan", ":>"),
            ("lead", "prescan", ":>"),
        ]
    }

    #[test]
    fn series_matches_its_oracle() {
        let env = bundled("series")
            .expect("series is bundled")
            .as_ref()
            .expect("series resolves cleanly");
        let oracle = series_oracle();
        for (name, primitive, combiner) in &oracle {
            let value = env
                .values
                .get(*name)
                .unwrap_or_else(|| panic!("series has no binding `{name}`: stale oracle row"));
            let ConstValue::Closure(c) = value else {
                panic!("`{name}` is not a function binding");
            };
            let rendered = format!("{:?}", c.body);
            assert!(
                rendered.contains(&format!("Combiner(\"{combiner}\")")),
                "`{name}` does not combine with `{combiner}`: {rendered}"
            );
            assert!(
                rendered.contains(&format!("Name(\"{primitive}\")")),
                "`{name}` is not a `{primitive}`: {rendered}"
            );
        }
        for name in env.values.keys() {
            assert!(
                oracle.iter().any(|(n, ..)| n == name),
                "binding `{name}` has no oracle row: add it to `series_oracle`"
            );
        }
    }

    #[test]
    fn the_dual_order_bindings_are_lambdas_over_a_desc_key() {
        // The two bindings that are genuine lambdas rather than partial
        // applications, so they exercise the ordinary closure path instead of
        // `eta_expand_builtin`.  Each wraps its key in `desc`, which is what
        // makes `lead` into `lag`, and `last_value` into `first_value`, over
        // the dual order.  The oracle cannot see this: it pins the primitive
        // and the combiner, which both pairs share.
        let env = bundled("series")
            .expect("bundled")
            .as_ref()
            .expect("resolves");
        for (dual, of) in [("lead", "lag"), ("last_value", "first_value")] {
            let ConstValue::Closure(c) = &env.values[dual] else {
                panic!("`{dual}` is not a function");
            };
            let rendered = format!("{:?}", c.body);
            assert!(
                rendered.contains("Name(\"desc\")"),
                "`{dual}` must order by the dual key to be `{of}` reversed: {rendered}"
            );
            // No eta machinery leaked: this body was written, not synthesized.
            assert!(!rendered.contains("__x"), "unexpected eta parameter");
        }
    }

    /// The `stats` oracle: each binding and how many arguments it takes
    /// before the bag (`quantile` takes `p`; the two-column statistics take
    /// two row mappers).  A statistic is several folds, not one, so the
    /// oracle pins the surface; the runtime tests pin the values.
    fn stats_oracle() -> Vec<(&'static str, usize)> {
        vec![
            ("mean", 0),
            ("var_pop", 0),
            ("var_samp", 0),
            ("std_pop", 0),
            ("std_samp", 0),
            ("cov_pop", 2),
            ("cov_samp", 2),
            ("corr", 2),
            ("skew_pop", 0),
            ("skew_samp", 0),
            ("kurt_pop", 0),
            ("kurt_samp", 0),
            ("median", 0),
            ("mode", 0),
            ("quantile", 1),
            ("quantile_w", 3),
        ]
    }

    /// The arity of a function binding: its curried parameters.
    fn arity_of(c: &crate::consts::Closure) -> usize {
        let mut arity = 1;
        let mut body = &c.body;
        while let mensura_syntax::ExprKind::Lambda { body: inner, .. } = &body.kind {
            arity += 1;
            body = inner;
        }
        arity
    }

    /// Every binding of `module` is a function of the oracle's arity, and
    /// every binding has an oracle row.
    fn assert_oracle(module: &str, oracle: &[(&str, usize)]) {
        let env = bundled(module)
            .expect("bundled")
            .as_ref()
            .unwrap_or_else(|e| panic!("{module} resolves cleanly: {e:?}"));
        for (name, arity) in oracle {
            let Some(ConstValue::Closure(c)) = env.values.get(*name) else {
                panic!("{module} has no function binding `{name}`: stale oracle row");
            };
            assert_eq!(arity_of(c), *arity, "`{module}.{name}`");
        }
        assert_eq!(
            env.values.len(),
            oracle.len(),
            "a {module} binding has no oracle row"
        );
    }

    #[test]
    fn calendar_matches_its_oracle() {
        assert_oracle(
            "calendar",
            &[
                ("year", 1),
                ("month", 1),
                ("day", 1),
                ("add_days", 2),
                ("add_months", 2),
                ("date_in", 2),
                ("days_between", 2),
                ("hour", 1),
                ("minute", 1),
                ("second", 1),
                ("date_of", 1),
                ("datetime_in", 2),
                ("instant_in", 2),
                ("weekday", 1),
                ("day_of_year", 1),
            ],
        );
    }

    #[test]
    fn unicode_matches_its_oracle() {
        assert_oracle(
            "unicode",
            &[
                ("lower", 1),
                ("upper", 1),
                ("trim", 1),
                ("contains", 2),
                ("starts_with", 2),
                ("ends_with", 2),
                ("byte_length", 1),
                ("code_points", 1),
                ("join", 3),
            ],
        );
    }

    #[test]
    fn math_matches_its_oracle() {
        let env = bundled("math")
            .expect("math is bundled")
            .as_ref()
            .expect("math resolves cleanly");
        let oracle = [
            ("abs", 1),
            ("sqrt", 1),
            ("exp", 1),
            ("ln", 1),
            ("div", 2),
            ("mod", 2),
            ("round", 2),
            ("round_even", 2),
            ("sign", 1),
            ("close_abs", 3),
            ("close_rel", 3),
        ];
        for (name, arity) in oracle {
            let Some(ConstValue::Closure(c)) = env.values.get(name) else {
                panic!("math has no function binding `{name}`: stale oracle row");
            };
            assert_eq!(arity_of(c), arity, "`{name}`");
        }
        assert_eq!(
            env.values.len(),
            oracle.len(),
            "a binding has no oracle row"
        );
    }

    #[test]
    fn stats_matches_its_oracle() {
        let env = bundled("stats")
            .expect("stats is bundled")
            .as_ref()
            .expect("stats resolves cleanly");
        let oracle = stats_oracle();
        for (name, leading) in &oracle {
            let value = env
                .values
                .get(*name)
                .unwrap_or_else(|| panic!("stats has no binding `{name}`: stale oracle row"));
            // Count the curried parameters, the bag included.
            let ConstValue::Closure(c) = value else {
                panic!("`{name}` is not a function binding");
            };
            let mut arity = 1;
            let mut body = &c.body;
            while let mensura_syntax::ExprKind::Lambda { body: inner, .. } = &body.kind {
                arity += 1;
                body = inner;
            }
            assert_eq!(arity, leading + 1, "`{name}` takes {arity} arguments");
        }
        for name in env.values.keys() {
            assert!(
                oracle.iter().any(|(n, _)| n == name),
                "binding `{name}` has no oracle row: add it to `stats_oracle`"
            );
        }
    }
}
