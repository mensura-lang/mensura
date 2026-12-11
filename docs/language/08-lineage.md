# Lineage and the disjointness check

This document specifies **lineage** and the **disjointness** property it
carries.  It is a proposal: the design content is firm, the surface syntax is
preliminary, in the same spirit as `07-pipelines.md`.  It is written against
the qualifier mechanism of `docs/decisions/0004-qualifier-mechanism.md`:
lineage is a standard-library qualifier, and disjointness is its first worked
**constraint hook**.

The ROADMAP names this document `05-lineage.md` in its planning list; the
actual `docs/language/` sequence has since filled `05` with
`naming-and-casing.md`, so the lineage document lands here at `08`.

The M0 freeze (`09-typing-reference.md`) tracks disjointness with a **lineage
hierarchy** (a tag tree, decided structurally), its section 9.  The
**predicate-region elaboration** specified below (the symbolic key-predicate
region, the linear-arithmetic decidable fragment, and the full
`disjointness_check` / `@disjoint_partition` surface) is deferred; in the frozen
core, `assert` / `assume` cover anything the hierarchy cannot decide.

## What this document adds

`07-pipelines.md` makes two properties first-class beyond plain content:
**cardinality** and **completeness**.  Each is a *tracked fact*: every
operation states how it transforms the fact, the fact is *established* by a
mechanism or a check or an annotation, and a downstream operation *demands*
it.  Completeness is the template (`07-pipelines.md`, "What a pipeline
tracks" and "Completeness: establish, clear, consume"):

- established by mechanism (`registry` is complete by construction at its
  own key), by a source annotation (`@complete_over(col)`), or by fiat
  (`assume { complete }`);
- preserved by row-wise Tier A operations, re-derived at the key moves
  (cleared by a genuine `demote`,
  `docs/decisions/0035-completeness-cleared-by-demote.md`), and
  *demanded* (consumed) by a reducing `map_bags`
  (`docs/decisions/0023-completeness-consumed-by-the-reducer.md`; `pivot`'s
  former demand is dissolved by
  `docs/decisions/0020-reshape-as-a-true-inverse-pair.md`);
- relaxable by `assume { ... }` when the obligation cannot be discharged.

This document gives **disjointness** the same surface.  Disjointness is the
precondition for not leaking across a split, and it is the fact that licenses
leak-free validation, which is the correctness goal of the whole language.
`07-pipelines.md` (the `split` / `union` entry) already places it in the
lineage qualifier rather than in the algebra; what follows is the operational
account of how that fact is established, propagated, demanded, and assumed.

## Disjointness is a relation, tracked through a unary state

Completeness is a unary fact about one table (`complete_over(k)`).
Disjointness is a relation between *two* tables: in the formalization
(`formal/Mensura/Core/Defs.lean`; blueprint node `def:disjoint`, the
book's `def:disjoint-tables`),

```
Disjoint T0 T1  :=  forall k, T0.rows k = 0  or  T1.rows k = 0
```

at every key at least one side is empty.  A relation seems unlike a unary
property, but completeness already backs a *relational* guarantee (a partition
over a key) from a *unary* fact consumed by a downstream operation.
Disjointness works the same way once it is given a unary carrier:

> each table carries a **lineage region**, the set of keys at which it is
> present (its support), tracked symbolically as a predicate over the key.
> Two tables are disjoint when their regions are provably non-overlapping.

The region is the qualifier state (ADR 0004's "structural value", an
accumulating value the framework supports, line 46).  Operations move the
region; a binary **constraint hook** at the point of use checks two regions
for disjointness.  This is exactly the unary-state / binary-check shape that
completeness already uses, so disjointness is first-class in the same sense,
not a fourth slot in the table type.

## Establishing disjointness

A disjointness fact enters a program in one of four ways, mirroring
completeness.

**By mechanism: `split`.**  `split |k| pred` routes each entity wholly to one
side of a pair by a predicate over the key.  The two halves carry the regions
`R and pred` and `R and not pred`, which are disjoint because the predicates
are mutually exclusive.  This is disjointness *by construction*: the
formalization proves it as `split_disjoint` (`Core/Defs.lean`), the
companion of `union_split` (union undoes split).  `split` is to disjointness what `registry`
is to completeness, the mechanism that needs no further discharge.

```
let (train, test) = data |> split |k| hash k < threshold
// train : disjoint from test, established here
```

**By check: `disjointness_check`.**  When two tables arrive without a shared
`split` ancestor, a check stage establishes the fact locally:

```
(cohort_a, cohort_b)
|> disjointness_check { assert disjoint_on patient_id }
|> union
```

Each `assert` is a boolean expression over the two regions; together they
witness that the supports do not overlap, and a false one fails the run.
The fact must hold where it is consumed, so the check is placed ahead of
the consuming operation.  The surface of the check itself (in particular whether
`disjoint_on` must name an identity/key column, and how its assertion language
relates to the key-predicate region) is deferred; see the open questions.

**By annotation: `@disjoint_partition`.**  A source store may declare that it
is one block of a named partition, establishing the fact globally so no
per-use check is needed:

```
@disjoint_partition(cohort, block = "2024")  store enrollments_2024 ...
@disjoint_partition(cohort, block = "2025")  store enrollments_2025 ...
// two blocks of the same partition are disjoint by declaration
```

This is the disjointness counterpart of `@complete_over(col)`; like it, the
annotation lands with the annotation family (`@audited`, `@versioned`, ...),
so this document names it but does not fix its grammar.

**By assumption: `assume`.**  `assume { ... }` admits a disjointness obligation
by fiat, locally and visibly, when it cannot be discharged.  External data
whose provenance the type system cannot see is the common case (see
Decidability below).

## Propagating disjointness through the primitives

A table's region is moved by every operation, so a disjointness fact
established upstream survives, strengthens, or is lost downstream.  In the
formalization this is the `PreservesDisjoint` predicate (`Core/Defs.lean`,
`def`): an operation preserves disjointness when it sends disjoint inputs to
disjoint outputs.  `SplitSafe` is exactly `PreservesDisjoint and
SplitInvariant`, and split-safe operations compose (`SplitSafe.comp`), so a
Tier A pipeline carries a disjointness fact end to end.  Per primitive:

| operation | effect on the region | disjointness | theorem |
| --- | --- | --- | --- |
| `flat_map` | key-preserving, support can only shrink | preserved | `map_preservesDisjoint` |
| `flat_map` as filter (ADR 0015) | region narrows to `R and q` | preserved (strengthened) | `map_preservesDisjoint` |
| `map_bags` | one output key per input key | preserved | `fiberMap_splitSafe` |
| `promote` | key refines, support splits | preserved | `promote_preservesDisjoint` |
| `lookup` / `lookup_total` | fixed-right, key-preserving | preserved | `lookup_preservesDisjoint`, `lookupTotal_preservesDisjoint` |
| `unpivot` | names move into the key | preserved | `unpivotDrop_preservesDisjoint` |
| `split` | region splits by `pred` / `not pred` | established | `split_disjoint` |
| `union` | regions union | weakened (see below) | `union_disjoint_iff` |
| `demote` | key coarsens, rows merge | **not preserved** | `demote_not_preservesDisjoint` |
| `pivot` | names leave the key | not preserved | `pivot_not_splitInvariant` |

**`split` refines.**  As above, `split` is the establishing mechanism; in
region terms it cuts `R` into two exclusive sub-regions.

**`union` unions, hence weakens.**  `(a, b) |> union` has region `R_a or R_b`.
For the result to stay disjoint from a third table `c`, *both* `a` and `b`
must have been disjoint from `c`:

```
Disjoint (union a b) c   iff   Disjoint a c  and  Disjoint b c
```

(proved as `union_disjoint_iff` in `Core/Defs.lean`, a direct consequence of the
`union` and `Disjoint` definitions).  So merging can only *grow* a
region and therefore only *lose* disjointness facts: binding in a table that
overlaps `c` destroys `Disjoint _ c`.  This is the precise content of "the
property is changed by merge".  A table with no tags (a store, or anything
past a `demote`) is known disjoint from nothing, so a union with it has no
tags either: `(test, data) |> union` is not disjoint from `train`.  `dense`
merges its population's tags the same way, since a filled row is a
population key.  Note that `union` itself is total and always
split-safe (`07-pipelines.md`, the `split` / `union` entry); disjointness is
not a precondition for `union` to be defined, it is a fact `union` consumes
when two halves are recombined and a guarantee (`card <= 1`) that disjoint
inputs buy.

**`demote` and `pivot` break it.**  These are the key-changing
operations, and they are exactly where disjointness is lost.  `demote`
drops a key component, merging rows that a split had separated by that
component; the formalization proves the underlying `project` does not preserve
disjointness (`demote_not_preservesDisjoint`), which is why the rekeying
entry of `07-pipelines.md` already cites that theorem for `demote`.
`pivot` is not even split-invariant (`pivot_not_splitInvariant`).
Past one of these, an upstream disjointness fact no longer holds over the new
key and must be re-established (by a check) or assumed.

## Demanding disjointness

A disjointness fact is *consumed* by an operation that is only leak-free over
disjoint inputs, the way a reducing `map_bags` consumes a completeness fact
(ADR 0023).  Two sites consume it:

- The learning and validation operations (model `fit` on a table `A`,
  `evaluate`/`predict` on a table `B`) demand a split `S` at which `B`'s
  rows lie on one side, disjoint from `A`, and `A` is **confined** to the
  other (the next section), so that a metric computed on the evaluation
  table is not contaminated by the training table.  The demand is
  asymmetric: `B` may depend on `A`'s side, since applying statistics
  fitted on the training side is what a fitted model does, but `A` may not
  depend on `B`'s (`docs/decisions/0048-reach-and-self-derived-lookups.md`
  decision 4).  These operations are not yet specified in the algebra
  documents; when they are, this demand is their defining precondition,
  the direct analogue of the reducer's completeness demand.  The
  `partition` item makes the demand before then: a named partition
  declares which part may read which, and a view in a part is confined
  to it and has no rows outside it (the next section, "Partitions and a
  view's part").
- `union` consumes a disjointness fact to *preserve* a cardinality guarantee:
  binding disjoint inputs keeps `singletons`, binding overlapping inputs
  raises the bound to `bag` (`07-pipelines.md`, the `split` / `union` entry).

An operation that demands disjointness type-checks only when the fact is in
scope, established by one of the four mechanisms above and propagated, intact,
to the point of use.

## Confinement

Disjointness catches a key that lands on both sides of a split.  It does
not catch the most common leak in practice, in which no key is shared at
all: a statistic computed from the whole table, joined back, and then
split.

```mensura
view cohort_mean {
  patients |> demote id
           |> assume { complete }
           |> map_bags |k, b| (.total_age = bag.sum b.age)
}

view features {
  let (train, test) = patients |> lookup cohort_mean |k, r| (.cohort = k.cohort)
                               |> split |k| k.id < 500;
  train
}
```

`train` and `test` are disjoint, yet every training row carries a value
computed from test patients' ages.  The fact that sees this is **reach**
(ADR 0048), a qualifier beside lineage.  Lineage records which splits a
table's *rows* passed through, and is rightly dropped at `demote`; reach
records which splits its *values* were computed from, and must survive
`demote`, since that is how a statistic is built.  A table is confined to
a side of a split when its values depend on that side's rows only.

- **Established.**  A store touches no split.  A `split` confines each
  side to itself when its predicate reads only key fields carried
  unchanged from a store, unless a self-derived lookup upstream gathered
  values across the predicate: then both sides touch both.  A predicate
  over a computed key field (a window start, an unpivoted name) confines
  nothing: a sliding window puts the same reading on both sides.
- **Exact, not a ban.**  A lookup against a statistic built from the same
  table by `demote` to the lookup key and a per-key reduction is leak-free
  on every split whose predicate reads only that key
  (`lookup_demote_aggregate_split` in `formal/Mensura/SelfLookup.lean`).
  Splitting the example by `k.cohort` instead confines each side, and a
  statistic fitted on `train` stays confined to `train`.
- **Propagated.**  Unary stages carry it, and `union` and the two-input
  stages (`lookup`, `lookup_total`, `dense`) merge it.  An input that
  shares a store with a split's input but does not descend from the split
  depends on both of its sides, so merging it makes the result touch both:
  a side unioned with the unsplit store is not confined, and neither is a
  statistic computed upstream of the split and looked up into one side.
  The exception is a statistic aligned with the split, looked up into a
  side whose rows all lie on it; a union with a foreign table keeps the
  confinement but not that last fact.  Aligned means that the statistic
  keeps in its key, carried unchanged from the store, every field the
  predicate reads, and that the lookup's key record copies each of them
  from the reading row (`.year = k.year`), whatever its other labels
  (`docs/decisions/0066-aligned-lookup-key-records.md`): a matched row
  then has the reader's values at those fields, so it lies on the
  reader's side and was computed from that side's rows only.  A store a table reads only for
  values, through a lookup, is cut by no split of that table's rows, so
  a statistic reading one is not aligned with any split, and a union
  that puts such a store's rows beside the table makes every split of
  the result touch both sides.  `dense` fills a slot with its
  population's key, so a key field stays intact past it only if the
  population's is.
- **Claimed.**  `assume { confined }`, directly after the `split`, asserts
  what the checker cannot derive.

Building and splitting a contaminated table is not an error, and
recombining its sides is the identity.  A confinement failure is an
error where a table demands confinement: at the output of a view in a
partition's part (next section), and later at the learning operations.  The ADR has the full rules, and
`formal/Mensura/ReachSound.lean` proves them sound for every pipeline:
a confined table is the same whatever the other side's rows are.  The
field-level part, which fields are intact and which groups align, is
mechanized too, over pipelines with named fields
(`formal/Mensura/ReachFields.lean`), for every operator, with `dense`'s
population keyed by the residual fields themselves rather than through
a unit reference.

## Partitions and a view's part

A `split` is anonymous and local to one view, so a training view and an
evaluation view written separately cannot be related.  A `partition`
item names a division of a source into parts, with the **flow** saying
which part may read which
(`docs/decisions/0050-partitions-and-required-flow.md`):

```mensura
partition by_patient {
  source { patients }
  parts {
    train { |k| k.id < 500 }
    test  { otherwise }
  }
  flow { train -> test }
}
```

- A row belongs to the first part whose predicate holds; the last part
  is `otherwise`, so every row belongs to exactly one part.
- `p -> q` lets a table of part `q` depend on rows of part `p`.  The flow
  must be acyclic and transitively closed, and is always written;
  `flow { }` isolates every part.
- A part is read as a source, `by_patient.train`.  It is a side of a
  split under the partition's one identity, so lineage, reach, and every
  view that reads the part, directly or through another view, agree on
  it.
- The first implementation admits exactly two parts.  More come from
  nesting: a partition whose source is a view of another's part, as
  train and validation inside the `dev` part of a `dev`/`test`
  partition.

A view is **in** a part when it stands in for that part.  Being in `P.p`
demands two things of the view's output, both decided by reach:

- **Confined to `p`**: its values depend on no row of a part that does
  not flow into `p`.  Every part the table touches at `P` is `p` or
  flows into it; a table that reads `P`'s source outside its parts
  touches every part.
- **No row outside `p`**: every row comes from `p`, or from a table
  whose rows are not `P`'s source's.  Decided by the part reach's
  support record names: established by the partition, kept by unary
  stages and the left of a lookup, lost by a `union` or `dense` that
  brings rows of another part.  The record is read without its field
  condition, so a statistic demoted past the predicate's fields is still
  in the part it was fitted on.

The part is written `view f in P.p`, or inferred: a view whose rows all
come from one part, by the support record, is in that part.  A view over
the partition's source, or one mixing rows of two parts, is in no part
and demands nothing; reading the source rather than a part is how a
descriptive table says it stands in for none.  The written form is
needed where the rows cannot name the part (a per-cohort registry
looking up a training statistic) and to keep a view in its part against
an edit that mixes in other rows.  A failed demand is a compile error,
labelled at the `in` clause or the view's name, and at the stage that
first made the table depend on the other part.

Whether a table's rows still identify entities of the part (the support
record with its field condition, `OnSide` in
`formal/Mensura/ReachFields.lean`) is not demanded of a view: a fitted
statistic's rows do not, by design.  It is the precondition of the
operations that evaluate on rows
(`docs/decisions/0050-partitions-and-required-flow.md`).

