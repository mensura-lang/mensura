# 0050: Partitions, declared flow, and `require`

## Status

Accepted.  The consumer that
`docs/decisions/0048-reach-and-self-derived-lookups.md` decision 4
leaves to M6: the first place a reach failure is a compile error.  Taken
ahead of M6's learning operations because a pipeline that ends at
feature tables for an external learner needs its demand point now, and
the relation it defines is the one `fit` and `evaluate` will consume.
Adds a top-level item and a pipeline operation to
`docs/language/04-grammar.md`, and revises the "Demanding disjointness"
section of `docs/language/08-lineage.md`.  Refines the `supported` part
of reach to name a part (decision 4).  Backed by
`formal/Mensura/ReachSound.lean` and `formal/Mensura/ReachFields.lean`
for two parts; the generalization to more is to be proved (see "Formal
status").

## Context

Reach records which sides of a split a table's values depend on, and
nothing rejects on it except a misplaced `assume { confined }`.  ADR
0048 put the error at the demand: building and splitting a contaminated
table is fine, consuming one side as if it were independent of the
other is not.

A train/test holdout is the familiar case, but it is one instance of a
more general constraint.  Train, validation, and test; folds of a
temporal validation, where the future may read the past; an exploratory
and a confirmatory half of a study; a released table that must not
depend on a protected cohort.  Each is a **partition** of a population
into parts, a **flow** relation saying which part may read which, and
outputs that must respect both.  This is the lattice model of secure
information flow, with the parts of a partition as the labels.  Fixing
`train` and `test` in the language would name one reading of it and
leave the rest inexpressible.

Two obstacles stand in the way today.  A `split` is anonymous and local
to one view: two views that each split the same store carry unrelated
split identities, so a training view and an evaluation view written
separately cannot be related.  And there is no way to *demand* a fact:
`assume` claims one, and only the reducers and `union` consume facts
implicitly.

## Decision

### 1.  A `partition` item

A new top-level item names a partition of a source, its parts, and the
flow between them:

```
item           = ... | partition_decl ;
partition_decl = "partition" ident "{" source_block parts_block flow_block "}" ;
source_block   = "source" "{" ident "}" ;
parts_block    = "parts" "{" part { part } "}" ;
part           = ident "{" ( lambda | "otherwise" ) "}" ;
flow_block     = "flow" "{" { flow_edge } "}" ;
flow_edge      = ident "->" ident ;
```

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

- **Source.**  A store, registry, or view.  The partition divides its
  rows; every part has the source's columns and qualifiers.
- **Parts.**  Each part but the last is a predicate over the source's
  key, as a `split` predicate is.  A row belongs to the **first** part
  whose predicate holds, and the last part is `otherwise`: every row
  belongs to exactly one part by construction, with nothing to prove.
  `otherwise` is mandatory and only last.  Part names are distinct.
- **Flow.**  `p -> q` states that information may flow from part `p`
  into part `q`: a table of `q` may depend on rows of `p`.  Every part
  reads itself, so no self-edge is written.  The relation must be
  **acyclic**, since two parts that read each other are not separated,
  and **transitively closed**, since `p -> q` and `q -> r` already let
  `p` reach `r` through `q`.  The checker does not complete it: a
  relation that is not closed is rejected, naming the missing edge.
  The flow block is always written; `flow { }` isolates every part.

`partition`, `source`, `parts`, `flow`, and `otherwise` are contextual
keywords at their positions; one token selects each production, so the
grammar stays LL(1).  A part predicate is always a lambda, so
`otherwise` never competes with an expression.  Each part's body is
braced, as every other block of the language is (`source { ... }`,
`unit { ... }`): a lambda's body is an expression, and juxtaposition is
application, so an unbraced predicate would read the next part's name as
an argument (`k.id < 500 test`).  The closing brace ends it.

The partition is a declaration, not a pipeline stage, because its
identity must outlive one view.  Its parts are disjoint by construction
and carry lineage tags as the sides of a `split` do, so the disjointness
facts of `08-lineage.md` hold between them.

### 2.  Parts are sources

`by_patient.train` names part `train` of partition `by_patient` and is
read like a store, anywhere a source name is accepted.  No declared name
contains a dot, so a part reference cannot collide with one.  Reach
gives each partition one program-wide identity, so every view that
reads a part, or reads a view that does (ADR 0042 carries reach across
view boundaries), records its dependence against the same partition.

A part's table is the source's rows of that part: its rows lie in the
part, and its values depend on that part alone.

### 3.  `require`

A new pipeline operation demands facts at a point of the pipeline.  It
is the dual of `assume`: the same block of claims, one per statement,
but where `assume` records a fact the checker cannot derive, `require`
checks that a fact holds and is a compile error when it does not.  It
passes its input through unchanged.

This ADR defines two facts, both about a part `P.p`:

- **`confined P.p`**: the table's values depend on no row of any part of
  `P` that does not flow into `p`.  Formally, two worlds that agree on
  the rows of `p` and of every part with an edge into `p` (and on every
  other source) give the same table.  This is ADR 0048's confinement,
  read against a declared flow.
- **`supported P.p`**: every row of the table lies in part `p`.

```mensura
view train_features {
  by_patient.train |> ...
                   |> require { confined by_patient.train; supported by_patient.train }
}
```

The two are independent and both are needed.  A statistic computed from
the training part (a per-cohort mean) is confined to `train`, but its
rows are cohorts, not training patients, so it is not supported on
`train`.  An evaluation table centred by that statistic is supported on
`test` and depends on `train`, which the flow `train -> test` allows.

`require` is general by design.  Further facts (`complete`,
`singletons`, a conformance) can be required by later decisions with no
new syntax.

### 4.  How the checker decides the facts

- **Confinement** is reach.  A partition is recorded as one split entry,
  and a part source starts confined to its part.  `confined P.p` holds
  when the parts the table touches at `P` all flow into `p` (or are
  `p`).  The two-part case is ADR 0048's rule unchanged: `train`
  touched alone satisfies `confined P.train`, and with `train -> test`,
  any touch satisfies `confined P.test`.
- **Support** is reach's `supported`, refined to name the part every row
  lies in, or none.  A part source has its rows in its part while the
  fields the part predicates read stay intact (ADR 0048 decision 1) and
  in the key; a unary stage or the left of a lookup keeps it; a `union`
  or `dense` keeps it only when every row provider carries the same
  part.  Support survives `demote` while those fields stay in the key,
  so a pipeline that partitions by machine and aggregates per machine
  keeps its rows in their part.  Lineage is not used here because it is
  dropped at `demote` and would reject that pipeline.

For a part `p` after the first, membership reads every earlier
predicate as well as its own (a row is in `p` when its predicate holds
and no earlier one does), so the intact fields demanded are those all
the predicates up to `p` read.

### 5.  First slice

The grammar admits any number of parts.  The first implementation
admits exactly **two**, and rejects more with a "not yet supported"
diagnostic: reach records a split's touch as left, right, or both, and
the soundness proofs are stated for two sides.  More parts need the
touch to become a set of parts and the proofs restated over a partition
(see "Formal status").  The flow relation is checked in full already.

Until then, more parts are had by nesting, added in review: a
partition's source may be a view of a part, so train, validation, and
test are two partitions, one dividing a view of the other's first part:

```mensura
partition outer {
  source { patients }
  parts { dev { |k| k.id < 700 }  test { otherwise } }
  flow { dev -> test }
}
view dev_pool { outer.dev }
partition inner {
  source { dev_pool }
  parts { train { |k| k.id < 500 }  validation { otherwise } }
  flow { train -> validation }
}
```

No rule is added.  Each partition is its own split entry, and a table
derived from `inner.train` is confined at both: a training statistic
reaches validation through `train -> validation` and test through
`dev -> test`, and a statistic of either later part is rejected for a
training view by the partition that separates them.  Nesting expresses
every flow in which the parts of one nested group relate uniformly to
the parts outside it, which covers chains (`p1 -> p2 -> p3` as
`{past, p3}` over `{p1, p2}`) and train, validation, and test; it
cannot state `a -> c` without `b -> c` for `a` and `b` nested together.
The cost is a diagnostic: see "Open questions".

### 6.  Diagnostics

Messages carry no decision numbers.

- At the partition: "the last part of a partition must be `otherwise`";
  "`otherwise` may only be the last part"; "the flow `q -> r` and
  `p -> q` let `p` reach `r`, so the flow must also state `p -> r`";
  "the flow between `p` and `q` runs both ways, so the parts are not
  separated"; an unknown part name in an edge.
- At `require`, for `confined P.p`: "this table depends on rows of part
  `q` of `by_patient`, which does not flow into `p`", labelled at the
  `require` and at the stage that first made the table touch `q`, with
  the note "compute the statistic from part `p` and look it up where it
  is needed".
- For `supported P.p`: "this table has rows outside part `p` of
  `by_patient`", naming the cause: a field the part predicates read that
  is not intact in the key, or the union or population that brought
  other rows in.
- For a source that is not a part of `P` at all: "this table does not
  derive from `by_patient`, so it has no part to be confined to".

Labelling the responsible stage needs reach to keep, per partition, the
span of the stage that first widened the parts touched.  No diagnostic
suggests `assume`: an assumption's justification is the author's, and a
repair loop should be pointed at the pipeline.

### 7.  A view of a part is confined to it by default

Added in review, before merge.  Every view makes one demand without a
`require`: **a view whose rows all come from one part `p` of a
partition `P` is confined to `p`**.  The check runs on the view's output
table, with the diagnostic of `confined` (decision 6) at the view's
name: "this view's rows come from part `train`, and it depends on rows
of part `test` of `by_patient`, which does not flow into `train`".

With `require` alone the leak this ADR exists for compiled unless the
author asked for the check, and the demand most programs need is the
one written most often.  Confinement is the fact to make automatic
because it holds of every table that is meant to stand in for its part,
statistics included.  Support is not: a statistic fitted on `train` is
confined to `train` but its rows are cohorts, so demanding support by
default would reject the commonest view a partition is read for.
`supported` stays explicit, demanded where rows are consumed (an
export, and M6's `evaluate`).

**Which part.**  The part the rows come from is the side reach's
support record names (decision 4), read without its field condition.
The record is changed only by the row providers: a part source sets it,
unary stages and the left of a lookup keep it, and a `union` or `dense`
keeps it only when every row provider carries the same part.  The
condition that the predicate's fields stay intact and in the key is
what `require { supported }` adds when it reads the record; the default
does not add it, so a statistic demoted past `id` still demands
confinement to the part it was fitted on.  A view whose record names no
part demands nothing: one over the partition's source, one that unions
rows of two parts, one reading a part only through a lookup's right
side.

**Opting out.**  A table that is not meant to stand in for a part reads
the source, not the part: a descriptive view over `patients` has no
part to be confined to.  This needs no syntax, and it is honest: a
guarantee about a part is had only by reading the part.  A waiver for a
part-derived table that deliberately depends on another part
(transductive methods, a diagnostic comparing parts) is deferred until
a program needs one; it would be spelled apart from `assume`, since it
states that a fact does not hold, not that it does.

**Where.**  At each view's output, not at each stage.  A view is the
unit a reader consumes and an exporter addresses; an intermediate
`let` binding's dependence reaches the output through any stage that
uses it.

**What `require { confined }` is still for.**  A table whose rows do not
come from a part but whose values do.  A per-cohort table over a
`cohorts` registry that looks up a statistic of the patients has its
rows from the registry, so its record names no part of `by_patient` and
nothing is demanded; whether it stands in for `train` or `test` is known
only to its author:

```mensura
view cohort_features {
  cohorts |> lookup train_mean |k, r| (.cohort = k.name)
          |> require { confined by_patient.train }
}
```

With the `require`, a lookup of a mean over every patient in place of
`train_mean` is rejected; without it, that leak compiles.  `complete`
needs no such form because every consumer of it, a reducer, is in the
language; confinement's consumers are M6's `fit` and `evaluate`, and
the default stands in for them only where the rows name the part.  Once
`fit` names the part it fits on, the written form is redundant and may
be withdrawn.  A demand mid-pipeline adds nothing, since no stage
removes a dependence on a part, but is not forbidden.

**Formal status.**  No proved statement changes.  The default demands
the same `Confined` fact `require { confined }` does, decided by the
same rule; the record only selects which part is demanded.  A wrong
selection would demand the wrong part or none, a missed or misplaced
demand, but never a confinement reported where it does not hold.

## Worked examples

All over `patients`, keyed by `(cohort, id)` with an `age`, and the
partition `by_patient` of decision 1.

**Normalization before the partition (rejected).**  Centering the
training patients by a cohort mean computed from every patient:

```mensura
view cohort_mean {
  patients |> demote id
           |> assume { complete }
           |> map_bags |k, b| (.mean_age = bag.sum b.age / cast[real] #b)
}

view train_features {
  by_patient.train |> lookup cohort_mean |k, r| (.cohort = k.cohort)
                   |> flat_map |_, r| (.age = r.age - r.mean_age)
}
```

`cohort_mean` reads `patients`, which shares the partition's source, so
the lookup makes `train_features` touch `test`.  Its rows come from
`train`, so the view demands confinement to `train` without a `require`
(decision 7): "this view's rows come from part `train`, and it depends
on rows of part `test` of `by_patient`, which does not flow into
`train`", labelled at the view's name and at the `lookup`.  A written
`require { confined by_patient.train }` reports the same at the
`require`.  Mean imputation and a joined-back whole-table statistic are
the same shape.

**Fitted on the training part, applied to both (accepted).**

```mensura
view train_mean {
  by_patient.train |> demote id
                   |> assume { complete }
                   |> map_bags |k, b| (.mean_age = bag.sum b.age / cast[real] #b)
}

view train_features {
  by_patient.train |> lookup train_mean |k, r| (.cohort = k.cohort)
                   |> flat_map |_, r| (.age = r.age - r.mean_age)
                   |> require { supported by_patient.train }
}

view test_features {
  by_patient.test |> lookup train_mean |k, r| (.cohort = k.cohort)
                  |> flat_map |_, r| (.age = r.age - r.mean_age)
                  |> require { supported by_patient.test }
}
```

Each view is confined to the part its rows come from by default
(decision 7), so only support is written.  `train_mean` touches only
`train` (reach survives `demote`), so the training features do too.  The test features touch both parts, which
`train -> test` allows, and each feature table's rows lie in its part.
Without the edge, `flow { }`, the same program is rejected at
`test_features`: the flow, not the pipeline, decides whether applying a
training statistic to the test part is permitted.

**Train, validation, and test (once more than two parts are
admitted).**

```mensura
partition by_patient {
  source { patients }
  parts {
    train      { |k| k.id < 500 }
    validation { |k| k.id < 700 }
    test       { otherwise }
  }
  flow {
    train -> validation
    train -> test
    validation -> test
  }
}
```

First match makes `validation` the patients with `500 <= id < 700`.  A
model selected on `validation` may be applied to `test`; nothing fitted
on `test` may reach either other part.  Omitting `train -> test` is
rejected as an unclosed flow.  Until three parts are admitted, the
nesting of decision 5 states the same flow.

**A table that is not in its part (rejected).**

```mensura
view test_features {
  patients |> require { supported by_patient.test }
}
```

`patients` derives from the partition's source but not from a part, so
its rows lie in both: "this table has rows outside part `test` of
`by_patient`".  The same holds for a test table demoted past `id`, the
field the predicate reads, whose rows then mix both parts.

## Formal status

For two parts, both facts rest on proved statements.  Confinement is
`Confined`, recorded by `Checked.sound` in `ReachSound.lean` and, for
the checker's field bookkeeping, by `Pipe.reach_sound` in
`ReachFields.lean`; reading it against a flow `train -> test` makes the
`test` demand vacuous and the `train` demand ADR 0048's.  Support is
`OnSide`.  Implementation refined the support record from a flag to the
side every row lies on (decision 4), and proved it independently of the
sides touched: `Checked.onSide` in `ReachSound.lean`, and the support
clause of `Pipe.reach_sound` in `ReachFields.lean`, which needs only that
the predicate's fields are intact.  Without the refinement a test table
centred by a training statistic, which touches both parts, could not be
shown supported on `test`.  The corollary is `Pipe.partition_separated`:
`confined P.p` together with `supported P.p` and `supported P.q` (for
`q` not flowing into `p`) implies that the `p` table is unchanged by any
change to the rows of the `q` table, and that the two share no key at
the fields the predicates read.  The checker demands more than the
proof for support: the fields must also stay in the key, as decision 4
states.

More than two parts need the touch of a split entry generalized from
left, right, or both to a set of parts, and `Pipe.reach_sound` restated
over a partition with first-match membership.  That is the gate for
lifting the two-part restriction of decision 5.

## Consequences

- Leakage across a declared partition is a compile error where a table
  demands it, before M6 exists, and every view of a part demands
  confinement to it without being asked (decision 7).  M6's `fit` and `evaluate` consume the
  same facts: a model is confined to the part it was fitted on, and
  evaluating it on a table supported on a part demands that the model's
  part flow into it.
- Splits gain a program-wide identity when declared by a partition; the
  in-view `split` stays as it is, anonymous and local.
- `SplitReach.supported` becomes the part the rows lie in.  Today the
  flag is a bool that a union of the two sides leaves true; that is
  harmless while only confined tables consult it, and wrong for a table
  that touches both parts.
- Reach keeps, per partition, the span of the stage that widened the
  parts touched, for the diagnostic.
- Outputs are ordinary views.  Batch export addresses them by view name,
  and an external learner reads `train_features` and `test_features`.
  That both have the same columns is stated by conforming both views to
  one shape, with no new mechanism.
- A checker switch that ablates the flow (for measuring what declared
  flow buys) has an exact meaning: it reads every partition's flow as
  empty, which rejects fitting on one part and applying to another.
  The switch is toolkit, not language, and its spelling is left to it.
- `08-lineage.md` points its "Demanding disjointness" section at these
  facts.

## Alternatives considered

- **A `holdout` item** whose body ends in a (training, evaluation)
  pair, with the order implied by position.  Names one reading of the
  constraint in the language; cannot express validation sets, temporal
  orders, or flows that are not about learning; and leaves the flow
  implicit in tuple position.
- **A `require` stage over an in-view `split`.**  The split's identity
  ends with the view, and a view ends in one table, so the training and
  evaluation tables could not be checked against each other.
- **Inferring the flow from the pipelines.**  Whether test may read
  train is policy, as `dense`'s population is: inferring it from what
  the views happen to do would make every leak legal.
- **Completing the flow transitively.**  Shorter, but the declared
  relation would no longer say everything that may flow; an explicit,
  closed relation is checked instead.
- **One fact, `separated P.p`,** meaning confined and supported.  The
  two come apart in the commonest case, a training statistic, which is
  confined to its part but not supported on it.
- **Lineage for support.**  Rejected for the `demote` reason of
  decision 4.

## Deferred

- More than two parts (decision 5).
- Families of partitions, as k-fold validation needs: one partition per
  fold over the same source, generated rather than written.
- `assume { confined P.p }` and `assume { supported P.p }`: an escape
  against a partition, should one prove necessary, and the waiver of
  decision 7's default demand.
- Facts beyond `confined` and `supported` in `require`.
- Entity-level separation where the key is finer than the entity (see
  "Open questions").

## A lineage fix found here

Writing decision 4 found that `union` unioned tag sets even when one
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
`union_disjoint_iff` already says of a part not known disjoint.

## Open questions

- **A spurious message under nesting.**  With `inner` dividing a view of
  `outer.dev`, a view of `inner.train` that reads a statistic of
  `outer.test` is rightly rejected at `outer`, and also told that it
  depends on `validation` of `inner`, which is false.  `outer.test`
  shares the store `patients` with `inner`'s source without descending
  from `inner`, and reach makes such a table touch both sides (ADR 0048
  decision 3); it cannot see that `dev` and `test` are disjoint.  No
  wrong rejection follows that we know of, since every statistic of
  `patients` not read through `inner` leaks at `outer` already, but the
  message misleads.  Admitting more parts removes the need to nest;
  short of that, a merge could treat a table supported on another part
  of a partition the source descends from as disjoint from the source.
- **Dependence within a part.**  A test table may depend on other test
  rows (centering the test part by its own mean).  That is not a flow
  between parts, so it is accepted, but it is not what a deployed model
  would see.  Whether to demand anything of it is M6's.
- **Predicates over a computed key.**  A partition of windowed readings
  by window start reads a computed field, which confines nothing and
  supports nothing (ADR 0048's open question), so the temporal orders
  the flow can express cannot yet be checked over windows.
- **Entity overlap finer than the key.**  Readings keyed by machine and
  time, partitioned by time, have disjoint keys that share machines.
  Partitioning the entity's store and reaching the readings through it,
  or keeping the entity as the key, avoids it; detecting it is the
  grouped validation of M6.

## Future directions

Not decided here; recorded so the design keeps room for them.  A view is
a closed definition of one table, and functions will abstract over it.
A partition is a closed definition of one division and its flow, and
its abstraction is a **scheme** (in the statistical sense of a
resampling scheme or validation design) whose application yields a
partition:

- **Parameters over the source.**  One scheme (by entity, 80/20, `train
  -> test`) applied to different tables, generic over the source's unit
  and key the way shapes are.
- **Parameters over an index: families.**  k-fold validation is k
  partitions of one source, indexed by fold, and the family carries a
  fact no member has: its test parts cover the source exactly once.
  Cross-validation consumes the family.  Rolling validation is the same
  shape, indexed by cutoff.
- **Flow by a declared order.**  Parts indexed by an ordered domain can
  take their flow from the order (`i -> j` when `i < j`), closed by
  construction instead of enumerated edge by edge.
- **Static parameters.**  A partition's identity is a reach label, fixed
  at compile time, so a scheme's application is identified by its
  arguments and those must be compile-time values, as shape parameters
  are.  A predicate that looks up another table remains possible, sound
  while that table does not depend on the source.
- **Part-polymorphic functions.**  A reusable "fit on one part, apply to
  another" function must be generic over the partition and its parts,
  with `require` facts as preconditions and flow constraints between
  part parameters in its signature: label polymorphism, in the terms of
  security-typed languages.  Without it, every such helper either loses
  its guarantee or is written once per partition.

A sketch of k-fold validation in these terms.  The syntax is
illustrative, not proposed:

```
scheme kfold[k: int] {
  source { s }
  family { f in 0 .. k }              // one partition per fold f
  fold   { |key| hash key.id % k }    // each row's fold, a function of its key
  parts {
    test  { |key| fold key == f }
    train { otherwise }
  }
  flow { train -> test }
}

partition cv = kfold[5] patients

view fold_2_train { cv[2].train }   // confined to cv[2].train by default
```

Each row's fold is a function of its key, so member `f`'s test part is
exactly the rows assigned `f`, and the test parts of the family cover
`patients` exactly once by construction: the fact a cross-validation
consumer demands, with nothing to prove per program.  Folding on
`key.id` rather than the whole key is the grouped variant: all rows of
one patient land in one fold.  `cv[2]` is the application `kfold[5]
patients` at `f = 2`, so its identity, and its reach label, is the same
wherever it is written.  A cross-validation operator would take `cv`
and a part-polymorphic function, apply it at each `f`, and combine the
scores.
