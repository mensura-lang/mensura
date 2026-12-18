# Views

A view is a named, materialized table defined by a pipeline.  Where a `store`
holds observations that arrive from outside, a view holds rows that are
*computed* from other tables by the algebra of `07-pipelines.md`.  It is the
first declaration site that **hosts a pipeline**: the open question that
`07-pipelines.md` and `docs/decisions/0009-pipeline-surface.md` left under
"hosting".

This document defines the view declaration and the typing obligations at its
boundary.  The pipeline operations themselves are specified in
`07-pipelines.md`, the expression sublanguage they are built from in
`06-expressions.md`, and the consolidated typing rules in
`09-typing-reference.md`; this document adds only the surface that names a
pipeline and gives it a place to run.

The syntax shown is preliminary, like the rest of the language docs at this
stage; the design content is not.

## What a view is

A view is a derived table with a name.  It reads from one or more sources
(stores, registries, and other views), applies a pipeline, and is materialized so the
result can be queried like a store.  Three things follow from "derived by a
pipeline":

- **Its content is computed, not declared.**  A store enumerates its columns in
  an `attr` block; a view does not.  The view's schema, its key columns,
  and its non-key columns are whatever the pipeline produces.  A view
  therefore has no `attr` block.
- **Its properties are derived from mechanism.**  This is overview pillar 7
  applied to a derived table: just as a `store` fixes its sampling and lineage
  by the act of declaring it, a view fixes its tracked properties by the
  pipeline that defines it.  The programmer does not choose them; the algebra
  computes them.
- **It is a resource, not a type.**  A view is materialized and queried over a
  wire, exactly as a store is (`docs/decisions/0006-transport-agnostic-surface.md`),
  so its name follows the term convention, **snake_case**, like `store` and
  `registry` (`05-naming-and-casing.md`).  The convention is style; what
  the compiler checks is that no two tables share a name regardless of
  case.

## Surface form

A view declaration is the word `view`, a name, an optional shape
conformance clause, and a **block** that hosts the pipeline:

```mensura
view feature_window : Tabular[Machine] {
  let base = readings |> promote machine;
  base |> map_bags |k, b| (.temp_mean = bag.sum b.temperature / #b, .temp_max = bag.max b.temperature)
}
```

- **The body is a block.**  It is the ordinary statement block of
  `06-expressions.md`: zero or more `let` bindings (to name and reuse
  intermediate tables) and `assert` statements, followed by a trailing
  expression of table type.  That trailing expression is the materialized
  result.  Forking a pipeline is binding a table with `let` and using it twice;
  joining several tables is tupling them for a `union`.  No pipeline-specific
  grammar is introduced: a view body is exactly a block (`04-grammar.md`).
  As in every block, each `let` must be read, and a side of a split that
  is not needed is discarded with `_` (`docs/decisions/0072-value-blocks.md`).
- **`let (a, b)` names the sides of a split.**  A `split` yields a pair, and
  destructuring binds each side to a name
  (`docs/decisions/0047-destructuring-a-split-pair.md`): `let (train, test)
  = data |> split |k| pred`.  The first name is the side where `pred` holds.
  Each name is an ordinary local table carrying its side's lineage tag, so
  the two stay disjoint; `_` discards a side.  The view still ends in a
  single table, which may be either side.  There is no positional
  projection (`parts.0`).
- **Sources resolve by name.**  A bare name in the pipeline (`readings`) refers
  to a store, a registry, or another view in scope, presented to the
  pipeline as a table value.  This is the context model of
  `06-expressions.md`: the site supplies the named tables, the grammar
  stays the same.  A view source is presented with its computed type,
  every qualifier intact, exactly as a `let` binding of its body would be
  ("Reading another view", below).  A part of a `partition` is a source
  too, written `by_patient.train`; a view reading it depends on the
  partition's source (`08-lineage.md`, "Partitions and a view's part").
- **The `in` clause is optional.**  `view f in P.p` places the view in
  part `p` of partition `P`: its values depend only on `p` and the parts
  that flow into it, and none of its rows come from another part of `P`
  or from `P`'s source read directly.  Without it, a view whose rows all
  come from one part is placed in that part.  It precedes the
  conformance clause: `view f in P.p : Shape { ... }`
  (`08-lineage.md`, "Partitions and a view's part").
- **The conformance clause is optional.**  When present, the `:` clause claims
  one or more shapes the view's *output* must satisfy, with the same meaning and
  the same check as a store's `:` clause (`03-shapes.md`, "Conformance").

## Properties at the view boundary