## Decidability and the key-change cliff

The constraint hook reduces to **predicate disjointness**: are the two
regions' guard predicates jointly unsatisfiable?  This has a decidable
fragment, linear arithmetic over numeric key fields, and falls back to
`assume` outside it (ROADMAP, "Implementation choices": "Predicate
disjointness has a decidable fragment ... and falls back to `assume`").
`split` predicates and `@disjoint_partition` blocks sit inside the decidable
fragment by construction.

The hard case is the key-change cliff: after `demote`, a join that changes
the unit, or a `pivot`, a region expressed over the old key no longer
denotes the same entities, so the solver cannot transport the fact.  Modeling
disjointness as a *check* (rather than a monolithic solver over full lineage
trees) is what lets the language degrade gracefully here: the fact simply
falls out of scope, and the program re-establishes it with a
`disjointness_check` or relaxes it with `assume`, locally and visibly, instead
of the whole solver entering an undecidable fragment.  This is the concrete
shape of the decidability worry ADR 0004 flags (open question on decidability
bounds, and the consequence that the lineage hook "becomes load-bearing and
must be specified carefully").

## Worked examples

**Train/test, the canonical leak-free pipeline.**

```
let (train, test) = enrollments |> split |k| hash k < 0.8
                                 // Disjoint train test  (split_disjoint)
let model         = train |> fit logistic_regression
let score         = test  |> evaluate model
                                 // demands Disjoint train test, in scope: ok
```

The fact established by `split` is carried, unchanged, by `fit` (key
preserving) and demanded by `evaluate`.  No annotation or check is needed; the
mechanism discharged it.

**Recombining safely, then losing the fact.**

```
let folds = data |> split |k| hash k < 0.5      // (a, b), disjoint
let all   = folds |> union                       // region a or b; Disjoint _ c
                                                // now requires both a,b vs c
let coarse = all |> demote region           // key changes: fact dropped
let safe   = (coarse, holdout)
             |> disjointness_check { assert disjoint_on student_id }
             |> evaluate model                  // re-established before use
```

`union` unions the regions, `demote` drops the fact at the key change, and
a `disjointness_check` re-establishes it over the new key before `evaluate`
consumes it.

**External sources, assert or assume.**

```
@disjoint_partition(cohort, block = "site_a")  store site_a ...
@disjoint_partition(cohort, block = "site_b")  store site_b ...
let combined = (site_a, site_b) |> union         // disjoint by declaration

store vendor_extract ...                         // opaque provenance
let merged = (combined, vendor_extract)
             |> assume { disjoint_on subject_id } // no proof available
             |> union
```

Two declared blocks of one partition are disjoint without a check; an opaque
external store carries no region the solver can compare, so its disjointness
must be asserted (if it shares a checkable key) or assumed.

## Relation to ADR 0004

This document is the first concrete instance of a lineage qualifier built from
the ADR 0004 framework, and disjointness is its constraint hook:

- **State space**: the lineage region, a key predicate (ADR 0004's structural
  value).
- **Propagation rules**: `preserve` for the key-preserving Tier A operations,
  `accumulate`/union for `union`, a refining rule for `split`, and *drop* at the
  key-changing operations, each backed by a `PreservesDisjoint` theorem (or its
  refutation) in `formal/Mensura/`.
- **Constraint hook**: predicate disjointness at the consuming operations, with
  the uniform `assume` escape.

Specifying disjointness this way de-risks ADR 0004 rather than competing with
it: the ADR notes that "the lineage disjointness solver moves from being a core
feature to being a `std::lineage` constraint hook" and that "the hook interface
becomes load-bearing and must be specified carefully".  The establish /
propagate / demand / assume surface above is that specification, exercised on
the one hook the ADR singles out.

## Open questions and proof obligations

- **`union` weakening lemma** (discharged).  `Disjoint (union a b) c  iff
  Disjoint a c and Disjoint b c` is proved as `union_disjoint_iff` in
  `formal/Mensura/Core/Defs.lean`, backing the propagation rule for `union`.
- **Region re-expression across key changes.**  Whether any key change admits a
  sound automatic transport of the region (rather than always dropping the
  fact) is open; the safe default specified here is to drop and re-establish.
- **`fit`/`evaluate` typing.**  The learning operations that *demand*
  disjointness are not yet specified; their typing rules belong in a future
  operations document and should cite this one for the demanded fact.
- **`disjointness_check` surface and the key it checks** (deferred).  The check
  is sketched here (`disjointness_check { assert disjoint_on <col> }`) but not
  worked out.  The open design point: the lineage region is a predicate over
  the *key*, yet `disjoint_on` names a column that need not be the key.  A
  future round must settle whether `disjoint_on` requires an identity/key
  column (so the check reduces to predicate disjointness over the region), or
  whether the region generalizes to non-key supports, and how the assertion
  language inside the block (`disjoint_on`, and any region combinators) is
  defined.  Until then the check reads as established-by-assertion, like
  `assume`, but with a column named.
- **Naming** (settled: "disjointness").  This document, and the term going
  forward, use "disjointness", matching `Core/Defs.lean`'s `Disjoint`.  The earlier
  working-branch spelling "disjointedness" is dropped.  (The ADR 0004
  "qualifier" naming question is separate and still open.)
