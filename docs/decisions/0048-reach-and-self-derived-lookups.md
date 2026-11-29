# 0048: Reach, and lookups against a table's own statistics

## Status

Accepted, and implemented: the `reach` field of `Qualifiers`
(`crates/mensura-types/src/reach.rs`), its propagation in `dispatch_op`,
`assume { confined }` in the checker and the runtime, and the corpus
cases `reach_contaminated_split` and
`assume_confined_away_from_a_split`.  Amended at implementation by the
review recorded under "Amendments at implementation"; the decisions
below are the amended text.  The second of two ADRs that prepare the
language for leak
detection across a `split` (ROADMAP M6, taken ahead of order); it
relies on `docs/decisions/0047-destructuring-a-split-pair.md` to make a
split's sides usable.  Adds a qualifier to `Qs`
(`docs/decisions/0013-qualifier-scope-and-the-content-boundary.md`)
and extends the account of
`docs/language/08-lineage.md`, whose disjointness fact it complements
rather than changes.  Backed by `formal/Mensura/SelfLookup.lean`,
`formal/Mensura/Completeness/BinaryJoins.lean`,
`formal/Mensura/Leak.lean`, and `formal/Mensura/Reach.lean`; the
obligations still open are listed under "Formal status".

## Context

Mensura's account of leakage is disjointness.  `split` establishes that
its two sides share no key, Tier A operations carry the fact, `demote`
and `pivot` drop it, and the learning operations of M6 will demand it
(`08-lineage.md`, "Demanding disjointness").  That catches a key that
lands on both sides.  It does not catch the most common leak in
practice, in which no key is shared at all.  Take a store `patients`
keyed by `(cohort, id)`, with `id` an `int`, and an `age`:

```mensura
view cohort_mean {
  patients |> demote id
           |> assume { complete }
           |> map_bags |k, b| (.mean_age = bag.sum b.age / to_real (#b.age))
}

view features {
  let (train, test) = patients |> lookup cohort_mean (|k, r| k.cohort)
                               |> split |k| k.id < 500;
  train
}
```

`train` and `test` are disjoint: no patient is on both sides.  Yet every
training row carries a mean that was computed from test patients' ages.
This is the "join back a whole-table statistic" leak, and mean
imputation is its everyday form.  `formal/Mensura/Leak.lean` proves it
is not split-invariant (`joinMean_not_splitInvariant`,
`imputeMean_not_splitInvariant`), although `lookup` against a fixed
right table is split-safe (`lookup_splitSafe`).  The failure comes from
the right table, which here is not fixed: it is computed from the same
rows the lookup is applied to.

The checker cannot see this, for two reasons.  `op_join` gives its
result the left table's lineage and ignores the right's.  And lineage
records which splits a table's *rows* passed through, not which rows its
*values* were computed from; it is also dropped at `demote`, which is
exactly how a statistic like `cohort_mean` is built.

The same pipeline is not always a leak.  Split by cohort instead
(`split |k| k.cohort == "north"`) and each side's means come only from
its own cohorts: running the pipeline on the whole and then splitting
gives each side exactly what running it on that side alone would give.
`formal/Mensura/SelfLookup.lean` proves this in general
(`lookup_self_split`, `lookup_demote_aggregate_split`): a lookup
against a statistic built from its own input by `demote` to the lookup
key and a per-key reduction is leak-free on every split whose predicate
reads only the lookup key (an *aligned* split, `Aligned` in
`BinaryJoins.lean`), and `joinMean_not_splitInvariant` is the same
composite on a split that is not aligned.  So the rule can be exact
rather than a blanket ban on self-derived lookups.

## Decision

### 1.  A new fact: reach

Each table type carries a **reach**: what its values were computed
from, at the granularity of splits.  It has three parts.

- **Roots**: the stores and registries the table reads, transitively,
  including through the right side of every lookup.
- **Sides touched**: for each split `S` whose input shares a root with
  the table, the set of `S`'s sides (`{left}`, `{right}`, or both) whose
  rows the table's values depend on.  A table is **confined** to a side
  of `S` when that set is that single side.  A split absent from the map
  is one whose rows the table does not depend on at all.
