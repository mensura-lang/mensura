# Naming and casing: types, terms, and the wire

Mensura recommends a casing convention for declared names, checks the
properties of names that storage and the type level depend on, and
translates the canonical name deterministically onto each transport.  The
convention is style: the compiler never fails a build over the case of a
name (`docs/decisions/0081-casing-is-style.md`).  What it does check is
stated directly: tables and the columns of one table are distinct
regardless of case, and a type name never shadows a built-in or another
type name.

The web-service surface itself (which transports exist, how a surface is
exposed) is settled in `docs/decisions/0006-transport-agnostic-surface.md`;
this document is only about names.

## The convention

The recommended style splits declared names into two classes by what they
denote, plus a fixed built-in vocabulary.  The book, the examples, and the
standard library follow it; a program that does not still compiles.

- **Types** use **PascalCase**.  These are the names that classify values and
  appear in type position: `unit` and `shape`.  Examples: `Machine`,
  `TemperatureSensor`, `FeatureWindow`.
- **Terms** use **snake_case**.  These are named resources, instances, and
  fields: `store` and `registry` names, attribute (column) names,
  `text`-valued shape parameters, and `let` value bindings at every
  scope (a block statement or a top-level item,
  `12-modules-and-imports.md`).  Examples: `temperature_readings`,
  `foundation_day`, `date_field`, `km`.
- **Built-in type names** are a fixed **lowercase** vocabulary: the
  primitives (`int`, `real`, `text`, `bool`, `date`), the seven base
  dimensions (`time`, `length`, `mass`, `current`, `temperature`,
  `amount`, `luminosity`), and dimension aliases declared with a generic
  `let` (`let speed[T] { ... }`), which extend the vocabulary and by
  convention take the same lowercase form (ADR 0026, Decision 5).  No
  user-declared type may take a built-in name ("What is checked" below).

A shape parameter follows its kind, since the type/term split applies to it
too.  A `Unit` parameter is a type parameter (like `U` in `Tabular[U: Unit]`
or `FeatureWindow[U]`), so it is written PascalCase.  A `text` parameter
names a value (like `date_field` in `Ageable[date_field: text]`), so it is
written snake_case.

The `[...]` bracket is uniformly **type-level parameter application**
(ADR 0026, Decision 5): shape parameters (`Tabular[U: Unit]`), the
backing of a dimension (`temperature[real]`), and the parameters of a
dimension alias (`speed[T]`) are one construct.

Unit *names and symbols* are value-level terms and are written
snake_case: the intrinsics (`meter`, `second`, ...) and the `si`
library's bindings (`si.newton`, `si.km`).  `si` binds full lowercase
names always and short SI symbols only where they are already
lowercase (`s`, `m`, `g`, `kg`, `km`, `ms`, `mol`, `cd`, ...); the
uppercase and mixed-case symbols (`A`, `K`, `N`, `Pa`, `Hz`) are not
bound today.  Casing no longer forbids them, so whether `si` binds them
is an open follow-up on `docs/decisions/0028-standard-library-si.md`.

A `view` is a materialized, queried resource, like a `store` or `registry`: it
is defined by a pipeline and exposed over a wire
(`docs/decisions/0012-view-hosting.md`, `10-views.md`), not a type that
classifies rows.  It therefore takes the term convention, **snake_case**
(`temperature_summary`, `feature_window`), and its wire names are derived by the
same transport translation below.  A view may *claim* a shape to constrain its
output, but the shape is the type, not the view; the view itself is the
resource.

An `enum` is a named type, so its name is PascalCase (`Status`), like a
`unit` or `shape`.  Its variants are string literals
(`enum Status { "active" "inactive" }`), not identifiers, so the variant
values themselves are unconstrained.

A further style layer sits on top of the case convention, also
unchecked: a unit reads **singular** and a store **plural** (`01-units.md`),
and a shape reads **singular**, as a noun phrase when it names content
(`PersonRecord`) and preferably as an **adjective** when it asserts a
property (`Ageable`, `Independent`); see `03-shapes.md`, "Naming
convention".

### Why two classes

A `store` or `registry` is a resource you query, mutate, and expose over a
wire, not a type; it reads like a value, so it takes the value convention.  A
`unit` or `shape` classifies rows, so it takes the type convention.  This is
the familiar types-PascalCase, values-snake_case split, and it keeps a
collection (`temperature_readings`) visually distinct from the unit it is
built on (`Machine`).

It also resolves a divergence in the source material: `proposal.md` writes
stores lowercase (`people`, `registrations`), while `iiot.md` and the
committed example write them PascalCase (`Machines`, `TemperatureReadings`).
The convention here is snake_case, and the example
`docs/examples/college-stores.mensura` is aligned to it.

