# Windows over time

Two different things get called windows, and the difference matters enough to
name up front.

The [Views](../transforming/views.md#windows-the-other-shape-of-map_bags)
chapter walked a bag **in order**: a running maximum, the previous reading, a
rank.  Those windows are about *rows* and their positions, and they answer
"what came before this one".

This chapter cuts **time** into intervals.  These windows are about the clock,
and they answer "what happened between ten and quarter past", including the
answer no positional vocabulary can give: *nothing happened*.  A reading's
predecessor always exists somewhere in the bag; a quarter-hour with no
readings is a quarter-hour with no readings, and after this chapter and the
[next](finality.md) you can say so.

## The operation

`window w p size stride` replicates each row into every window that contains
its point `p`, and adds the window's start as a fresh key column `w`.

```mensura
{{#include ../examples/window-tumbling.mensura}}
```

`w` is a column the operation *creates*, so it must not already exist; `p` must
exist, and it stays where it was.  A row with point `p` lands in every window
`w` where `w <= p < w + size`.

The extents are compile-time constants of the point's difference type: for an
`instant`, durations like `15.0 * si.minute` from the bundled `si` module.  A
duration is a real quantity; `15 * si.minute` is the same duration, since an
integer literal beside a `real` reads as one.  (Dimensioned attribute types
get their own chapter; here the durations are only arguments.)

## Where the windows are

**Window starts lie on the stride grid anchored at the domain's zero**, which
for an `instant` is the epoch.  Nothing is declared and nothing depends on the
data: a fifteen-minute grid lands on `:00`, `:15`, `:30`, and `:45` past each
UTC hour, so a reading at `10:07:31.221Z` gains exactly one window start,
`10:00:00.000Z`.

Two consequences worth knowing before you are surprised by them.  The alignment
is to UTC rather than to plant-local time, because an `instant` is a moment on
the physical timeline and carries no zone.  (A `datetime`, a clock
reading, cannot order a window at all: the clock jumps when it changes,
so convert it with `calendar.instant_in` and a zone first.)  And because placement is arithmetic
rather than a decision, two runs of the same program over the same data agree,
which is what lets a window's result be published.

## Tumbling, sliding, and gaps

There is one operation, not a family.  What the arguments say:

- `stride == size`: **tumbling**.  The windows tile the timeline, so each row
  lands in exactly one, as in the example above.
- `stride < size`: **sliding**.  The windows overlap and each row lands in
  `size / stride` of them.

```mensura
{{#include ../examples/window-sliding.mensura}}
```

- `stride > size`: gaps between the windows, and a row whose point falls in
  one lands in no window at all.  This is legal, and occasionally exactly what
  is wanted: sampling one minute in each hour.

## The key grows, and so does what the compiler knows

`w` joins the key, so the table is now keyed `(machine_id, taken_at, w)`, and
the uniqueness fact grows with it.  That is not bookkeeping; it is what keeps
the *other* kind of window free of ceremony.

Recall from [Views](../transforming/views.md) that a scan over a bag demands an
unambiguous order, discharged either by construction or by a visible
`assume { arranged }`.  Because the reading time was part of the identity and
`window` extended that fact rather than resetting it, ordering inside a
window's bag is still provable:

```mensura
{{#include ../examples/window-order.mensura}}
```

No `assume { arranged }`, exactly as there would be none without the window.
The two kinds of window compose, and the time grid does not cost you the row
order.  The `...b` at the end spreads the fiber, keeping each reading's own
columns beside its `previous` value, as a spread of `r` does in a
[`flat_map`](../transforming/flat-map.md#keep-the-rest-spreading-the-row).

`lag` was chosen there for a second reason worth noticing: it relates rows
that are present, so it demands no completeness, and the view carries no
claims whatsoever.  A `series.running_max` in the same position would demand
completeness, because its last row *is* the maximum and every row folds the
readings so far.  That demand is the subject of the next chapter, which
answers it with a mechanism rather than a claim.

## An empty window is not a row

`window` **replicates rows**.  Where there is no row, there is nothing to
replicate, so a window that contains no readings does not appear in the output
at all.  Absence is the representation.

This is correct for the operation and it is a trap for a reader, because it
makes `#b` never yield zero in a windowed view: the quarter-hours in which a
machine reported nothing are not rows, so no filter over these rows can find
them.  Materializing them is a different operation, `dense`, and it is in the
[next chapter](finality.md), because it needs to know where the grid *ends*
before it can fill it in.

## The newest row per group

"The newest reading per machine" is a question about time, but the operation
that answers it is not: `last p` arranges each bag by its point `p` and keeps
the last row, the one whose `p` is maximal.  The point may be any orderable
column, so it also keeps the highest-scoring row, as
[The row at the largest value](#the-row-at-the-largest-value) shows.

```mensura
{{#include ../examples/last-newest.mensura}}
```

It is a reduction, fiber to row, so it demands both facts the ordered
vocabulary demands: the order must be unambiguous (a tie has no single last
row), and the bag must be whole (the last of some of the rows is not the
last).  Here the first is free, because the time is part of the reading's
identity, and the second is the claim the coarsening forced, as in
[Registries](../modelling/registries.md).

**`p` must already be an attribute.**  Writing `readings |> last taken_at`
with the time still in the key is rejected, and the diagnostic names the fix:
write the coarsening out, `demote taken_at`, and the completeness claim then
has somewhere to stand.  Fusing the two would leave that demand with no place
to go, since a claim before the coarsening is a claim at the wrong key and a
claim after it comes too late for the fold.  After `closed`, in the next
chapter, both facts hold by mechanism and neither claim is written at all.

## The oldest row per group

That is the same question with the order turned around, so it is the same
operation with the point marked `desc`, the marker a scan's order key already
takes:

```mensura
{{#include ../examples/last-oldest.mensura}}
```

Arranged by descending time, the last row is the oldest, so the spelling says
what it does.  Reversing an order costs nothing: the dual of an unambiguous
order is unambiguous, so `last (desc p)` demands exactly what `last p` demands
and discharges it the same way.  The parentheses matter, though.  Written
without them, the marker reads as a second argument rather than as an
annotation on the point, and the diagnostic says so.

There is no `earliest`.  Direction is a marker, one word that works on every
ordered operation, and the language prefers that to a second name for each of
them.

## The row at the largest value

"The hottest reading per machine" is `last` again, with the temperature as
the point.  But `last temperature` alone is rejected: two readings of a
machine can be equally hot, and then there is no single hottest row.  The
compiler does not pick one for you.  You say which one you mean by giving a
**tie order**: more columns after the first, in parentheses, compared only
among rows that are equal on the ones before.

```mensura
{{#include ../examples/last-hottest.mensura}}
```

`last (temperature, taken_at)` arranges the readings by temperature, and
equally hot readings by time, so the last row is the hottest, and the
latest among the hottest.  Each part of the order takes its own `desc`:
`last (temperature, desc taken_at)` keeps the earliest of the hottest
instead.  A `desc` in front of the whole order turns every part around, so
`coldest_reading` arranges by descending temperature and ascending time,
and keeps the coldest reading, the latest among equals.

**An order that ends in the row's identity has no ties.**  A machine's
readings are told apart by `taken_at`, so two readings that agree on
`(temperature, taken_at)` are the same reading, and the compiler knows
it: no claim is needed.  When an order can still tie, the error names the
columns that would end it, and only then `assume { arranged }`, the claim
that the data has no ties, which you write when any of the tied rows will
do.

**An order over every column has no ties either.**  When the order covers
every column of the row, two rows it cannot tell apart are equal in every
column, and keeping either keeps the same row:

```mensura
{{#include ../examples/last-every-column.mensura}}
```

The tie order is any column with an order, so it can also carry a
preference.  Missing values have no place in an order, so a column that
may be missing is not accepted as a point.  To say where its missing
values go, compute a column that says whether the value is present, and
put it first: with `.present = if r.setpoint is missing then 0 else 1` and
`.level = r.setpoint ?? 0.0` computed by a `flat_map`, `last (present,
level, taken_at)` keeps the highest setpoint, and a reading with none only
when no reading of the machine has one.

**A field of that row.**  To keep only a value of the row at the maximum,
beside other aggregates of the bag, use `bag.last_by` with the same order:
`bag.last_by (|r| r.taken_at) (|r| (r.temperature, r.taken_at)) b` is the
time of the hottest reading.  The first function says which value to
keep, the second what to order by.  `bag.first_by` keeps the value at the
first row instead, the one at the minimum, and with an order by time the
two are simply the first and the last value:

```mensura
{{#include ../examples/value-at-extreme.mensura}}
```

`math.argmax` and `math.argmin` are the same two functions, `bag.last_by`
and `bag.first_by`, under the names numeric code uses.  They give the
value of the first function at that row, here a status, not a position
or an index label as numpy's and pandas' `argmax` do; for the time of the
hottest reading, ask for `r.taken_at`.  The order and its ties follow
the rules above: an order that can tie, such as `(|r| r.temperature)`
alone, is rejected until it ends in `taken_at`.  Both are `fold_by` at
`` `:>` `` and `` `<:` ``
([Folding in order](../transforming/views.md#folding-in-order-fold_by)).

**Every tied row.**  To keep *every* row that ties for the maximum, give
each row its place with
[`map_ranked`](../transforming/views.md#places-in-an-order-map_ranked) at
weight one: a row is at the maximum exactly when its `through` equals
`#b`.  That needs no tie order, since tied rows get the same place.