- **Cross-row groups**: one entry per lookup whose right table shares a
  root with its left table.  Each entry records the key fields of the
  left table along which the right table's values were gathered, or is
  *opaque* when the checker cannot establish such fields.

A table usable as a lookup's right side may also carry a **gather
grade**: it was built from its roots by `demote` to a set of remaining
key fields, followed only by operations that keep a gather
(decision 3).

Alignment compares key fields by name, so the rules also track which
fields are **intact**: a root's key columns, carried unchanged.  A name
alone is not enough.  After `demote cohort`, a `flat_map` that writes
a new value into `cohort`, and `promote cohort`, the key field `cohort`
holds different values under the same name, and a statistic gathered
along the original `cohort` is not aligned with a split that reads the
new one.  A field is intact while only the key moves and the stages
that change no value (`assume`, `completeness_check`) have run since
its root; any other stage that can write an attribute drops every
attribute from the set, and a field that enters the key by `window`,
`unpivot`, or `promote` of a computed column is never intact.

Reach is a qualifier like the others (ADR 0013): it is computed by the
checker and carried across a view boundary by identity (ADR 0042
decision 1).  It is observable in tests; showing it on hover waits for
the language server to gain hover, which it has for no qualifier yet.
It changes no runtime behavior.

**Disjointness and confinement are different facts.**  Disjointness says
two tables share no key.  Confinement says one table's values depend on
no row from the other side of a split.  The leak above is disjoint and
not confined.

### 2.  Where reach is established

- A **store or registry** has itself as its only root, touches no split,
  and has no groups.  Its key fields are intact, and it carries the
  trivial gather over its whole key (the identity is a strict fibre
  map).
- A **`split`** records, under its stage's source position (the same
  identity lineage uses), its input's roots and the key fields its
  predicate reads.  Each side touches only itself at this split,
  provided every cross-row group of the input is aligned with the split
  (its fields include every key field the predicate reads; an opaque
  group is aligned only with a predicate that reads no key field).
  Otherwise both sides touch both sides of the split: the rows are
  separated, but their values are not.  Sides touched at earlier splits
  are carried unchanged.

### 3.  How reach propagates

- **Unary operations** (`flat_map`, `map_bags`, `promote`, `demote`,
  `unpivot`, `pivot`, `window`, `closed`, `last`, `assume`,
  `completeness_check`) carry the roots, the sides touched, and the
  groups, except that a group whose field is no longer intact becomes
  opaque.  A table's values never depend on rows its input did not
  depend on, so unlike lineage, reach survives `demote`; that is what
  makes a statistic fitted on `train` confined to `train`.
- **`union`** unions the roots and the groups, and takes the union of
  the sides touched at each split; a field is intact only if it is
  intact on both sides.  Recombining a split's two sides
  therefore touches both, as it should.
- **`lookup` and `lookup_total`** union the roots, the groups, and the
  sides touched of both inputs, with two adjustments:
  - If the right table shares a root with the left, a cross-row group
    is added.  Its fields are the lookup key's field when the key
    lambda is a single projection `k.f` of a left key field and the
    right table carries a gather grade over that field from those
    roots, and the field is intact on the left; otherwise the group is
    opaque.
  - For each split `S` at which the left table is confined to a side,
    and which the right table does not mention although it shares a
    root with `S`'s input, the right table was computed upstream of `S`
    and so depends on both sides.  The result keeps the left table's
    confinement only if the right table is gathered along `k.f` and
    `S`'s predicate reads only `f`; otherwise the result touches both
    sides of `S`.  This is the "fitted on the whole, applied to one
    side" leak, and the aligned case is the same theorem read from the
    other end.
- **`dense`** has two inputs: its population, a named table that may be
  a view or a split side, decides which rows exist.  It combines like a
  lookup whose right table carries no gather: the roots, groups, and
  sides touched union, a population sharing a root with the input adds
  an opaque group, and the upstream rule above applies with no aligned
  exception.
