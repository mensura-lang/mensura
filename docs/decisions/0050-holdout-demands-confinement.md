# 0050: A holdout demands confinement

## Status

Proposed.  The consumer that
`docs/decisions/0048-reach-and-self-derived-lookups.md` decision 4
leaves to M6: the first place a reach failure is a compile error.  Taken
ahead of M6's learning operations because a train/test export is the
demand point of a pipeline that ends at feature tables for an external
learner, and the demand it defines is the one `fit` and `evaluate` will
reuse.  Adds a top-level item to `docs/language/04-grammar.md` and
revises the "Demanding disjointness" section of
`docs/language/08-lineage.md`.  Refines the `supported` part of reach to
name a side (decision 3).  Backed by `formal/Mensura/ReachSound.lean`;
one corollary to add (see "Formal status").

## Context

Reach records which sides of a split a table's values depend on, and
nothing rejects on it except a misplaced `assume { confined }`.  ADR
0048 put the error at the demand: building and splitting a contaminated
table is fine, fitting on one side and evaluating on the other is not.
The demand it names (fit on `A`, evaluate on `B`, `A` confined to one
side of a split and `B`'s rows on the other) has no host until M6.

Many pipelines never reach a `fit` inside the program.  They end at a
training table and an evaluation table that a learner outside Mensura
fits and scores.  For them the demand point is where the pair leaves
the program.  Today it cannot leave at all: a view ends in one table
(ADR 0047 decision 3), and two views that each compute a split carry
unrelated split identities, so a training view and an evaluation view
written separately cannot be related.

## Decision

### 1.  A `holdout` item

A new top-level item declares a training table and an evaluation table
that leave the program together:

```
item         = ... | holdout_decl ;
holdout_decl = "holdout" ident block ;
```

It shares the view's grammar and body rules (ADR 0042), as a registry
shares the store's (ADR 0033), and differs in two things.  Its body ends
in a **pair**, the training table first and the evaluation table second;
a `split` directly, a name bound to one, or a tuple `(a, b)` all qualify.
And the pair must satisfy the demand of decision 2.

`mensura run` materializes the two tables as `<name>.train` and
`<name>.test`.  No declared name contains a dot, so neither can collide
with a store or view.  A holdout is a sink: no view reads it, and
`mensura serve` does not project it in this slice.

`holdout` is a contextual keyword at item position, like `view`; one
token selects the production, so the grammar stays LL(1).

### 2.  What it demands

Let `A` be the training table and `B` the evaluation table.  The holdout
checks when:

1. **Same columns.**  `A` and `B` have the same key and attribute columns
   with the same types (the test `union` already applies).  A learner
   fits on one and scores the other, so a mismatch is a bug, and it is
   also what makes the next condition a statement about keys.
2. **A separating split.**  There is a split `S` and a side `s` of it
   such that:
   - `A` is **confined** to `s` at `S` (ADR 0048: its values depend on
     no row of the other side);
   - every row of `A` lies on `s`, and every row of `B` on the other
     side `s'` (decision 3), so `A` and `B` share no key.

`B` is not required to be confined.  Applying a statistic fitted on the
training side to the evaluation side is what a fitted model does, so
`B` may touch both sides (ADR 0048 decision 4, the asymmetry).

When `S` is found, the guarantee is noninterference: changing any row on
the evaluation side, including every row of `B`, leaves `A` unchanged,
and no key is in both.  This is the perturbation test a leakage
evaluator runs, decided before anything runs.

The demand is a relation between two tables, **`B` is held out from
`A`**, and the holdout item is its first consumer.  M6's `evaluate`
demands the same relation of its model's training table and its own
input, unchanged.

### 3.  Rows lie on a side by support, not lineage

The row half of the demand uses reach's `supported`, refined to name the
side: each split entry records the side every row lies on, or none.  A
side of a split whose predicate reads only intact fields has its rows on
that side; a unary stage or the left of a lookup keeps it; a `union` or
`dense` keeps it only when both row providers carry the same side.
Rows on a side mean something only while the predicate's fields are
intact (ADR 0048 decision 1), so the demand also asks that every field
`S` reads be intact and in the table's key.

Support is used over lineage because **lineage is dropped at
`demote`**: a pipeline that splits readings by machine and then
aggregates each side per machine would lose its sibling tags and be
rejected.  Support survives the `demote` while the machine field stays
intact in the key, so the rows of the per-machine table still lie on
their side.  It is proved sound by `Checked.sound` in
`ReachSound.lean`, whose `View` already fixes one side.

### 4.  `assume { confined }`

The claim satisfies the confinement half like any derived fact: it
records that each side touches only itself at the split, and the demand
reads that record.  It does not touch support, so it cannot rescue a
split whose predicate reads a computed key field (decision 3 still
fails).  The diagnostics never suggest it: it is an escape whose
justification is the author's, and a repair loop should be pointed at
the pipeline, not at the claim.

### 5.  Diagnostics

The checker picks the split to report as the one whose sides best match
the pair (rows on opposite sides first, then confinement), and reports
the first failed condition there:

- "a `holdout` must end in a pair: the training table, then the
  evaluation table"
- "the training and evaluation tables of a `holdout` must have the same
  columns", naming the first difference
- "no `split` separates the training table from the evaluation table",
  when the two share no split
- "the training table depends on rows of the evaluation side of this
  `split`", labelled at the split and at the stage that first made the
  training table touch the other side, with the note "compute the
  statistic from the training side after the `split`, then look it up
  into both sides"
- "the evaluation table has rows that are not on the other side of this
  `split`" (and the same for the training table), naming the cause: a
  field the split reads that is not intact in the key, or the union or
  population that brought foreign rows in

Labelling the responsible stage needs reach to keep, per split, the span
of the stage that first widened the sides touched.  Messages carry no
decision numbers.

## Worked examples

All over `patients`, keyed by `(cohort, id)` with an `age`, and
`cohort_mean` of ADR 0048's Context with a `.mean_age` column.

**Normalization before the split (rejected).**  Centering by a cohort
mean computed from every patient, then splitting by patient:

```mensura
holdout centered {
  patients |> lookup cohort_mean (|k, r| k.cohort)
           |> flat_map |_, r| (.age = r.age - r.mean_age)
           |> split |k| k.id < 500
}
```

The pair is disjoint, but the lookup's group is along `cohort` and the
split reads `id`, so both sides touch both: "the training table depends
on rows of the evaluation side of this `split`", labelled at the
`split` and at the `lookup`.  Mean imputation and a joined-back
whole-table statistic are the same shape.

**Fitted on train, applied to both (accepted).**

```mensura
holdout centered {
  let (train, test) = patients |> split |k| k.id < 500;
  let mean = train |> demote id
                   |> assume { complete }
                   |> map_bags |k, b| (.mean_age = bag.sum b.age / to_real (#b.age));
  (train |> lookup mean (|k, r| k.cohort) |> flat_map |_, r| (.age = r.age - r.mean_age),
   test  |> lookup mean (|k, r| k.cohort) |> flat_map |_, r| (.age = r.age - r.mean_age))
}
```

`mean` is confined to the training side (reach survives `demote`), so
the training table is too.  The evaluation table touches both sides,
which the asymmetry allows, and each table's rows lie on its side.

**A split aligned with the statistic (accepted).**  The first example
split by `|k| k.cohort == "north"` instead: each side's means come only
from its own cohorts (`lookup_demote_aggregate_split`), so each side is
confined, and the `north` patients are the training table.

**A pair that shares rows (rejected).**

```mensura
holdout overlapping {
  let (train, _) = patients |> split |k| k.id < 500;
  (train, patients)
}
```

`train` is confined, but `patients` has rows on both sides: "the
evaluation table has rows that are not on the other side of this
`split`".  The same holds for an evaluation table demoted past the
field the split reads, whose rows mix both sides.

## Formal status

Each half rests on `formal/Mensura/ReachSound.lean`: confinement is
`Confined`, derived by `Derives.sound` and recorded by `Checked.sound`,
and rows on a side are `OnSide`, which `Checked.sound` gives for a
supported split.  One corollary is to be added at implementation:
`Confined A s`, `OnSide A s`, and `OnSide B s'` together imply that `A`
is unchanged by any change to the rows of `B` and that `A` and `B` share
no key at the fields the split reads.  The field-level part (intact
fields, and their presence in the key) stays argued, as in ADR 0048.

## Consequences

- Leakage across a split is a compile error at the point a pair leaves
  the program, before M6 exists, and M6's `fit`/`evaluate` reuse the
  relation of decision 2.
- `SplitReach.supported` becomes the side the rows lie on.  Today the
  flag is a bool that a union of the two sides leaves true; that is
  harmless while only confined tables consult it, and wrong for an
  evaluation table that touches both sides.
- Reach keeps, per split, the span of the stage that widened the sides
  touched, for the diagnostic.
- The runtime materializes two tables per holdout.  Batch export to CSV
  or Parquet addresses them by `<name>.train` and `<name>.test`.
- A checker switch that ablates reach (for measuring what the asymmetry
  buys) has an exact meaning here: it demands `B` confined to `s'` as
  well, which rejects fitting on train and applying to test.  The switch
  is toolkit, not language, and its spelling is left to it.
- `08-lineage.md` points its "Demanding disjointness" section at this
  relation.

## Alternatives considered

- **A demand stage inside a view** (`(a, b) |> require { held_out }`).
  A general dual of `assume`, but the checked pair would not leave the
  view, which ends in one table, so nothing ties the check to what is
  exported.
- **Pair-valued views** (ADR 0047's open question).  More general, but
  needs storage and serving answers for any pair and a role for neither
  side.  A holdout is the pair whose roles are known.
- **Role-named clauses** (`train ...; test ...`) instead of an ordered
  pair.  Clearer at the end of the body, but a new statement form for
  one item; the materialized names and the diagnostics carry the roles.
- **Lineage for the row half.**  Rejected for the reason of decision 3.
- **A symmetric demand.**  Rejects fitting on train and applying to
  test, the legitimate pattern reach exists to accept.

## Deferred

- Reading a holdout from a view, and serving it.
- k-fold and grouped validation: more than two sides, and entity-level
  separation where the key is finer than the entity (a split by
  timestamp of readings keyed by machine and time).  M6.
- Establishing rows on a side by `disjointness_check` or
  `@disjoint_partition` (`08-lineage.md`), and a holdout whose training
  table adds rows from a foreign store, which the row half now rejects.
- Shape conformance on a holdout's tables.

## A lineage fix found here

Writing decision 3 found that `union` unioned tag sets even when one
input had none.  An untagged table (a store, or anything past a
`demote`) may hold rows anywhere, yet its empty set added nothing, so
`(test, patients) |> union` carried only `test`'s tag and was judged
disjoint from `train`, and a later union with `train` kept `singletons`
it should not.  The checker now makes a union with an untagged input
untagged, and `dense` merges its population's tags the same way; the
change lands with this ADR (`docs/language/08-lineage.md` and
`docs/language/09-typing-reference.md` say so).  No proved statement
changes: the Lean development tags rows (`addTag`, `taggedBind`) but
does not model the checker's tag sets, and the rule as fixed is what
`union_disjoint_iff` already says of a part not known disjoint.  The old
rule contradicted that theorem's use, not a proved statement.

## Open questions

- **The evaluation table's cross-row dependence.**  `B` may depend on
  other evaluation rows (centering the test set by its own mean).  That
  is not leakage into training, so it is accepted, but it is not what a
  deployed model would see.  Whether to demand anything of it is M6's.
- **Splits over a computed key.**  A split over a window start confines
  nothing and supports nothing, and `assume { confined }` restores only
  the first, so a temporal holdout over windows is rejected today.  A
  claim of support, or a rule for tumbling windows, is ADR 0048's open
  question and blocks this case too.
- **Entity overlap finer than the key.**  Readings keyed by machine and
  time, split by time, give disjoint keys that share machines; the
  holdout accepts them.  Keeping the entity as the key (a bag store)
  avoids it; detecting it is the grouped validation of M6.
