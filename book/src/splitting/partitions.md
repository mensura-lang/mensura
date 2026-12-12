# Partitions

The previous page ended on a warning: a group statistic looked up into a
table carries information from other rows, and once that table is split
into a training set and a test set, a test patient's age can end up inside
a training row.  This page shows how to declare the split once for the
whole program, how to say which part each view belongs to, and what the
checker says when a pipeline breaks it.

## Declaring a partition

A `partition` names a division of a source table into parts:

```mensura,ignore
partition by_patient {
  source { patients }
  parts {
    train { |k| k.id < 500 }
    test  { otherwise }
  }
  flow { train -> test }
}
```

- **`source`** is the table divided: a store, a registry, or a view.
- **`parts`** lists the parts, each a name followed by its body in
  braces.  Each part but the last has a predicate over the source's key,
  like a `split` predicate.
  A row belongs to the first part whose predicate holds, and the last part
  is `otherwise`, so every row belongs to exactly one part.
- **`flow`** says which part may read which.  `train -> test` lets a table
  of the test part depend on training rows, which is what applying a
  statistic fitted on the training set means.  Nothing lets a training
  table depend on test rows.  `flow { }` keeps every part to itself.

A partition currently has exactly two parts.  For more, nest partitions:
see "Train, validation, and test" below.

Unlike a `split` inside a view, a partition is declared once and has one
identity everywhere: a training view and a test view written separately
both refer to the same `by_patient`, so the checker can relate them.

## Reading a part

A part is read like a store, by writing the partition and the part with a
dot: `by_patient.train` holds the patients whose `id` is below 500, with
every column of `patients`.  Two parts never share a row, so a training
table and a test table built from them never share a patient.  A part
holds a subset of its source's rows, so it has at most one row per key
whenever the source does: a window over a part, ordered by a column
taken out of the key with `demote`, needs no `assume { arranged }`.

## A view's part

A view belongs to a part when it stands in for that part: a training
feature table, a statistic fitted on the training patients.  Belonging to
`train` means two things:

- **Its values depend only on `train`**, and on parts that flow into
  `train`.  No test row influenced any value in it.
- **None of its rows come from outside `train`.**  No row is a test
  patient or a patient read from `patients` directly.  Rows of an
  unrelated table, such as a registry of cohorts, are fine: they are not
  patients at all.

Most views never say which part they belong to, because the checker
infers it: a view whose rows all come from `by_patient.train` belongs to
`train`, and its values are checked accordingly.  A view says it
explicitly with `in` after its name:

```mensura
{{#include ../examples/partition-fit.mensura}}
```

`train_mean` is computed from `by_patient.train` alone, so it belongs to
`train` without saying so, even though its rows are cohorts, not
patients.  `train_features` and `test_features` declare their parts.
`test_features` reads training values through the lookup, and the flow
`train -> test` allows that.

`train_features` uses `lookup_total`, since every training cohort has a
mean.  `test_features` uses `lookup`: a test cohort with no training
patient has no mean, and `lookup` keeps its rows with `gap` missing,
where `lookup_total` would stop the run at that cohort.

Declaring the part is what protects a view against a later edit.  If
`train_features` were changed to read `(by_patient.train,
by_patient.test) |> union`, its rows would come from both parts, the
checker could infer no part for it, and without the `in` nothing would be
checked.  With `in by_patient.train`, the edit is an error.

A view with a shape writes `in` first: `view train_features in
by_patient.train : FeatureRow { ... }`.

## When no part is inferred

Two kinds of view belong to no part unless they say so:

- A view over the source itself, `patients`.  A descriptive table of the
  whole population is written this way, and reading the source instead
  of a part is how a view says it is not meant to stand in for one.
- A view whose rows come from both parts, such as a `union` of
  `by_patient.train` and `by_patient.test`.

A third kind is where `in` matters most: a view whose rows come from a
different table but whose values come from a part.  Say the program also
has a registry of cohorts, and a per-cohort table carries the training
mean:

```mensura,ignore
registry cohorts {
  unit { Cohort }
  attr { region: text }
}

view cohort_features in by_patient.train {
  cohorts |> lookup train_mean |k, r| (.cohort = k.name)
}
```

The rows are cohorts from the registry, so they do not say which part the
table stands in for.  The `in` does: looking up a mean over every patient
in place of `train_mean` is then rejected, and without the `in` that leak
would compile.

## The leak, as a compile error

Compute the cohort mean from every patient instead, the shape of the
previous page:

```mensura,ignore
view cohort_mean {
  patients |> demote id
           |> assume { complete }
           |> map_bags |k, b| (.mean_age = bag.sum b.age / cast[real] #b)
}
view train_features in by_patient.train {
  by_patient.train |> lookup_total cohort_mean |k, _| (.cohort = k.cohort)
                   |> flat_map |_, r| (.gap = r.age - r.mean_age)
}
```

`mensura check` rejects it with two messages:

```text
error: this view is in part `train`, and it depends on rows of part `test`
of `by_patient`, which does not flow into `train`; compute the statistic
from `by_patient.train` instead, or compute one statistic per `id`, which
the partition's predicate reads, and carry that field in the lookup key
(`.id = k.id`)
error: this stage made the table depend on part `test`
```

The first points at the `in` clause, the second at the `lookup_total`, the
stage that brought test rows in.  The first fix keeps the statistic and
changes the rows it is computed from, as `train_mean` does above.  The
second changes the statistic itself: it groups by the predicate's fields
as well, which the next section shows.  Whether that grouping is the
statistic the program means is for its author to judge.  The message
offers it only when the predicate's fields leave other key fields to
group over; a predicate that reads the whole key would make each such
statistic a single row.
Without the `in`, the view is still rejected, since its rows come from
`train`; the first message then points at the view's name and begins
"this view's rows come from part `train`".

