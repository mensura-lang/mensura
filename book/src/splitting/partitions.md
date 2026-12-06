# Partitions and `require`

The previous page ended on a warning: a group statistic looked up into a
table carries information from other rows, and once that table is split
into a training set and a test set, a test patient's age can end up inside
a training row.  This page shows how to declare the split once for the
whole program, how to state what each feature table must not depend on,
and what the checker says when a pipeline breaks it.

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
table and a test table built from them never share a patient.

## Demanding facts with `require`

`require { ... }` is a pipeline stage that states facts the table must
satisfy at that point.  It passes the table through unchanged; if a fact
does not hold, the program does not compile.  Two facts are about a part:

- **`confined by_patient.train`**: the table's values depend on no row of
  a part that does not flow into `train`.  For a training table, that means
  no test row influenced any value in it.
- **`supported by_patient.train`**: every row of the table is a row of the
  training part.

You rarely write the first one.  A view that reads a part is confined to
that part without being asked: the checker looks at where the view's rows
come from, and if they all come from `by_patient.train`, the view's values
must not depend on a part that does not flow into `train`.

Here is a training mean applied to both parts:

```mensura
{{#include ../examples/partition-fit.mensura}}
```

`train_mean` is computed from `by_patient.train` alone, so it is confined
to `train`, as its rows demand.  Its rows are cohorts, not patients, so it
is not supported on `train`, and it does not ask to be.  `train_features`
reads only the training part and the training mean, so it is confined to
`train`, and its `require` checks that every row is a training patient.
`test_features` reads training values through the lookup, and the flow
`train -> test` allows that; its rows are all test patients.

The two facts come apart, and a feature table usually needs both.  Being
confined says where the values came from; being supported says which rows
are there.

## When nothing is demanded

Two kinds of view demand no confinement:

- A view over the source itself, `patients`, has no part to be confined
  to.  A descriptive table of the whole population is written this way,
  and reading the source instead of a part is how a view says it is not
  meant to stand in for one.
- A view whose rows come from both parts, such as a `union` of
  `by_patient.train` and `by_patient.test`.

A third kind needs care: a view whose rows come from a different table
but whose values come from a part.  Say the program also has a registry
of cohorts, and a per-cohort table carries the training mean:

```mensura,ignore
registry cohorts {
  unit { Cohort }
  attr { region: string }
}

view cohort_features {
  cohorts |> lookup train_mean |k, r| (.cohort = k.name)
          |> require { confined by_patient.train }
}
```

The rows are cohorts from the registry, so they do not say which part the
table stands in for, and nothing is demanded by default.  If this table is
training data, say so with `require { confined by_patient.train }`.  With
the `require`, looking up a mean over every patient in place of
`train_mean` is rejected; without it, the leak compiles.  This is the case
`confined` is written for: the rows cannot name the part, so you do.

Support has no default: a fitted statistic like `train_mean` is not
supported on its part, and should not be rejected for it.  Write
`require { supported ... }` on the tables whose rows must lie in one part,
such as the feature tables handed to a learner.

## The leak, as a compile error

Compute the cohort mean from every patient instead, the shape of the
previous page:

```mensura,ignore
view cohort_mean {
  patients |> demote id
           |> assume { complete }
           |> map_bags |k, b| (.mean_age = bag.sum b.age / cast[real] #b)
}
view train_features {
  by_patient.train |> lookup_total cohort_mean |k, _| (.cohort = k.cohort)
                   |> flat_map |_, r| (.gap = r.age - r.mean_age)
                   |> require { supported by_patient.train }
}
```

Every row is still a training patient, so the `require` holds, but
`mensura check` rejects the view with two messages:

```text
error: this view's rows come from part `train`, and it depends on rows of
part `test` of `by_patient`, which does not flow into `train`; compute the
statistic from part `train` and look it up where it is needed
error: this stage made the table depend on part `test`
```

The first points at the view's name, the second at the `lookup_total`, the
stage that brought test rows in.  The fix is the one the message names:
compute the mean from `by_patient.train`, as `train_mean` does above.

Writing `require { confined by_patient.train }` checks the same fact at a
chosen point of the pipeline, and its message begins "this table depends
on rows of part `test`".

The flow, not the pipeline, decides what is allowed.  With `flow { }` in
place of `flow { train -> test }`, the program above is rejected at
`test_features`: applying a training statistic to the test part is then
not permitted.

## Where support is lost

A table keeps its rows in a part as long as each row is still a row of
that part and the field the predicate reads is still in the key, unchanged:

- Stages that keep or filter rows (`flat_map`, `lookup` on the left,
  `assume`, `require`) keep it.
- `union` with rows of the other part, or with the whole source, loses it.
- `demote id` loses it here, since `id` is the field `k.id < 500` reads:
  the key no longer says which part a row belongs to.  Demoting a field the
  predicate does not read keeps it.
- Reading `patients` directly, rather than a part, never had it: its rows
  lie in both parts.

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

- ``this view's rows come from part `train`, and it depends on rows of
  part `test` ``: a value of the view was computed from rows of a part
  that does not flow into the one its rows come from.  The second message
  names the stage.  Compute the statistic from the part itself; if the
  dependence is intended, add the edge to the flow; if the view is not
  meant to stand in for the part, read the source instead.
- ``this table depends on rows of part `test` of `by_patient`, which does
  not flow into `train` ``: the same failure, found by a written
  `require { confined ... }`.
- ``this table has rows outside part `test` of `by_patient` ``, followed by
  the cause: the table reads the source directly; a field the predicate
  reads is no longer carried unchanged in the key; its rows lie in the
  other part; or a union brought in rows of another part.
- ``this table does not derive from `by_patient`, so it has no part to be
  confined to``: the table reads nothing the partition divides.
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