A view computes a full `Table<Qs, C>` for its result (`09-typing-reference.md`,
section 1) and that is the view's type.  The pipeline yields the structure `C`,
and all four tracked properties, scoped qualifiers in `Qs`
(`docs/decisions/0013-qualifier-scope-and-the-content-boundary.md`), are threaded
through it and surface on the view:

- **Content** (`C`): the key and non-key columns the pipeline yields, with
  their domains.  This is the pure structure; the qualifiers below describe it.
- **Cardinality** (table-scoped qualifier): `singletons` or `bag`, as the
  pipeline leaves it.  A summarizing view that ends in a single-record
  `map_bags` is `singletons`; a view that ends in a `bag`-shaped stage is
  `bag`.
- **Totality** (column-scoped qualifier): a value is total unless an operation
  made it optional (a `lookup` leaves its added columns optional until a
  `??` discharge restores them; ADR 0010, ADR 0039).
- **Completeness** and **lineage** (table-scoped qualifiers): carried as the
  Tier A operations carry them (`09-typing-reference.md`, sections 8 and 9).

A view is **not** forced to any particular cardinality.  It is a general
materialized table: `bag` results are admitted.  This is the deliberate point
where a view differs from the unit boundary of
`docs/decisions/0001-unit-as-identity-discipline.md`: that 0-or-1 rule binds
anything *promising a tabulation of a unit*, and a view promises no such thing.
A view with no conformance clause carries whatever cardinality the pipeline
computes; a shape claim, however, now constrains it (next section,
`docs/decisions/0022-observations-as-bags-declared-store-cardinality.md`
amending `docs/decisions/0012-view-hosting.md`).

A `store` and a `registry` default to strictly 0-or-1 at their boundary
(ADR 0001): they promise a tabulation of a unit, so the unit's identity
discipline binds them.  A store of genuinely recurring observations may
instead declare `bag` cardinality with `attr*` blocks, keyed by the entity
the observations are about (ADR 0022, `02-stores.md`); an *accidental*
duplicate at a plain store remains the sign of a too-coarse unit that wants
a finer key.

## Constraining a view with a shape

The optional `: Shape` clause is the one structural constraint a view may
carry.  It constrains the view's output **content** and, through the
shape's `attr` / `attr*` blocks, its **cardinality** (ADR 0022, resolving
the deferral of ADR 0012).

- **A unit-fixing shape** such as `Tabular[Machine]` requires the view's output
  to carry `Machine`'s key columns as its key (`03-shapes.md`, "The unit
  clause").
- **A content shape** such as `Named` requires the output to carry the named
  columns, regardless of unit.
- **Cardinality follows the blocks** (`03-shapes.md`): a shape with no
  `attr*` requires the output be `singletons` (the strict reading, so a
  unit-only marker shape such as `Tabular[Machine]` demands it too), and an
  `attr*` shape requires a `bag` output.
- **No clause** leaves the view a free table of whatever shape the pipeline
  produces; nothing beyond the algebra constrains it.

The check is the existing store conformance check, run against the computed
output schema rather than a declared one.  This is the sense in which
"conformance machinery becomes the carrier of table properties"
(`03-shapes.md`, forward references): a shape claim on a view is a check on the
pipeline's result.

## Reading another view

A view may name another view as a source, anywhere it may name a store:
in pipeline position, as a join's right side, or as `dense`'s
population (`docs/decisions/0042-views-reading-views.md`).

```mensura
view daily_counts {
  readings |> window w taken_at (1.0 * si.day) (1.0 * si.day)
           |> demote taken_at
           |> closed
           |> map_bags |k, b| (.n = #b)
}

view busy_days {
  daily_counts |> flat_map |_, r| if r.n > 100 then r else ()
}
```

- **The name reads the computed type.**  `busy_days` sees `daily_counts`
  with every qualifier the pipeline computed: its cardinality, totality,
  completeness, gradings, window facts, and lineage.  Nothing is reset at
  the boundary, so reading a view types exactly as binding its body with
  `let` would.  An `assume` in the upstream body therefore reaches its
  readers too, as it reaches every later stage of its own body.
- **The dependency graph is acyclic.**  A view is computed from its
  sources, so no view may read itself, directly or through other views.
  A cycle is an error, reported at the reference that closes it.
- **Views run in dependency order.**  The checker types each view after
  the views it reads, and `mensura run` materializes them in that order
  (`docs/toolkit/04-processing-layer.md`).  Each view is computed once
  per run, however many views read it.

## Worked examples

**Summarize by an attribute (Tier A throughout).**

```mensura
view machine_temperature : Tabular[Machine] {
  readings
  |> promote machine
  |> map_bags |k, b| (.temp_mean = bag.sum b.temperature / #b, .temp_max = bag.max b.temperature)
}
```