- **Gather grade.**  Its fields are always the table's intact key
  fields; what the rules decide is whether a table is gathered at all.
  `demote` of a table with no groups establishes a gather, and `demote`
  of a gathered table keeps it at the key it leaves.  `promote` keeps
  it, growing it by an intact promoted field.  `flat_map` and
  `map_bags` keep it (they are strict per-key maps,
  `CommutesAligned.fiberMap`), and so do `assume` and
  `completeness_check`, which change nothing.  Every other operation
  clears it.  Keeping it through the key moves is what lets a
  `demote c |> promote c` round trip restore its source type exactly,
  as ADR 0024 requires of the pair.

A right table that shares no root with the left adds no group and
touches nothing: it is a fixed right table, and `lookup_splitSafe`
applies as before.

### 4.  Who demands confinement

The demand belongs to the learning operations of M6, whose typing this
ADR does not settle.  It fixes the fact they will consume: fitting on a
table `A` and evaluating on a table `B` requires a split `S` at which
`A` is confined to one side and `B`'s rows lie on the other (the
existing lineage disjointness).  The demand is deliberately asymmetric.
`B` may touch `A`'s side, because applying statistics fitted on the
training side to the evaluation side is exactly what a fitted model
does; it is `A` touching `B`'s side that leaks.

Until those operations exist, the fact is observable on hover and in
tests, and nothing is rejected.  In particular the program of the
Context checks today and will keep checking: building and splitting a
contaminated table is not an error, using its training side to fit
against its evaluation side is.

### 5.  The escape is `assume { confined }`

As with completeness and arrangement, a fact the checker cannot derive
can be claimed.  `assume { confined }` immediately after a `split`
asserts that each side touches only itself at that split.  It is
visible, local, and carried to readers like every other `assume`
(ADR 0042 decision 1).

It is the one claim made over a pair: `split |k| p |> assume
{ confined }` takes the pair and yields it with the claim recorded, and
the runtime passes the pair through unchanged.  Over a pair no other
claim is accepted, and `confined` over a single table, a side already
taken apart, or a pair built by a tuple rather than a `split` is an
error, because there is then no split for it to be about.

## Formal status

Proved, with no `sorry` and only the standard axioms:

