# 0050: Partitions, declared flow, and a view's part

## Status

Accepted.  The consumer that
`docs/decisions/0048-reach-and-self-derived-lookups.md` decision 4
leaves to M6: the first place a reach failure is a compile error.  Taken
ahead of M6's learning operations because a pipeline that ends at
feature tables for an external learner needs its demand point now, and
the relation it defines is the one `fit` and `evaluate` will consume.
Adds a top-level item and an optional clause of `view_decl` to
`docs/language/04-grammar.md`, and revises the "Demanding disjointness"
section of `docs/language/08-lineage.md`.  Refines the `supported` part
of reach to name a part (decision 4).  Backed by
`formal/Mensura/ReachSound.lean` and `formal/Mensura/ReachFields.lean`
for two parts; the generalization to more is to be proved (see "Formal
status").

Revised in review, before merge: the first text demanded facts with a
`require { confined P.p; supported P.p }` pipeline stage.  Review found
that confinement can be inferred for most views, that `supported` as
stated would reject every fitted statistic and was redundant on the
tables it accepted, and that what a view needs to state is one thing:
which part it stands in for.  `require` is withdrawn in favour of the
`in` clause of decision 3; "Alternatives considered" records why.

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
separately cannot be related.  And nothing demands a part's facts: the
reducers demand completeness and `union` consumes disjointness, but no
site consumes confinement.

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

### 3.  A view is in a part

A view **is in** part `p` of partition `P` when it stands in for that
part: a training feature table, a statistic fitted on the training
patients, a per-cohort table of training statistics.  Being in `P.p`
demands two facts of the view's output:

- **Confined to `p`**: the table's values depend on no row of any part
  of `P` that does not flow into `p`.  Formally, two worlds that agree
  on the rows of `p` and of every part with an edge into `p` (and on
  every other source) give the same table.  This is ADR 0048's
  confinement, read against a declared flow.
- **No row outside `p`**: every row of the table comes from `p`, or
  from a table whose rows are not `P`'s source's.  A row of another
  part, or of the source read directly, is outside; a row of a
  `cohorts` registry is foreign to `P` and is not.

The part is declared by an optional clause after the view's name, or
inferred:

```
view_decl = "view" ident [ "in" part_ref ] [ conforms ] block ;
part_ref  = ident "." ident ;
```

```mensura
view train_features in by_patient.train : FeatureRow {
  by_patient.train |> ...
}
```

- **Declared.**  `in P.p` demands both facts against `P.p`.  `in` is a
  contextual keyword after the view's name only; after it come a
  partition, `.`, and a part.  It precedes the conformance clause: the
  part says where the view stands, the shapes what it holds, and a list
  of shapes may be long.  One `in` per view; nested partitions
  (decision 5) need no second one, since the outer part is inferred.
- **Inferred.**  A view with no `in` is in the part its rows all come
  from, if there is one, for each partition; the row demand then holds
  by construction, so only confinement is checked.  A view over the
  partition's source, or one mixing rows of two parts, is in no part
  and demands nothing.  Reading the source rather than a part is how a
  descriptive table says it stands in for no part: a guarantee about a
  part is had only by reading the part.

The written form is needed in two places.  Where the rows cannot name
the part: a per-cohort table over a `cohorts` registry that looks up a
statistic of the patients has registry rows, so no part is inferred,
and only its author knows whether it stands in for `train` or `test`.
And to hold a view in its part: a training view edited to union in test
rows mixes parts, so no part is inferred and nothing is demanded,
while with `in by_patient.train` the edit is an error.

The two facts are independent.  A training statistic (a per-cohort
mean) is confined to `train` and has no row outside it, though its rows
are cohorts, not training patients.  A test table centred by it has
test rows and depends on `train`, which `train -> test` allows.  A
table of training and test rows is neither.

Whether a table's rows still *identify* entities of the part, the
support record with its field condition (decision 4), is not demanded
of a view: a fitted statistic's rows do not, by design.  It is the
precondition of an operation that evaluates on rows, which M6's
`evaluate` will state.

### 4.  How the checker decides the facts

- **Confinement** is reach.  A partition is recorded as one split entry,
  and a part source starts confined to its part.  A view is confined to
  `p` when the parts its table touches at `P` all flow into `p` (or are
  `p`); a table that reads `P`'s source outside its parts touches every
  part.  The two-part case is ADR 0048's rule unchanged: `train`
  touched alone satisfies `train`, and with `train -> test`, any touch
  satisfies `test`.
- **Support** is reach's `supported`, refined to name the part every row
  comes from, or none.  A part source sets it; a unary stage or the left
  of a lookup keeps it; a `union` or `dense` keeps it only when every
  row provider carries the same part.  Unary stages never clear it, so
  it survives `demote`, which is how a statistic stays in the part it
  was fitted on.  Lineage is not used here because it is dropped at
  `demote` and would lose that statistic.  The record read with the
  condition that the fields the predicates read stay intact (ADR 0048
  decision 1) and in the key says every row *lies* in the part
  (`OnSide`); read without it, every row *comes from* the part.  A view
  uses the second reading.
- **The row demand** holds when the record names `p`, or when the
  table's row roots (the stores its rows come from, ADR 0048 decision 1)
  share no store with `P`'s source.
- **The inferred part** is the one the record names.

For a part `p` after the first, membership reads every earlier
predicate as well as its own (a row is in `p` when its predicate holds
and no earlier one does), so the intact fields `OnSide` needs are those
all the predicates up to `p` read.

The demands run on each view's output, not at each stage.  A view is
the unit a reader consumes and an exporter addresses, and no stage
removes a dependence on a part, so an intermediate table's dependence
reaches the output through any stage that uses it.

### 5.  First slice

The grammar admits any number of parts.  The first implementation
admits exactly **two**, and rejects more with a "not yet supported"
diagnostic: reach records a split's touch as left, right, or both, and
the soundness proofs are stated for two sides.  More parts need the
touch to become a set of parts and the proofs restated over a partition
(see "Formal status").  The flow relation is checked in full already.

Until then, more parts are had by nesting: a partition's source may be a
view of a part, so train, validation, and test are two partitions, one
dividing a view of the other's first part:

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

No rule is added.  Each partition is its own split entry, and a view of
`inner.train` is in `train` at `inner` and in `dev` at `outer`: a
training statistic reaches validation through `train -> validation` and
test through `dev -> test`, and a statistic of either later part is
rejected for a training view by the partition that separates them.
Nesting expresses every flow in which the parts of one nested group
relate uniformly to the parts outside it, which covers chains
(`p1 -> p2 -> p3` as `{past, p3}` over `{p1, p2}`) and train,
validation, and test; it cannot state `a -> c` without `b -> c` for `a`
and `b` nested together.  The cost is a diagnostic: see "Open
questions".

### 6.  Diagnostics

Messages carry no decision numbers.

- At the partition: "the last part of a partition must be `otherwise`";
  "`otherwise` may only be the last part"; "the flow `q -> r` and
  `p -> q` let `p` reach `r`, so the flow must also state `p -> r`";
  "the flow between `p` and `q` runs both ways, so the parts are not
  separated"; an unknown part name in an edge.
- Confinement: "this view is in part `p`, and it depends on rows of
  part `q` of `by_patient`, which does not flow into `p`" for a declared
  part, labelled at the `in` clause; "this view's rows come from part
  `p`, and it depends on ..." for an inferred one, labelled at the
  view's name.  Both are also labelled at the stage that first made the
  table touch `q`, and end "compute the statistic from part `p` and
  look it up where it is needed".
- The row demand: "this view is in part `p` of `by_patient`, but it has
  rows outside it", naming the cause: it reads the source directly, its
  rows come from part `q`, or a union or population brought in rows of
  another part.  Confinement is not reported beside it.
- The clause itself: "this view does not derive from `by_patient`, so it
  cannot be in one of its parts"; an unknown partition; a table named
  where a partition is expected; an unknown part, listing the parts.

Labelling the responsible stage needs reach to keep, per partition, the
span of the stage that first widened the parts touched.  No diagnostic
suggests `assume`: an assumption's justification is the author's, and a
repair loop should be pointed at the pipeline.

A waiver for a view that is in a part and deliberately depends on
another (transductive methods, a diagnostic comparing parts) is
deferred until a program needs one; reading the source covers the
descriptive case.  It would be spelled apart from `assume`, since it
states that a fact does not hold, not that it does.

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

`cohort_mean` reads `patients`, so it is in no part and is accepted: a
whole-population statistic is a descriptive table.  `train_features`
has rows from `train`, so it is in `train`, and the lookup makes it
touch `test`: "this view's rows come from part `train`, and it depends
on rows of part `test` of `by_patient`, which does not flow into
`train`", labelled at the view's name and at the `lookup`.  With
`view train_features in by_patient.train`, the same message begins
"this view is in part `train`" at the clause.  Mean imputation and a
joined-back whole-table statistic are the same shape.

**Fitted on the training part, applied to both (accepted).**

```mensura
view train_mean {
  by_patient.train |> demote id
                   |> assume { complete }
                   |> map_bags |k, b| (.mean_age = bag.sum b.age / cast[real] #b)
}

view train_features in by_patient.train {
  by_patient.train |> lookup train_mean |k, r| (.cohort = k.cohort)
                   |> flat_map |_, r| (.age = r.age - r.mean_age)
}

view test_features in by_patient.test {
  by_patient.test |> lookup train_mean |k, r| (.cohort = k.cohort)
                  |> flat_map |_, r| (.age = r.age - r.mean_age)
}
```

`train_mean` is in `train` by inference: its rows come from `train`,
and reach survives `demote`, so it touches only `train`.  The training
features touch only `train`; the test features touch both parts, which
`train -> test` allows, and each feature table's rows come from its
part.  Without the edge, `flow { }`, the same program is rejected at
`test_features`: the flow, not the pipeline, decides whether applying a
training statistic to the test part is permitted.

**Rows that cannot name the part (accepted, and the leak rejected).**

```mensura
view cohort_features in by_patient.train {
  cohorts |> lookup train_mean |k, r| (.cohort = k.name)
}
```

The rows come from a `cohorts` registry, foreign to `by_patient`, so no
part is inferred and the row demand holds.  Looking up `cohort_mean` in
place of `train_mean` is rejected by confinement; without the `in`, it
compiles.

**Training rows mixed with test rows (rejected).**

```mensura
view train_features in by_patient.train {
  (by_patient.train, by_patient.test) |> union
}
```

"this view is in part `train` of `by_patient`, but it has rows outside
it: a union or population brought in rows of another part".  Without
the `in` the rows come from no single part and nothing is demanded.
The same holds for a view in `test` that reads `patients`.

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

## Formal status

For two parts, confinement rests on proved statements.  It is
`Confined`, recorded by `Checked.sound` in `ReachSound.lean` and, for
the checker's field bookkeeping, by `Pipe.reach_sound` in
`ReachFields.lean`; reading it against a flow `train -> test` makes the
`test` demand vacuous and the `train` demand ADR 0048's.

The support record's field-conditioned reading is `OnSide`.
Implementation refined the record from a flag to the side every row
lies on (decision 4), and proved it independently of the sides touched:
`Checked.onSide` in `ReachSound.lean`, and the support clause of
`Pipe.reach_sound` in `ReachFields.lean`, which needs only that the
predicate's fields are intact.  The corollary is
`Pipe.partition_separated`: confinement to `p` together with `OnSide p`
and `OnSide q` (for `q` not flowing into `p`) implies that the `p`
table is unchanged by any change to the rows of the `q` table, and that
the two share no key at the fields the predicates read.

The row demand uses the record without its field condition: every row
comes from `p`.  That reading is `Pipe.rows_of_side` in
`ReachFields.lean`: a table the checker records as supported on a side,
whether or not the predicate's fields are still intact, has no row in
any world where that side of the partition's source has none.  Every
row is made from rows of the part, which a union with the other part or
with the source is not.  The inferred part is selected by the same
record.  The other way a view in a part passes the row demand, rows
from a table that shares no root with the partition's source, needs no
theorem: such rows are not the source's, and confinement, the leak
guarantee, does not depend on where rows come from.

`assume { confined }` is outside the mechanized model: it is a claim,
so the proofs hold for a program only up to what it claims.  The claim
is accepted only over a `split`'s own pair in the split's order, and
never over the parts of a partition (ADR 0048 decision 5), so no claim
can change what a partition's entry records.

More than two parts need the touch of a split entry generalized from
left, right, or both to a set of parts, and `Pipe.reach_sound` restated
over a partition with first-match membership.  That is the gate for
lifting the two-part restriction of decision 5.

## Consequences

- Leakage across a declared partition is a compile error before M6
  exists, without any annotation wherever a view's rows name its part.
  M6's `fit` and `evaluate` consume the same facts: a model is confined
  to the part it was fitted on, and evaluating it on rows of a part
  demands that the model's part flow into it and that the rows identify
  entities of the part (`OnSide`).
- Splits gain a program-wide identity when declared by a partition; the
  in-view `split` stays as it is, anonymous and local.
- `SplitReach.supported` becomes the part the rows come from.  It was a
  bool that a union of the two sides left true; that was harmless while
  only confined tables consulted it, and wrong for a table that touches
  both parts.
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
- A function over tables (issue #127) takes a part as a parameter in
  the same terms: its result is in the part its argument is in, and a
  fitted statistic passed beside it must be confined to that part.

## Alternatives considered

- **A `holdout` item** whose body ends in a (training, evaluation)
  pair, with the order implied by position.  Names one reading of the
  constraint in the language; cannot express validation sets, temporal
  orders, or flows that are not about learning; and leaves the flow
  implicit in tuple position.
- **A `require { confined P.p; supported P.p }` pipeline stage**, the
  first text of this ADR.  It demanded facts at a written point and was
  opt-in, so the leak it exists for compiled unless asked about.
  Inferring confinement removed most `confined` clauses; the rest
  stated a part the rows could not name, which is what `in` states.
  `supported`, read with its field condition, rejected every fitted
  statistic and could never fail on a view whose rows came from the
  part with the key intact, so what it guarded in practice was a later
  edit that mixed rows in, which `in` guards with a weaker and correct
  row demand.  Demanding a fact mid-pipeline adds nothing, since no
  stage removes a dependence on a part.  A general `require` may return
  with a fact that has no inferable demand site.
- **Two header words**, `rows of P.p` (both facts) and `fitted on P.p`
  (confinement only).  The checker can tell a statistic from a row
  table, by whether the predicate's fields remain in the key, so the
  author need not; and the weaker row demand covers both with one word.
- **A `require` stage over an in-view `split`.**  The split's identity
  ends with the view, and a view ends in one table, so the training and
  evaluation tables could not be checked against each other.
- **Inferring the flow from the pipelines.**  Whether test may read
  train is policy, as `dense`'s population is: inferring it from what
  the views happen to do would make every leak legal.
- **Completing the flow transitively.**  Shorter, but the declared
  relation would no longer say everything that may flow; an explicit,
  closed relation is checked instead.
- **Lineage for support.**  Rejected for the `demote` reason of
  decision 4.
- **The part after the shapes** (`view f : Shape in P.p`).  Reads as if
  the shape were in the part, and puts the part after a list of shapes
  that may be long.

## Deferred

- More than two parts (decision 5).
- Families of partitions, as k-fold validation needs: one partition per
  fold over the same source, generated rather than written.
- A waiver of a view's part demands (decision 6), and `assume` against
  a partition, should either prove necessary.
- Demanding that a view's rows identify entities of its part (`OnSide`):
  M6's `evaluate`, or an export that declares a learner's training and
  evaluation tables.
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
  with a part parameter, confinement of its other arguments to that
  part as preconditions, and its result in that part: label
  polymorphism, in the terms of security-typed languages.  Without it,
  every such helper either loses its guarantee or is written once per
  partition.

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

view fold_2_train { cv[2].train }     // in cv[2].train, by its rows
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