The flow, not the pipeline, decides what is allowed.  With `flow { }` in
place of `flow { train -> test }`, the program above is rejected at
`test_features`: applying a training statistic to the test part is then
not permitted.

## A statistic keyed by the part's field

When the parts are split by machine, a statistic of each machine is
computed from that machine's readings only, and every machine lies in one
part.  Such a statistic may be computed once, over the whole source, and
read by every part.  Here each reading is compared with its machine's
mean temperature:

```mensura
{{#include ../examples/partition-by-machine.mensura}}
```

`machine_mean` is keyed by `machine` and reads every row of `readings`,
yet both views check.  Two things make it safe, and the checker looks for
both:

- **The statistic keeps the predicate's fields in its key.**  The
  predicate reads `machine`, and `machine` stays in `machine_mean`'s key,
  carried unchanged from the store: no stage rewrites it.  The value at a
  key `m` is computed only from the readings of machine `m`.
- **The lookup copies those fields from the reading row.**  The key
  record says `.machine = k.machine`, so a training reading looks up the
  statistic of its own machine, which lies in `train`.  A key record may
  have other labels besides, computed in any way.

If either fails, the lookup brings in values of the other part.  The mean
of each day over every machine, keyed by `day` alone, is the leak of the
previous section; so is a lookup with `.machine = k.machine + 1`, with
which the readings of machine 499 look up machine 500, a test machine.
The checker rejects any key that computes the field rather than copying
it, even one that happens to stay on the same side.

## A statistic of the whole part

A statistic of the whole training part is fitted on `train` and looked
up by every row of both parts:

```mensura
{{#include ../examples/partition-whole-statistic.mensura}}
```

`train_mean` demotes the whole key of `by_id.train`, so it is keyless
and has one row.  It is computed from the training part alone, and it
stays in that part through the `demote` and the reducer, so
`view train_mean in by_id.train` checks.  The lookups into it name no
key, so they copy no field of the predicate: a keyless statistic serves
a part only if it comes from that part or from one that flows into it.
Here `train -> test` lets the test features read it.

The same `train_features` over a mean computed from every order is
rejected: that mean reads the test orders, and `test` does not flow
into `train`.

```mensura,ignore
view mean_amount {
  orders |> demote id
         |> assume { complete }
         |> map_bags |_, b| (.mean_amount = stats.mean b.amount)
}
view train_features in by_id.train {
  by_id.train |> lookup_total mean_amount
              |> flat_map |_, r| (.gap = r.amount - r.mean_amount)
}
```

```text
error: this view is in part `train`, and it depends on rows of part `test`
of `by_id`, which does not flow into `train`; compute the statistic from
`by_id.train` instead
error: this stage made the table depend on part `test`
```

The predicate reads `id`, the whole key, so no per-field statistic is
offered.

A view in `test` may read that mean, since `test` reads itself and
`train` flows into it.

A partition's predicate reads the key, so a partition of a keyless
table, such as a [single-row store](../modelling/stores.md#a-single-row-store),
has a predicate that reads nothing: the whole table lies in the first
part whose predicate holds.

## Train, validation, and test

A partition has two parts, but a partition's source may be a view,
including a view of a part.  Three parts come from two partitions, one
inside the other:

```mensura
{{#include ../examples/partition-nested.mensura}}
```

`outer` sets the test patients aside; `inner` divides the rest into
training and validation.  The flows combine as you would expect.  The
training mean may reach validation, by `train -> validation`, and test,
by `dev -> test`, since `train` lies inside `dev`.  A training view that
reads a validation statistic is rejected by `inner`, and a training or
validation view that reads a test statistic is rejected by `outer`.

Any chain of periods nests the same way: `{ past, p3 }` with `past`
divided into `{ p1, p2 }` gives `p1 -> p2 -> p3`.  What nesting cannot
say is a flow that treats the parts of one group differently, such as
`a -> c` without `b -> c` when `a` and `b` are nested together.

A view of `inner.train` that reads a test statistic gets two messages:
the one from `outer`, which is the real cause, and one claiming it
depends on `validation`.  The checker cannot tell that test rows lie
outside `inner`'s source, so it assumes they could be in either of its
parts.  Fix the first and the second goes with it.

## Reading the errors

- ``this view is in part `train`, and it depends on rows of part `test` ``
  or ``this view's rows come from part `train`, and it depends on rows of
  part `test` ``: a value of the view was computed from rows of a part
  that does not flow into its own, declared or inferred.  The second
  message names the stage.  Compute the statistic from the part itself,
  or keep the fields the predicate reads in its key and copy them in the
  lookup key; if the dependence is intended, add the edge to the flow; if
  the view is not meant to stand in for the part, read the source
  instead.
- ``this view is in part `train` of `by_patient`, but it has rows outside
  it``, followed by the cause: the view reads the source directly; its
  rows come from the other part; or a union brought in rows of another
  part.
- ``this view does not derive from `by_patient`, so it cannot be in one of
  its parts``: the view reads nothing the partition divides.
- `` `by_patient` is a partition, not a table ``: read one of its parts,
  `by_patient.train`.
- ``partition `by_patient` has no part `validation` ``: the message lists
  the parts there are.
- ``the last part of a partition must be `otherwise` `` and `` `otherwise`
  may only be the last part``.
- ``the flow between `train` and `test` runs both ways``: two parts that
  read each other are not separated.  Keep one direction.
- ``the flow `q -> r` and `p -> q` let `p` reach `r`, so the flow must also
  state `p -> r` ``: the flow is written in full, never completed for you.
- `a partition into 3 parts is not yet supported`: write exactly two parts,
  and nest partitions for more.