- `lookup_self_split`, `lookupTotal_self_split`, `selfJoin_split`: the
  general aligned-split theorem for jointly strict binary fibre maps
  (decision 2's confinement at a split).
- `gatherMap_commutesAligned`, `demote_then_aggregate_commutesAligned`,
  `CommutesAligned.fiberMap`: the gather grade (decision 3).
- `lookup_demote_aggregate_split`: the headline instance.
- `joinMean_not_splitInvariant`, `imputeMean_not_splitInvariant`: the
  unaligned case leaks.
- `lookup_alignedDiagonal`, `lookupTotal_alignedDiagonal`, and
  `alignedDiagonal_biKeyLocal_iff_biFiberMap`: binary split-invariance,
  settling the book's open binary-join question.

Drafted in `formal/Mensura/Reach.lean`, not yet checked by `lake
build`.  The rules were implemented as written, ahead of their proofs,
by the decision recorded at implementation; a rule whose proof fails is
narrowed to what is proved:

- **A filtered left side.**  `selfJoin_split_left`,
  `lookup_self_split_left`, `lookupTotal_self_split_left`: the left
  argument may be any operation of the table that commutes with every
  split (`CommutesSplit`), which every strict fibre map does
  (`commutesSplit_fiberMap`, `commutesSplit_flatMap`), and so does
  taking a side of another split (`commutesSplit_splitFst`).
- **Row-wise stages before the `demote`.**
  `CommutesAligned.comp_commutesSplit`, with the surface instance
  `lookup_flatMap_demote_aggregate_split`.
- **The upstream-statistic rule.**  `biFiberMap_upstream_split`,
  `lookup_upstream_split`, `lookupTotal_upstream_split`, for any left
  table split by the same aligned predicate.
- **The amendments.**  The trivial gather of a store
  (`commutesAligned_id`) and a store looked up into a table that
  reindexes it (`selfJoin_split_along`, `lookup_self_split_along`, via
  `reindexMap_commutesAlong` and `promote_commutesAlong`); the gather
  through `demote` (`CommutesAligned.comp`,
  `CommutesAligned.then_demote`) and through `promote` along the
  fields it had (`CommutesAligned.then_promote`).  Growing it by an
  intact promoted field rests on the round trip `promote_demote`.
  `assume` and `completeness_check` keep it as the identity on data,
  and `dense`'s population needs no theorem: its rule only ever adds
  sides touched.

Open:

- **The intact-field rule**, that a field carried only by key moves
  and value-preserving stages holds the root's values, is a fact about
  whole pipelines rather than one operator, so it belongs with the
  next item.
- **Soundness of reach as a whole.**  That a table confined to a side of
  `S` is a function of the rows on that side, for every pipeline the
  operator set can build.  This needs pipelines as syntax in Lean, which
  the development does not have yet; until then each propagation rule
  above is backed per operator.

## Consequences

- The leak is caught where it does harm (at the M6 demand), with a
  diagnostic that can name the lookup and the split responsible, and
  the honest variants (a group-aligned split, a statistic fitted on the
  training side) are accepted without annotation.
- `Qualifiers` gains a `reach` field, computed in one place
  (`dispatch_op`) from each stage's inputs: a `split`'s predicate key
  reads, a join's single-projection key lambda, and the reach of the
  table a `lookup` or `dense` names.  The runtime changes only to pass
  a pair through `assume { confined }`.
- `08-lineage.md` gains a section on confinement beside disjointness,
  and its "Demanding disjointness" section is revised to the
  asymmetric demand of decision 4.

## Amendments at implementation

A review before implementation found four problems in the proposed
text, all corrected in the decisions above.

- **Field identity by name was unsound**, not merely strict as the
  proposal's open question claimed: `demote`, a rewrite, and `promote`
  reuse a name for new values (decision 1, the intact fields).
- **`assume` cleared the gather grade**, so the Context's own
  `cohort_mean` would have had an opaque group and the honest
  cohort-aligned split would have been reported as a leak.  The
  content-identity stages now keep it.
- **`dense` was listed as unary**, losing its population's roots and
  sides touched.
- **Hover** does not exist in the language server yet, so the claim
  that reach is shown on hover is deferred.

Implementation added one more: the proposal's gather grade made `demote
c |> promote c` change the type (the `demote` established a gather the
source lacked, and the intact field was lost), breaking the ADR 0024
round trip.  The store's trivial gather and the key moves' rules
restore it.

## Alternatives considered

- **Reject the unaligned split itself.**  Simpler, and what the first
  analysis proposed, but wrong: a contaminated table is fine to build,
  and recombining its sides is the identity.  Only fitting on one side
  and evaluating on the other is a leak, so the error belongs at the
  demand.
- **Extend lineage instead of adding a fact.**  Lineage answers "can
  these two tables share a key" and is correctly dropped at `demote`;
  reach answers "can this table's values depend on that side's rows"
  and must survive `demote`.  Merging them would weaken one or make the
  other unsound.
- **Ban self-derived lookups.**  Rejects group-aligned splits and
  per-group features, which are the honest and common case, and which
  the theorems show are safe.

## Open questions

- **Splits that cut an entity's cells.**  `unpivot` turns one row into
  several keys, and a split reading the name axis then sends one
  entity's cells to both sides.  That is a group leak rather than a
  value leak, and neither lineage nor reach catches it; M6's grouped
  validation is the place to settle it.
- **Field identity across key moves.**  Alignment compares key fields by
  name, made sound by the intact-field rule, which drops a demoted
  field at any stage that can write an attribute.  That is stricter
  than necessary when the stage does not write that field; reading the
  record a `flat_map` builds would recover the precision.
- **Statistics with more structure** than a demote and a reduction (a
  window over the whole history, a second lookup inside the statistic)
  get an opaque group today.  Each such shape would need its own
  commuting theorem.
