# 0081: Casing is a style convention, not a compile error

## Status

Accepted, and implemented in the same pull request: the resolver's case
check is gone, and the checks of decisions 3 to 5 replace it
(`crates/mensura-types/src/resolve/naming.rs`).  Decision 6 has no
transport to apply to yet.  Amends `docs/language/05-naming-and-casing.md`: the
PascalCase and snake_case convention stays, but the compiler stops
enforcing it.  Amends `0026-dimensional-physical-units.md` decision 8
(a dimension alias is lowercase, its parameter PascalCase) and opens
the SI-symbol question that `0028-standard-library-si.md` closed by the
casing rule.

## Context

Every declared name must today be in its class's case: units, shapes,
enums, `Unit` parameters, and alias parameters PascalCase; stores,
registries, views, partitions and their parts, attributes, `text`
parameters, imports, and `let` bindings snake_case.  A name in the
wrong case is a resolution error
(`crates/mensura-types/src/resolve/naming.rs`).

The parser does not depend on case: the lexer has no keywords and the
parser matches by position.  The rule earns its place downstream, by
three side effects:

1. **No collisions that ignore case.**  SQLite identifiers are
   case-insensitive, Postgres folds unquoted ones to lowercase, and
   `--data` and `--out` read and write `<store>.csv` and `<view>.csv`
   on file systems that may ignore case.  Because snake_case forbids
   uppercase, two table names or two columns of one table cannot differ
   only in case.
2. **No silent shadowing at the type level.**  A name in type position
   is looked up in order: parameter, base dimension, built-in type,
   enum, unit.  Because built-ins are lowercase and user types are
   PascalCase, a user declaration can never be hidden by a built-in;
   a unit named `real` or an enum named `time` is impossible.
3. **Wire names.**  `05-naming-and-casing.md` argues that
   enforcement makes every wire projection a function of the name.
   The scope and path mapping (`_` to `-`) is bijective whatever the
   case, since identifiers never contain `-`.  A camelCase projection
   (GraphQL, not implemented) is not injective without the rule:
   `foo_bar` and `fooBar` both project to `fooBar`.

The rule also costs, in the places users meet it first:

- **Data headers.**  Exported files have headers like `Temp` and
  `PatientID`.  Today each such field needs a snake_case name and a
  bindings-file entry before the first run.
- **Domain notation.**  `si` cannot bind `A`, `K`, `N`, `Pa`, or `Hz`,
  and a modeller cannot write `X` or `y`.
- **It is already partial.**  A name with no cased characters (`温度`)
  passes in every position, so "every name is in a known case" does
  not hold today.

The side effects are what the language needs; the rule is a proxy for
them.  This ADR states them directly and drops the proxy.

## Decision

1. **Casing is not checked.**  Any identifier the lexer accepts is a
   valid name for any declaration.  The resolver's case check and its
   diagnostics are removed.  The `__` prefix stays reserved for the
   toolchain; that is a reservation, not a case rule.

2. **The convention stays, as style.**  `05-naming-and-casing.md` keeps
   the PascalCase types and snake_case terms split as the recommended
   style, and the book, examples, and standard library follow it.  A
   tool may suggest it (an editor hint, a future lint), but never fails
   a build over it.

3. **Tables are distinct regardless of case.**  Two names in the table
   namespace (stores, registries, and views) that are equal under
   Unicode default case folding are an error, reported at the second
   declaration.  This replaces side effect 1 for tables, their database
   names, their file names, and their wire names.

4. **Columns are distinct regardless of case.**  Two columns of one
   table, after a compound key is flattened to dotted names, that are
   equal under the same folding are an error.  This covers declared
   attributes and the columns a view computes.

5. **Type-level names do not shadow.**  A user-declared unit, shape,
   enum, or dimension alias may not be named like a built-in type
   (`int`, `real`, `text`, `bool`, `date`, `instant`, `datetime`, the
   retired `string`) or a base dimension, and no two of them may share
   a name across their namespaces.  A `Unit` shape parameter or an
   alias parameter may not be named like any of these either.  This replaces side effect 2
   with an explicit rule.  Today it holds only for dimension aliases
   (0026 decision 8), and only by the case split for the rest.

6. **Wire projections check their own image.**  A transport whose name
   projection is not injective (a camelCase projection) must reject a
   program in which two names project to the same wire name.  The HTTP
   projection, `_` to `-`, stays bijective and needs no check beyond
   decision 3.

## Consequences

- A field may carry its header's name (`Temp`), so the common case of
  loading an exported file needs no bindings entry for headers that
  are valid identifiers.  Headers with spaces or `-` still need one.
- `si` may bind its uppercase symbols.  Whether it does is left to a
  follow-up on `0028-standard-library-si.md`.
- Existing programs keep compiling, with one exception: decisions 3
  and 4 hold for every program the old rule accepted, but decision 5
  newly rejects two type-level declarations that share a name across
  namespaces (a unit and an enum both named `Status`), which the old
  rule allowed.
- The book's syntax reference says the convention is a recommendation,
  and the guide pages stop calling it an error.
- Removing the rule removes a cue: a reader can no longer tell a type
  from a term by its spelling in code that ignores the convention.
  Positions still tell them apart, and the editor's highlighting
  classifies names by what they resolve to, not by case.

## Alternatives considered

- **Keep enforcement.**  Rejected: it taxes the first contact with real
  data and with physical-unit notation, to buy guarantees the
  decisions above give directly.
- **Relax only attributes and `let` bindings, keep types PascalCase.**
  The narrower change from the earlier discussion.  Rejected as a
  half-measure: it keeps a hard rule whose only remaining job, telling
  types from terms by spelling, is a style matter, and a rule that
  applies to some declarations but not others is harder to explain
  than none.
- **Make it a compiler warning.**  Rejected: a warning on every
  `Temp` field is noise on exactly the programs the change is meant to
  help, and warnings tend to be either ignored or promoted to errors.
  A suggestion belongs in a lint or the editor.
