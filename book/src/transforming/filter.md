# Keeping rows with filter

`filter` keeps the rows that meet a condition and drops the others.  Its
key-first lambda receives the key and one value row and returns a `bool`:
the row is kept when it is `true`.  The rows it keeps are unchanged.

```mensura
{{#include ../examples/filter-degraded.mensura}}
```

`attention_needed` keeps the degraded machines.  The rows keep every
column, and since `filter` only removes rows, the result is still
`singletons`.

## A condition that may be missing

A comparison with a value that may be missing may itself be missing, and
`filter` does not guess what that means.  State it: `(r.level >
r.previous) ?? false` drops the rows where the comparison cannot be made,
and `?? true` keeps them.  Without one, the condition is an error.

A `filter` also tells the rest of the pipeline what it learned.  After
`filter |_, r| not (r.previous is missing)`, or after the `?? false` form
above, every kept row has a `previous`, so the column is no longer
optional (see [Missing and invalid values](missing-and-invalid.md)).

## Filtering and computing

A `filter` reads the row as it is.  To keep rows by a value you compute,
compute it first with a [`flat_map`](flat-map.md) and filter on the new
column, as `priced` does there with `net`.

When the computation itself needs the condition, such as a division that
is only defined for a positive divisor, guard it where it is computed and
let the uncovered rows be missing, then drop them:

```mensura
{{#include ../examples/filter-guarded.mensura}}
```

The `if` runs the division only on a positive level, so it cannot fail,
and the `filter` drops the rows it did not cover.  On the kept rows
`inverse` is present.

## Conditions on a group

A `filter` sees one row at a time, so on a `bag` it keeps or drops each
row on its own.  A condition on a whole group, such as "the machines whose
mean temperature is above a limit", needs the group's value first:
compute it with [`map_bags`](views.md#aggregating-over-a-bag), then filter
that result, or bring the value back to each row with a
[`lookup`](../splitting/lookup.md) and filter there.