`promote` adds `machine` to the key (content: key grows; cardinality and
completeness preserved); `map_bags` reduces each bag to one record, so the
result is `singletons` per `(..., machine)` key (a fact the pipeline produces,
not one the view imposes).  All Tier A, so it composes safely.  The view claims
`Tabular[Machine]`, so the conformance check confirms the output's key is
`Machine`'s and, since the shape has no `attr*` block, that the output is
`singletons` (ADR 0022), which the `map_bags` supplies.

**Split and re-merge, with a `let` fork.**

```mensura
view full_dataset {
  let parts = data |> split |k| hash k < threshold;
  parts |> union
}
```

`split` yields a disjoint pair, each side carrying a sibling lineage tag; binding
the disjoint pair preserves `singletons` and reconstructs `data` (`union_split`,
`09-typing-reference.md`, section 11).  The view claims no shape, so it is a free
table; its lineage and cardinality are whatever the pipeline computes.

**Name one side of a split.**

```mensura
view training_rows {
  let (train, _) = data |> split |k| hash k < threshold;
  train
}
```

The pattern binds the side where the predicate holds to `train` and
discards the other.  The view materializes one side, with its lineage tag,
so a reader of `training_rows` sees a table disjoint from the other side of
this split (ADR 0047).

**Keep only the rows that matter (filter via `flat_map`).**

```mensura
view attention_needed {
  machines |> flat_map |_, r| if r.status == "degraded" then r else ()
}
```

The key-first `flat_map` body returns the value row `r` when the machine is degraded
and the empty collection `()` otherwise, so it drops the other rows.  The maximum
collection size is 1, so the result stays `singletons`; there is no `filter`
primitive (`09-typing-reference.md`, section 6.1, ADR 0015).

## Scope of this round

This round hosts **Tier A** pipelines in a view, the split-safe kernel that
composes freely and carries the four properties end to end
(`09-typing-reference.md`, section 7).  The following are deferred to their own
rounds, each ahead of the milestone that needs it (`ROADMAP.md`, "specs first"),
and are noted here only so the scope is unambiguous:

- **Enforcing `singletons`** is no longer deferred: a shape claim now
  constrains cardinality through its `attr` / `attr*` blocks (ADR 0022,
  amending ADR 0012), so claiming any all-`attr` shape requires a
  `singletons` output.
- **Tier B inside a view.**  Hosting `demote` and `pivot` in a view
  body, and discharging the reducing `map_bags`'s completeness obligation
  (`@complete_over`, a `registry` source, or `assume`)
  at the hosting site (`09-typing-reference.md`, section 8; `demote`
  demands nothing itself and a genuine coarsening clears the fact,
  ADR 0023 as amended by ADR 0035, and `pivot` carries no obligation,
  ADR 0020).
- **Lineage-demanding sites.**  The learning operations (`fit`/`evaluate`) that
  *consume* disjointness when fed two views (`09-typing-reference.md`, section
  9, deferred ledger).
- **Streaming and refresh.**  `window` and `closed` have landed and are
  hostable in a view like any other Tier A stage (`07-pipelines.md`); a
  windowed view's completeness comes from `closed` by mechanism, so it
  needs no discharge at the hosting site.  `last` has landed too, on
  the reducing side: like any reducer it consumes a completeness fact at
  the hosting site.  What remains deferred is per-window sampling
  inference and `on_change` reactive refresh of a view (M5).
- **Serving.**  The query and subscription surface a view exposes over a wire,
  and its authorization (M7, `docs/decisions/0006-transport-agnostic-surface.md`,
  `docs/decisions/0005-identity-and-authorization.md`).
- **Materialization at runtime.**  How `mensura run` computes a view over the
  storage backend (the DBSP-style processing layer, M2,
  `docs/toolkit/04-processing-layer.md`); this document fixes the surface and
  the typing, not the execution.

## Forward references

- The hosted operations and their per-operation property rules are in
  `07-pipelines.md`; the consolidated rules and the `Table<Qs, C>` type are in
  `09-typing-reference.md`.
- The grammar production for `view` is in `04-grammar.md`; the decision and its
  alternatives are in `docs/decisions/0012-view-hosting.md`.
- `registry` (the process variant of a store) is a sibling declaration site
  that also feeds pipelines, specified in `13-registries.md`.  A view reads
  a registry exactly as it reads a store, and inherits its completeness
  fact at the registry's own key.  (`device` is not coming: ADR 0005
  eliminated it in favour of roles, `auth {}`, and `registry`.)
