//! Bundled module resolution (`docs/language/12-modules-and-imports.md`,
//! ADR 0027).
//!
//! A bare `import name` resolves against the modules that ship with the
//! toolchain, and only those (ADR 0027, Decision 6): no manifest, no
//! filesystem, no network.  A module is ordinary Mensura source embedded
//! at compile time, restricted to `let` items; it resolves to a
//! [`ModuleEnv`] of evaluated const bindings, memoized for the process
//! (the environment depends only on the intrinsics, never on the
//! importer).
//!
//! Spans carry no file identity yet, so a diagnostic from inside a bundled
//! module is reported as a message prefixed with the module name; the
//! importer attaches it to the `import` item's span.  Bundled modules are
//! compiled in this repository's CI, so such an error is effectively
//! internal.

use std::collections::BTreeMap;
use std::sync::OnceLock;

use mensura_syntax::{Item, LetKind, parse, tokenize_bundled};

use crate::consts::{ConstDecl, ConstValue, eval_const_bindings};
use crate::model::ColumnType;
use crate::resolve::ResolveError;

/// A resolved module: its exported const bindings.  (Type-level exports,
/// i.e. dimension aliases, wait for module-qualified names in type
/// position; see `12-modules-and-imports.md`, "Deferred".)
#[derive(Debug)]
pub struct ModuleEnv {
    pub values: BTreeMap<String, ConstValue>,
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
/// Its six primitives are named only here (decision 1).  The oracle test in
/// `math_matches_its_oracle` pins each binding's name and arity.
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

/// Resolve a bundled module by name, memoized.  `None` means no bundled
/// module has that name (the importer's "unknown module" case); `Err` is
/// the module's own diagnostics, already prefixed with its name.
pub(crate) fn bundled(name: &str) -> Option<&'static Result<ModuleEnv, Vec<String>>> {
    static SI: OnceLock<Result<ModuleEnv, Vec<String>>> = OnceLock::new();
    static BAG: OnceLock<Result<ModuleEnv, Vec<String>>> = OnceLock::new();
    static SERIES: OnceLock<Result<ModuleEnv, Vec<String>>> = OnceLock::new();
    static STATS: OnceLock<Result<ModuleEnv, Vec<String>>> = OnceLock::new();
    static MATH: OnceLock<Result<ModuleEnv, Vec<String>>> = OnceLock::new();
    static CALENDAR: OnceLock<Result<ModuleEnv, Vec<String>>> = OnceLock::new();
    static UNICODE: OnceLock<Result<ModuleEnv, Vec<String>>> = OnceLock::new();
    match name {
        "si" => Some(SI.get_or_init(|| load("si", SI_SOURCE))),
        "bag" => Some(BAG.get_or_init(|| load("bag", BAG_SOURCE))),
        "series" => Some(SERIES.get_or_init(|| load("series", SERIES_SOURCE))),
        "stats" => Some(STATS.get_or_init(|| load("stats", STATS_SOURCE))),
        "math" => Some(MATH.get_or_init(|| load("math", MATH_SOURCE))),
        "calendar" => Some(CALENDAR.get_or_init(|| load("calendar", CALENDAR_SOURCE))),
        "unicode" => Some(UNICODE.get_or_init(|| load("unicode", UNICODE_SOURCE))),
        _ => None,
    }
}

/// Compile one bundled module's source into its environment.
fn load(name: &str, src: &str) -> Result<ModuleEnv, Vec<String>> {
    let prefixed = |msg: &str| format!("in module `{name}`: {msg}");
    // A bundled source alone may spell a reserved `__` name: the
    // primitives it binds (ADR 0061 decision 1).
    let tokens = tokenize_bundled(src).map_err(|e| vec![prefixed(&e.message)])?;
    let program = parse(&tokens).map_err(|e| vec![prefixed(&e.message)])?;

    let mut decls = Vec::new();
    let mut errors = Vec::new();
    for item in &program.items {
        match item {
            Item::Let(l) => match &l.kind {
                LetKind::Value { ty, value } => {
                    for (message, _) in
                        crate::blocks::binding_errors(value, crate::blocks::Item::Const)
                    {
                        errors.push(prefixed(&message));
                    }
                    decls.push(ConstDecl {
                        name: &l.name,
                        ty: ty.as_ref(),
                        value,
                    })
                }
                LetKind::DimAlias { .. } => errors.push(prefixed(
                    "module type-level exports (dimension aliases) are not yet supported",
                )),
            },
            Item::Import(_) => errors.push(prefixed(
                "imports inside a bundled module are not yet supported",
            )),
            _ => errors.push(prefixed(
                "a module exports only `let` bindings; it cannot declare stores, views, \
                 units, shapes, or enums",
            )),
        }
    }
    if !errors.is_empty() {
        return Err(errors);
    }

    // No units, enums, or aliases exist inside a module, so an ascription
    // resolves against the built-in vocabulary only.
    let no_names = |ty: &mensura_syntax::TypeExpr| -> Result<ColumnType, ResolveError> {
        crate::resolve::resolve_type_builtin(ty)
    };
    let modules = BTreeMap::new();
    let (values, errs) = eval_const_bindings(&decls, &modules, &no_names, true);
    if errs.is_empty() {
        Ok(ModuleEnv { values })
    } else {
        Err(errs.iter().map(|e| prefixed(&e.message)).collect())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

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

    /// The `bag` oracle (ADR 0031, Decision 8): each binding and the combiner
    /// it folds with.  Editing `stdlib/bag.mensura` without editing this fails
    /// the test in both directions, exactly as `si_oracle` does.
    fn bag_oracle() -> Vec<(&'static str, &'static str)> {
        vec![
            ("sum", "+"),
            ("prod", "*"),
            ("min", "<<"),
            ("max", ">>"),
            ("any", "or"),
            ("all", "and"),
            ("count_known", "+"),
            ("count_true", "+"),
            ("count_if", "+"),
        ]
    }

    #[test]
    fn bag_matches_its_oracle() {
        let env = bundled("bag")
            .expect("bag is bundled")
            .as_ref()
            .expect("bag resolves cleanly");
        let oracle = bag_oracle();
        for (name, combiner) in &oracle {
            let value = env
                .values
                .get(*name)
                .unwrap_or_else(|| panic!("bag has no binding `{name}`: stale oracle row"));
            // Each binding is a partial `fold`, eta-expanded to a closure at
            // const evaluation; the combiner is the backticked token inside.
            let ConstValue::Closure(c) = value else {
                panic!("`{name}` is not a function binding");
            };
            let rendered = format!("{:?}", c.body);
            assert!(
                rendered.contains(&format!("Combiner(\"{combiner}\")")),
                "`{name}` does not fold with `{combiner}`"
            );
            assert!(
                rendered.contains("Name(\"fold\")"),
                "`{name}` is not a `fold` (the ordered siblings live in \
                 `series`)"
            );
        }
        for name in env.values.keys() {
            assert!(
                oracle.iter().any(|(n, _)| n == name),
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
