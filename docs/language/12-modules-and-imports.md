# Modules, imports, and top-level bindings

This document specifies the module system's implemented surface: top-level
`let` bindings, the `import` item, and bundled resolution.  The model is
decided in `docs/decisions/0027-modules-and-imports.md`; the first client
is the `si` standard library
(`docs/decisions/0028-standard-library-si.md`), and the motivating feature
is dimensional units (`11-physical-units.md`, ADR 0026).

## Top-level `let`

`let` is lifted from the statement block (`06-expressions.md`) to item
position, where, like every other item with a body, it is **brace-closed**
(a top-level item has no terminator, so an unbraced expression body would
swallow the next item's leading keyword; `04-grammar.md`).  It binds one
of two kinds, disambiguated by the token after the name:

- **A const value binding**: `let name { ... }` (an optional `: type`
  ascription sits before the brace).  The body is the ordinary statement
  block a `view` hosts: local `let`s and a trailing result expression,
  evaluated at compile time.  The const evaluator, not the grammar,
  bounds what a constant may compute: literals and arithmetic
  (`+ - * / ^`, unary minus, grouping, member access) over the intrinsic
  base units, imported module members, other top-level bindings, and the
  block's local `let`s; and **lambdas and their application**
  (ADR 0030), below.  Anything effectful or table-shaped (pipelines,
  aggregates) is rejected as "not a const expression"; an `assert` in a
  const block is not yet supported.  Every local `let` must be read, as
  in every block (`06-expressions.md`, "Blocks").

  ```mensura
  let km { 1000.0 * meter }
  let newton { kilogram * meter / second^2 }
  let limit: temperature[real] { 350.0 * kelvin }
  ```

- **A const function binding** is the same kind: a value `let` whose
  result is a lambda (`docs/decisions/0030-const-functions.md`).  The
  closure captures the block's locals by value; a parameter shadows a
  captured local, and both shadow a top-level binding.  Two rules give
  the surface its shape.  A multi-parameter lambda is **tupled**:
  `|a, b| e` binds one parameter that is a 2-tuple, so currying is
  written explicitly as nested lambdas.  And every application is
  **saturated or an error**: partial binding is ordinary application of
  a curried function, never a mechanism of its own.

  ```mensura
  let add   { |a| |b| a + b }     // curried
  let add1  { add 1 }             // a function, by ordinary application
  let three { add1 2 }            // 3, at compile time

  let addt  { |a, b| a + b }      // tupled: addt (1, 2); `addt 1` errors
  ```

  A function binding cannot carry a `: type` ascription (the type
  grammar has no arrow), a function never enters a column, and a view
  body can *use* a const function but not *create* one.  Recursion is a
  compile error, caught definitionally where possible and by the
  evaluator's step budget otherwise.

- **A dimension alias**: `let name[T] { <type-level expression> }`
  (`11-physical-units.md`; ADR 0026, Decision 8).  The bracketed
  parameters mark the binding as type-level, and the braced body is
  parsed with the type grammar.

  ```mensura
  let speed[T] { (length / time)[T] }
  ```

Top-level bindings are **immutable, pure, and order-independent**: they
name values, not effects, so a binding may reference another declared
later in the file.  They are **non-recursive**: a reference cycle among
bindings (or aliases) is a compile error.  Casing follows the term/type
split as a style convention (`05-naming-and-casing.md`): a value
binding is written as a snake_case term at every scope, and an alias
name as a lowercase type name like the built-in dimensions.

A const binding is a value, not a table: using one at pipeline position
is an error ("`km` is a constant, not a table").  Inside view bodies,
const names are resolved from the ambient environment and are
constant-folded before evaluation; a const *function* application is
**beta-reduced** at lowering (`add1 r.x` reaches the runtime as
`r.x + 1`), which is sound and total because only a const binding can
create a function, so every closure at every call site is statically
known.  Either way the runtime never sees a const name or a function
(ADR 0030, "first-class in the checker, inlined in the backend").

## Imports

```mensura
import si
```

- **A module is a file** that exports the const bindings it marks
  `export` (below).  It does not export stores, views, or
  pipelines: those are materialized, site-specific resources
  (ADR 0027, Decision 2).  A `registry` is never importable: its
  completeness guarantee comes from being the sole intake for its
  observations, and a second consumer would break it silently
  (`13-registries.md`).  This constrains the *module* boundary only; a
  `domain` edge inside one program consumes no observations and is
  unaffected.
- **Qualified by default.**  `import si` brings the module in under its
  name; members are referenced `si.km`, `si.newton`.  There is no glob
  import.  A selective-unqualified `exposing` form is a contemplated
  refinement, not implemented (ADR 0027, Open questions).
- **Collisions are compile errors, not shadows.**  An import is a
  disjoint union of environments: an import whose name collides with
  another import, a top-level binding, or an intrinsic is an error,
  matching the resolver's existing duplicate policy.
- **Acyclic.**  Module imports form a DAG; a cycle is a compile error.
- **A bare import resolves `bundled`, and only `bundled`** (ADR 0027,
  Decision 6): it names a module that ships with the toolchain (`si`, `bag`,
  `series`, and `stats` today), needs no manifest and no network, and cannot be
  remapped.  An
  unknown name is a compile error at the import site.  The
  manifest-resolved marked form for third-party modules is provisional
  and not implemented (ADR 0027, Decision 7).

## Module scope and exports

`docs/decisions/0075-module-scope-and-exports.md` decides how a module's
own source sees names and what its importers see.

- **A module's body resolves its names in the module.**  A binding is
  typed, evaluated, and inlined against the module's own environment:
  its sibling bindings, its imports, the primitives it wraps (below), and
  the intrinsics.  The importer's names are never in scope in it, so a
  program binding or parameter named like a module's helper cannot
  capture it when the call is inlined.  Sibling references are
  non-recursive, as a program's bindings are.
- **Private by default.**  A top-level `let` in a module is private
  unless prefixed with `export`; an importer sees the exported names
  only.  `stats.n` names a binding that exists but is private, and says
  so ("`n` is not exported by `stats`"); a suggestion for a misspelled
  member draws on the exports only.  A private name never enters the
  importer's environment, so it cannot collide with the importer's
  names.  An exported function's inlined body may use private helpers.
- **A re-export item** names a built-in the module does not define:
  `export second`.  It binds nothing, so it cannot collide with the
  built-in or refer to itself.  `si` re-exports the seven base units, so
  `si.second` is the bare `second`.  Only the base units can be
  re-exported for now; re-exporting an imported member
  (`export math.sqrt`) or a primitive is not yet supported.
- **A module may import other modules**, by the program rules:
  qualified, collision-free, acyclic (an import cycle among modules is a
  diagnostic).  An import is never re-exported: a module that imports
  `math` does not expose `math` to its importers.
- **`export` in a program file** is rejected as not yet supported: it
  marks what a module offers its importers, and a program file cannot be
  imported yet, so it has nothing to export.  Removing the word fixes it.

```mensura
let n { |xs| cast[real] (fold `+` (|_| 1) xs) }
export let mean { |xs| fold `+` (|v| v) xs / n xs }
```

## The intrinsic / library split

The language provides a deliberately small **initial environment**: the seven
base units (`second`, `meter`, `kilogram`, `ampere`, `kelvin`, `mole`,
`candela`; ADR 0026, Decision 6), the reduction primitives `fold`, `scan`,
`prescan`, and `map`, the order marker `desc`, `cast`, `try`, and the
pipeline operations.

ADR 0031 Decision 8 **amends ADR 0027 Decision 4** here: the aggregate
combinators that decision named as intrinsics have left.  With `fold` a
builtin there is no reason to keep so many *names* in the language, so
`sum`, `min`, `max`, `any`, `all`, and `prod` are const bindings in the
bundled `bag` module, `count` became the `#` operator, and the freed names
returned to users.  `bag.count_known` later joined them as the count of
present values (ADR 0052), and `bag.count_true` and `bag.count_if p` as
the counts of true values and of values satisfying a predicate.
`bag.first_by` and `bag.last_by` are the two members over `fold_by`
rather than `fold` (ADR 0080): the value at the first and at the last
row of the fiber by an order, which is also the value at the minimum
and at the maximum of that order.  The ordered siblings live in the bundled
`series` module, in the same way and for the same reason: `cumsum`, `running_min`,
`running_max`, `first_value`, `last_value`, `lag`, `lead`, and `rank`, each
a partial application of `scan` or `prescan` (ADR 0029's Stage 2 gates them,
`formal/Mensura/Arranged.lean`), the two duals (`lead`, `last_value`) as
lambdas that wrap the key in `desc`.

The descriptive statistics live in the bundled `stats` module.  They are
definitions over `fold` like `bag`'s, but each combines several folds
rather than being one, which is why they are a module of their own:
`bag`'s members are each one row of the combiner table, and its oracle
test pins that.  The order statistics (`median`, `quantile`, and
`quantile_w`, the quantile of counted observations) fold over
`map_ranked`, so they sort once rather than compare every pair, and so
does `mode`, the smallest of the most frequent values, which takes a bag
of any orderable domain.  Every other statistic takes a bag of `int`,
`real`, or a quantity, reads an `int` as `real` as `/` does
(`docs/decisions/0074-safe-int-to-real.md`), and returns a `real`.
`stats` adds no primitive and no combiner.  The module
source (`crates/mensura-types/stdlib/stats.mensura`) is the reference for
its members and their conventions; `09-typing-reference.md` section 5.4
gives the typing rules every member inherits.

The scalar functions on numbers live in the bundled `math` module
(`docs/decisions/0061-scalar-modules.md`): `abs`, `sqrt`, `exp`, `ln`,
`div`, `mod`, `sign`, `close_abs`, and `close_rel`.  The first six are
the toolchain's **primitives**, named `__abs` and so on, and in scope
in `math`'s own source and nowhere else: not in a program's initial
environment, and not in another module's.  A name starting with `__` is
reserved for the toolchain (`04-grammar.md`): a program cannot spell
one, so a program reaches them only as `math.sqrt` and the rest, and a
module that needs one imports `math` and calls its export, as `stats`
does for the root of a variance and `calendar` for `div` and `mod`.
Each primitive of `calendar` and `unicode` is likewise in its own
module's scope only.  The other three are definitions over them.  The
module source (`crates/mensura-types/stdlib/math.mensura`) states each
function's rule for markers, failure, and dimensions.

The bundled `calendar` and `unicode` modules follow the same pattern.
`calendar` holds the functions on civil dates and wall clocks: the
primitives `year`, `month`, `day`, `add_days`, `add_months`,
`days_between`, `date_in`, `hour`, `minute`, `second`, `date_of`,
`datetime_in`, and `instant_in` (ADR 0073), and `weekday` (ISO 8601,
Monday `1`) and `day_of_year` written in Mensura over them.  The three
`_in` functions take their zone as an argument and read it from the
IANA database bundled with the toolchain (`jiff-tzdb`, release 2026f),
never the machine's; a zone written as a string literal is looked up
when the program is checked.  `unicode` holds the functions on text, all primitives:
`lower`, `upper`, `trim`, `contains`, `starts_with`, `ends_with`,
`byte_length`, `code_points`, and `join` (the separator first, the result
renormalized to NFC), at the pinned Unicode version
(`docs/toolkit/05-ingestion.md`).  Each module's source states its
conventions; the ADR gives every signature.

`stats` shares its helpers (the count `n`, the sum of squared
deviations) as private top-level bindings, which its exported
statistics call by name.  A two-pass
statistic subtracts a fold over the bag inside a fold over the same bag;
the runtime evaluates such an element-independent subexpression once per
fold rather than once per element, an evaluation strategy that the
language's purity makes unobservable, so the definitions stay linear.

The consequence is that **"no implicit prelude" now holds without
exception**.  `si` was already an ordinary import (`9.8 * meter / second^2`
type-checks with no import, while `9.8 * si.m / si.s^2` requires
`import si`), and the aggregate vocabulary is too: `bag.max b.temperature`
requires `import bag`, and without it `bag` is simply an unknown name.  A
qualified name reads one token longer than a bare one; that is the price of
the rule holding uniformly.

**Bundled modules may export functions.**  `bag`'s members are partial
applications of `fold`, so a module member can be applied
(`bag.max b.temperature`) and piped into (`b.temperature |> bag.max`) exactly
as a top-level `let` function can (ADR 0030).  `si`, which exports only
scalars, is the simpler case rather than the general one.  `series` goes one
step further: `lead` is a genuine lambda whose body returns a partially applied
primitive, so applying it walks a closure *and then* a builtin's slot rules.

Inside a lambda, a parameter may reuse an ambient name (`|meter, r| ...`);
the parameter wins locally.  This is ordinary lexical scoping, not the
top-level collision rule, and it is what keeps existing programs typing
when new intrinsics arrive.

## Diagnostics and spans

Spans carry byte offsets into one file, so a diagnostic that originates
*inside* a bundled module is reported at the importing `import` item's
span, prefixed with the module name (``in module `si`: ...``).  Bundled
modules are compiled in this repository's CI, so such a diagnostic is
effectively an internal error.  Attributing spans across files (a file
identity on `Span`) is the prerequisite for the third-party layer, where
module-internal diagnostics become user-facing; it lands with that layer.

A **call** to a module function is a different case: its body is a
closed term over its module, so a failure inside it is caused by an
argument.  The diagnostic is reported at that argument, in the
importing file, phrased as the function's own requirement on it:
"`calendar.weekday` takes `date`, found `datetime`".  A function that
forwards to a primitive (`calendar.month`, `bag.sum`) is checked as that
primitive's call, with the primitive's own rule.  The body's internal
names (siblings, private helpers, primitives) never appear in a call
diagnostic.

## Grammar

```ebnf
item        = ... | let_decl | import_decl | export_decl ;
let_decl    = "let" ident ( value_let | alias_let ) ;
value_let   = [ ":" type ] block ;
alias_let   = "[" ident { "," ident } "]" "{" tl_expr "}" ;
import_decl = "import" ident ;
export_decl = "export" ( let_decl | ident ) ;
```

`let`, `import`, and `export` are contextual keywords in item position,
like the existing declarations; the LL(1) argument is in
`04-grammar.md`.  After `export`, the word `let` selects the binding
form and any other identifier the re-export, so a binding literally
named `let` cannot be re-exported.

## Deferred

- The third-party distribution layer: the manifest (`mensura.toml`),
  hashes, `mensura pin`, the marked import form, and the check artifact
  (ADR 0027, Decision 7; provisional, no consumer yet).
- `exposing` lists (selective unqualified import).
- Module-qualified names in *type* position (`geo.speed[real]`): the type
  grammar has no `.` yet, so the form does not parse; it lands when a
  bundled module first exports an alias.  For the same reason a module
  that *declares* a dimension alias is rejected (its type-level exports
  would be unreachable).
- Re-exporting an imported member (`export math.sqrt`) or a primitive.
- Exported type aliases, and the rule that no exported signature names
  a private type (ADR 0075 decision 7).
- `export` in a program file, until a program file can be imported.
- File identities on spans (above).
- `assert` statements inside a const block (compile-time checked
  assertions); rejected with "not yet supported".
- An arrow in the type grammar, so a function binding could be ascribed
  (ADR 0030, Open questions).
- Lambdas as values inside view bodies (the prerequisite for
  higher-order pipeline operations), and runtime closures generally: a
  view uses a const function; it does not create one.
- A bundled module that exports a function: permitted by the model
  (ADR 0030, Decision 8), shipped by nothing until span provenance
  lands (above).

## Forward references

- The decision record: `docs/decisions/0027-modules-and-imports.md`.
- Const functions: `docs/decisions/0030-const-functions.md`.
- Module scope and exports:
  `docs/decisions/0075-module-scope-and-exports.md`.
- The `si` library and its discipline:
  `docs/decisions/0028-standard-library-si.md`.
- The units feature this ships: `11-physical-units.md` (ADR 0026).
- The grammar: `04-grammar.md`; casing: `05-naming-and-casing.md`.
