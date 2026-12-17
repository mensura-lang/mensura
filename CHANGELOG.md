# Changelog

All notable changes to Mensura are recorded in this file.

The format follows [Keep a Changelog](https://keepachangelog.com/en/1.1.0/),
and versions follow [Semantic Versioning](https://semver.org/spec/v2.0.0.html).
Until version 1.0, any release may change the language, the command-line
interface, the serving configuration, and the deploy format without
deprecation.

## [Unreleased]

## [0.1.0] - 2026-12-17

The first tagged release: the batch data language, serving and deploying,
the language server, and the formal development behind the type system.

### Added

- **Data model.**  Units as identity criteria, including compound units
  whose keys flatten to dotted columns.  Stores of `singletons` or `bag`,
  and append-only registries, complete by mechanism at their own key.
  Unit references resolved through a `domain` block and enforced as
  foreign keys.  Shapes as structural contracts claimed with `:`.  Scalar
  types `text` (normalized to NFC), `int`, `real`, `bool`, `date`,
  `instant`, `datetime`, and named enums, optionally `ordered`.
- **Units and dimensions.**  Dimensioned quantities `D[real]` over the
  seven SI base dimensions, checked at compile time, with the bundled `si`
  library of base and derived units.
- **Views and the core pipeline algebra.**  A `view` hosts a pipeline whose
  type the compiler computes, and views read other views in dependency
  order.  The primitives `flat_map`, `map_bags`, `promote`, `demote`,
  `lookup`, `lookup_total`, `split`, `union`, `unpivot`, and `pivot`,
  composed with `|>`, `let`, and tuples.  The types track cardinality,
  completeness, and disjointness, so a reducer over an incomplete bag, a
  lookup that leaks across a split, or a union of overlapping tables is a
  compile error.  Named `partition`s with a flow between their parts
  confine a view to its part.
- **Expressions.**  One expression sublanguage at every site: lambdas and
  partial application as compile-time values, `{ let ...; e }` blocks,
  record spread `...r`, `cast[T]`, `format` and `parse` over one template
  language, and the folds `fold`, `scan`, `prescan`, `fold_by`, and
  `map_ranked`.
- **The missing and failure markers.**  `T?` admits a missing value and
  `T!` an invalid one, each with a reason (`invalid "msg"`).  Operators
  lift over both; `??` and `!!` discharge them, and `is missing` and
  `is invalid` narrow the branch they guard.  A comparison in an `if`
  gives its branch sign facts, so `/` and `sqrt` need no check where the
  compiler can rule out failure.  An unrepresentable result is caught by
  `try`, or else its output is dropped and reported.
- **Windows.**  `window` over time on a stride grid, the `lateness` intake
  contract with a per-grain watermark and a closure floor, `closed` for
  final windows, `last` for the point reduction, and `dense` to complete
  the window grid over a population.
- **Scalar modules.**  `stats` (descriptive statistics), `math` (numeric
  functions computed the same on every machine), `calendar` (date parts
  and arithmetic, and civil time in a zone from a bundled time zone
  database), `unicode` (locale-free text functions), `bag` (reductions,
  including `first_by` and `last_by`), `series` (ordered window
  vocabulary), and `si`.  A `+` over `real` is correctly rounded, so a sum
  does not depend on order or split.
- **Module scope and exports.**  Top-level `let` and `import`; a module
  body resolves names in its own module, and its bindings are private
  unless marked `export`.
- **Batch runs over CSV files.**  `mensura run --data` or `--load` runs a
  program as a pure function from CSV files to exported tables, with
  loader options for skipped lines, headerless files, and repeated keys.
- **Storage and ingestion.**  Stores and registries persisted in SQLite,
  bundled into the binary, and `mensura ingest` to append a typed batch
  of JSON Lines records.  `mensura floor` advances a registry's closure
  floor.
- **Serving.**  `mensura serve` runs a program as a service from a runtime
  configuration: intake, read, and materializer roles over a database,
  bearer principals with scopes, and an HTTP projection of append, read,
  floor advance, and health.
- **Deploying.**  `mensura deploy` compiles a deploy configuration and a
  program into a compose bundle, with `mensura token` and
  `mensura health` beside it.  The toolchain image is published as
  `ghcr.io/mensura-lang/mensura`.
- **Tooling.**  `mensura check` and `mensura lex`, and `mensura lsp`, a
  language server with diagnostics and semantic highlighting.  The Mensura
  book, whose examples are checked against the compiler.
- **Formal development.**  A Lean 4 development under `formal/`, built on
  Mathlib, that mechanizes the data-handling algebra: split safety and
  its composition, completeness, the reshaping inverse pair, the
  disjointness behind `union`, the folds and scans behind the aggregate
  modules, and the reach that confines a value to a split side.  CI
  builds it, rejects `sorry`, and gates the axioms it may use.

[Unreleased]: https://github.com/mensura-lang/mensura/compare/v0.1.0...HEAD
[0.1.0]: https://github.com/mensura-lang/mensura/releases/tag/v0.1.0