### Why not kebab-case

Identifiers follow UAX#31 (see `crates/mensura-syntax/src/lexer.rs`), where
`-` is not an identifier character: `temperature-readings` lexes as
`temperature` minus `readings`.  So the lowercase, multi-word form must be
snake_case.  Kebab-case appears only on the wire (REST paths, MQTT topics),
where names are strings, never identifiers.

## What is checked

Any identifier the lexer accepts (UAX#31, `crates/mensura-syntax/src/lexer.rs`)
is a valid name for any declaration, whatever its case.  A field may carry
its data file's header (`Temp`, `PatientID`), so loading an exported file
needs no bindings entry for headers that are valid identifiers, and a
program may name a quantity `X` or a target `y`.  The resolver
(`crates/mensura-types/src/resolve/naming.rs`) checks four things instead,
and collects each diagnostic alongside the others rather than failing
fast.

- **The `__` prefix is reserved** for the toolchain.  That is a
  reservation, not a case rule.
- **Tables are distinct regardless of case.**  Two names in the table
  namespace (stores, registries, views, and partitions, whose name
  prefixes its parts') that are equal under Unicode default case folding
  are an error, reported at the later declaration.  A table's name is its
  database name, which SQLite compares without regard to case and
  Postgres folds when unquoted, and its file name under `--data` and
  `--out`, on file systems that may ignore case.
- **Columns are distinct regardless of case.**  Two columns of one table,
  after a compound key is flattened to dotted names, that are equal under
  the same folding are an error.  This covers a store's key and declared
  attributes, the literal attributes of a shape, and the columns a view
  computes.
- **Type names do not shadow.**  A name in type position is looked up in
  order: parameter, base dimension, built-in type, enum, unit.  So a
  user-declared unit, shape, enum, or dimension alias may not be named
  like a built-in type (`int`, `real`, `text`, `bool`, `date`, `instant`,
  `datetime`, the retired `string`) or a base dimension, and no two of
  them may share a name across those namespaces (a unit and an enum both
  named `Status` is an error).  A `Unit` shape parameter or an alias
  parameter may not be named like a built-in either.

Folding is the Unicode default (full) case folding, so `straße` and
`STRASSE` are one table.  Two spellings that differ only in case are
reported in a message that names both.

A tool may suggest the convention (an editor hint, a future lint), but
it never fails a build over it, and the compiler emits no warning: a
warning on every `Temp` field would be noise on exactly the programs that
carry their data's names.  Code that ignores the convention loses the
spelling cue that tells a type from a term; positions still tell them
apart, and the editor's highlighting classifies a name by what it
resolves to, not by its case.

## Transport name-translation

A surface or field has one canonical Mensura name.  Each transport projects
it with that transport's idiom; the projection is deterministic.  A
projection must also be injective over a program's names, so that two names
never meet on one wire name.

| Surface | Type names | Field / resource names |
|---|---|---|
| Canonical (Mensura) | PascalCase by convention | snake_case by convention |
| REST | (paths only) | kebab-case path segment |
| GraphQL | PascalCase type | camelCase field |
| gRPC / protobuf | PascalCase message, service, RPC | snake_case field |
| MQTT | (topics only) | kebab-case topic segment |
| Permission scope | (n/a) | kebab-case resource |

Worked example, for a `registry temperature_readings` with a `machine` field:

- REST: `POST /temperature-readings`, resource `machine`.
- GraphQL: query field `temperatureReadings`, field `machine`.
- gRPC: message `TemperatureReadings`, field `machine`.
- MQTT: topic segment `temperature-readings`.
- Permission scope: `read:temperature-readings`, `write:temperature-readings`.

Each of these is a pure function of the canonical name, so the compiler can
generate every wire name.  The kebab-case projection (`_` to `-`) is
bijective whatever the case, since identifiers never contain `-`, and the
check that tables are distinct regardless of case covers the wires that
ignore case; it needs nothing more.  A projection that is not injective
must check its own image: camelCase sends both `foo_bar` and `fooBar` to
`fooBar`, so a transport that projects to camelCase (GraphQL, not
implemented) rejects a program in which two names project to the same wire
name.

Permission scopes are a wire form too, not a special case: a scope appears in
IdP-issued tokens and OAuth scope strings, so its resource half uses the same
kebab-case as a REST path.  Mensura maps a scope back to its `store` or
`registry` by the inverse (`-` to `_`); the mapping is bijective because
identifiers never contain `-`.  See `docs/decisions/0005-identity-and-authorization.md` for how scopes
are auto-derived from resources.
