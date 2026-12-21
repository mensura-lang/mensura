# Views

A **store** holds observations that arrive from outside.  A **view** holds rows
that are *computed* from other tables by a pipeline.  It is the first
declaration that hosts the transforming algebra: where a store enumerates its
columns in attribute blocks, a view names a pipeline and lets the algebra
decide what comes out.

```mensura
{{#include ../examples/view-celsius.mensura}}
```

`readings` is the bag store of
[Recurring observations](../modelling/stores.md#recurring-observations): each
machine carries a bag of kelvin readings, keyed by the machine itself.  The
`|>` pipe feeds it to `flat_map`, which rewrites each reading into one carrying
a `celsius` column.  The view's schema, its key columns, and its tracked
properties are whatever that pipeline produces; a view has no attribute block
because it declares nothing, it computes.

## The body is a block

A view body is an ordinary block: zero or more `let` bindings, then a trailing
expression of table type that is the materialized result.  Naming an
intermediate table with `let` is how you fork a pipeline, binding a table once
and using it more than once.

```mensura
{{#include ../examples/view-fork.mensura}}
```

Here `split` routes each row wholly to one side of a pair by a predicate over
the key, and `union` merges the pair back into one table.  Because the key is
the machine, the split routes whole machines: every reading of `m-01` lands on
the same side.  That is the point of keeping the entity as the key (see
[What the types track](../concepts/what-the-types-track.md)): the boundary a
split draws coincides with the entities that must not leak across a
train/test divide.  There is no special pipeline grammar: stages compose left
to right, `let` names a table, and a tuple brings several tables together for
a merge like `union`.

To work with one side on its own, name the sides as you bind the pair:

```mensura
{{#include ../examples/view-split-sides.mensura}}
```

`let (_, rest)` binds each side of the split to a name: the first is the side
where the predicate holds, the second the side where it does not, and `_`
discards a side you do not need; a named side nothing reads is an error,
as is any `let` nothing reads.  Each name is an ordinary table, so `rest`
carries on into a `flat_map`, and a view may end in either side.  The sides
keep what the split established: they share no machine.

## Aggregating over a bag

In a bag store the bags are already there: the machine is the key, and its
readings are the bag.  `map_bags` folds each machine's bag to a single
record.

```mensura
{{#include ../examples/view-aggregate.mensura}}
```

The stage with an obligation is the reducing `map_bags`: a fold like `max`
over a bag with rows missing is silently wrong, so the reducer *consumes* a
[completeness](../concepts/what-the-types-track.md) fact, "every bag is
whole," which must be established upstream.  A raw `store` does not carry it:
unlike a `registry`, which is a complete census by construction, a store
accumulates observations that can have gaps (a machine offline for a stretch
leaves holes in its bag), so completeness is a claim you make, not a given.
`assume { complete }` makes that claim by fiat, locally and visibly.  (A
`map_bags` over a default store's own key needs no such discharge: with at
most one row per key, a present bag is already whole.)

Declaring the source a `registry` instead removes the discharge entirely:
the same pipeline with no `assume` compiles, because the declaration is the
sole intake for its observations and so its bags are whole by construction.
That is the difference the keyword buys, at the registry's own key (a
coarsened key is another matter, below), and it is the only difference: a
registry's body, its storage, and its reads are a store's exactly.
[Registries](../modelling/registries.md) takes that apart properly, including
what the promise cannot cover.

Counting comes in two kinds, and they are spelled differently:

```mensura
{{#include ../examples/view-counting.mensura}}
```

`#b` counts the rows of the bag, a row whose `score` is missing included.
`bag.count_known b.score` counts only the rows whose `score` is present,
which is what `COUNT(score)` means in SQL.  Writing `#b.score` is an error:
picking out one column keeps every row, so it could only ever repeat `#b`,
and the checker points you to the two spellings above instead.  Unlike
`bag.max`, `bag.count_known` accepts an optional column, since a missing
value is exactly what it counts as zero.

Over a `bool` column, `bag.count_known` still counts present values, true
and false alike, not the true ones.  To count how many rows are true, write
`bag.count_true b.active`.  To count the values that pass any other test,
give the test to `bag.count_if`: `bag.count_if (|t| t > 30.0) b.temperature`
counts the hot readings, and `bag.count_if (|r| r.active and r.score > 0.5)
b` tests whole rows.

The test must answer yes or no for every row, so a missing value needs an
answer too.  Over an optional column, say what it counts as:
`bag.count_if (|v| v ?? false) b.active` counts a missing value as not
true.  `bag.count_true` over an optional column is an error rather than a
guess.

Means, standard deviations, quantiles, and correlations are reductions too,
in the bundled `stats` module: see
[Descriptive statistics](statistics.md).

## Windows: the other shape of `map_bags`

A reduction collapses each bag to one row.  The other thing you can do with a
bag is walk it *in order*, emitting one row per input row: a running maximum,
the previous reading, a rank.  Those are windows, and they are the same
`map_bags` with a different return.

```mensura
{{#include ../examples/series-windows.mensura}}
```

Three things are worth reading off that.

**The order is named at the operator, not carried by the store.**  A bag store
has no row order, so a window says which order it means, here `|r| r.taken_at`.
Both lambdas take a row: one pulls out the value to accumulate, the other the
key to sort by.  You need both from the same row, which is why the trailing
argument is the bag of rows `b` rather than a single projected column.

**Completeness follows the combiner, not the shape.**  `running_peak` needs
the same fact the reduction above consumed, and for the same reason: a
running maximum's last row *is* the maximum, and every one of its rows folds
the readings so far, so a gap early in the bag corrupts every later output
exactly as it corrupts a fold.  The `assume { complete }` in the example is
that demand made visible; it would be incoherent for `max` to carry the
obligation while a running maximum computed the same number without it.
`previous` is different: "the reading before this one" is a claim about the
readings you *have*, honest whether or not some were lost, so `lag` (and
`lead`, `first_value`, and `last_value`) demand nothing.  The line is per combiner: a scan
that contains its reduction carries the reduction's obligation, and one that
only relates neighbouring present rows does not.

**But a window demands something a fold does not: the order must be
unambiguous.**  If two readings share a `taken_at`, there is no single right
way to arrange them, and a running total would depend on which one the storage
happened to hand over first.  So a scan asks the same kind of question the
reducer asks about completeness, and gets an answer the same two ways.

The example above answers it by *construction*.  `taken_at` is part of the
identity, so at most one reading exists per `(machine, taken_at)`; `demote`
moves the time out of the key while keeping that fact, and within each
machine's group the time is unique.  Nothing is claimed, because nothing needs
to be.  This is the shape worth reaching for, and it is also just honest
modelling: a reading really is identified by when it was taken.

**An order can be several columns.**  Write them in parentheses,
`|r| (r.temperature, r.taken_at)`: rows are compared on the first, and on
the next only when they are equal on the ones before.  The later columns
are the **tie order**, and when the order ends in the columns that
identify a row, it has no ties, whatever the first columns are: two rows
equal on all of them are the same row.  So ranking readings by temperature
becomes unambiguous by adding the time:

```mensura,ignore
readings
  |> demote taken_at
  |> assume { complete }
  |> map_bags |k, b| (.hottest = series.rank (|r| (desc r.temperature, r.taken_at)) b)
```

Among equally hot readings, the earlier one ranks first.  The compiler
checks this the same way it checked the single column: the columns the
order reads, together with the key, must identify the row.  An order that
reads every column of the row is also accepted, since two rows equal in
every column cannot be told apart, and keeping either is keeping the same
row.  When the order can still tie, the error names the columns that would
end it.

When the order genuinely can tie, and any of the tied rows will do, say so:

```mensura,ignore
readings
  |> assume { arranged }
  |> assume { complete }
  |> map_bags |k, b| (.hottest = series.rank (|r| desc r.temperature) b)
```

Ranking by temperature is ambiguous on purpose here, so the claim is the
honest thing to write.  An order the compiler can neither prove nor see
claimed is an error, not a guess.  The second claim is the completeness rule
from above wearing a different hat: a rank is a running count, so it is a
scan that contains its reduction, and a rank over a bag whose wholeness
nobody vouched for is a rank among the rows that happened to arrive.  Both
assumptions are visible, which is the point.  A rank that gives equal
temperatures the same place needs no claim at all: see
[Places in an order](#places-in-an-order-map_ranked).

**`previous` is optional and the others are not.**  Nobody wrote a rule for
that.  `series.lag` is an *exclusive* scan: each row sees the fold of the rows
strictly before it, and the earliest row in each group has nothing before it.
The value it would report has no answer, so the column carries a missing value
and the type says so.  Its inclusive sibling `running_max` has no such hole,
because every row sees at least itself.  `series.lead` is the mirror image: it
is `lag` under the reversed order, so there the *last* row is the missing one.

Descending order is marked on the key value (`desc r.temperature`), not on the
operator, so each part of a key can go its own way: `(desc r.temperature,
r.taken_at)` is hottest first, earliest first among equals.  A `desc` in
front of a whole order, `desc (r.temperature, r.taken_at)`, turns every
part around.

The window vocabulary is a library, not language: `cumsum`, `rank`, `lag`,
`lead`, `first_value`, `last_value`, `running_min`, and `running_max` are
ordinary definitions in the bundled `series` module, each one a `scan` or a
`prescan` at a chosen combiner.  You can read them, and the reason `lag`'s first row is missing is
visible in its definition rather than buried in the compiler.

## Folding in order: `fold_by`

Some reductions depend on order but still give one value per bag: the
labels of a sensor's tags listed in sequence, a smoothed level, the level
of the last tag.  `fold_by` is that reduction.  It takes `scan`'s
arguments, a combiner, the value to fold, and the key to order by, and
keeps only the end: the bag is sorted by the key, and the values are
combined left to right, the first one starting the fold.

```mensura
{{#include ../examples/fold-by.mensura}}
```

**The combiner can be any function**, written `|acc| |x| ...`: the value
so far, then the next value.  `fold` needs a combiner from its short list
because a bag has no order, so only a combiner that ignores the order gives
one answer.  `fold_by` fixes the order with the key, so the answer is
determined whatever the function does.  The function must return the type
it folds, so `|acc| |x| 0.8 * acc + 0.2 * x` over a `real` is fine and one
that returns an `int` is an error.  Write the two arguments one at a time:
`|acc, x| ...` takes a single pair.  The operators in backticks work too,
so `` fold_by `:>` `` keeps the last value and `` fold_by `<:` `` the
first.

**The first and the last value have names.**  `bag.last_by` is
`` fold_by `:>` `` and `bag.first_by` is `` fold_by `<:` ``, with the
same value function, order, and bag: `.latest` and `.last` are the same
column.

**Joining texts is the same reduction.**  `unicode.join ", "` puts `", "`
between two texts, so folding with it lists the bag.  The order comes from
the key, never from the text: text has no order in Mensura.  To list
numbers in numeric order, order by the number and write it in the value
function, as `.seqs` does, so `9` comes before `10`.

**Its demands are a reducer's and a scan's.**  The result speaks for the
whole bag, so it needs completeness, like any reduction.  And the order must
be unambiguous, like any scan: here `seq` came out of the key, so no two
rows of a sensor share it.  When the order can tie, end it in the columns
that identify the row, as `.highest` does with `|r| (r.level, r.seq)`, or,
if any order among the tied rows will do, claim it with
`assume { arranged }`; otherwise the compiler reports it.  With such an
order, `bag.last_by` gives a value of the row at the largest key:
`.highest` is the label of the tag with the highest level
([The row at the largest value](../windows/over-time.md#the-row-at-the-largest-value)).

Missing values do not enter the fold: give a default with `??` in the
value function, or filter the rows first.  A bag is never empty, so the
result always has a value; after `dense`
([Finality and the grid](../windows/finality.md)), a filled row has none,
and the column is optional.

## Places in an order: `map_ranked`

A rank, the readings at or below a temperature, a median: each needs to
know where an element stands among the others, and equal values are
common.  `map_ranked` gives each element of a bag its place.  Its mapper
receives two numbers before the element: `below`, how many elements have a
smaller key, and `through`, how many have a key no larger, the element and
its equals included.

```mensura
{{#include ../examples/map-ranked.mensura}}
```

**Ties need no claim.**  Readings with equal temperatures get the same
`below` and the same `through`, so the result does not depend on how the
equals happen to be stored, and the compiler asks for no
`assume { arranged }`.  Three readings of `21.5` above one of `20.0` all
get `below = 1` and `through = 4`, and they cover places 2 to 4.  The
mapper says what a tie means: `below + 1` is the first place they cover,
as SQL's `RANK` reports, `through` the last, and the average of the two
the midrank.

**The first function is a weight.**  With `(|_| 1)` the two numbers count
elements.  With a column, they add it up instead: when a row stands for
`repeats` observations, `.observed` is the number of observations at or
below each temperature.  The weight is a number, possibly with a unit, it
must be present, and a sum of `real` weights is exact, like every sum.

Over the bag of rows the result has one value per row, like a `scan`.
Over a column, such as `b.temperature`, it is a bag of values that a
`fold` can reduce: this is how `stats.median` and `stats.quantile` find
the middle values ([Descriptive statistics](statistics.md)).  The key
follows a scan's rules, `desc` included, and like every reduction the
places need a whole bag, so completeness is required.  The bag is sorted
once, so a place costs no more than sorting.

## Coarsening a composite key

Time sometimes belongs in the key: keying a history by `(machine, ts)` is
how a program declares that validation happens at the timestamp level.  Such a
store is a default store again, one row per `(machine, ts)`, and folding per
machine now means *coarsening* the key first: `demote ts` drops `ts` out
of the key, so rows that differed only in their timestamp share the key
`machine` and form one bag.

```mensura
{{#include ../examples/view-coarsen.mensura}}
```

`demote` itself only rekeys: its result is an honest bag of whatever
rows are present, so it demands nothing.  But it does not carry a
completeness fact across the coarsening either.  Completeness is about
the current key, and a `(machine, ts)` row that was never recorded has
no bag to be partial at the fine key; merge the keys and that absence
becomes a hole *inside* the machine's bag.  So the claim is made where
the fold happens: the `assume` sits after the `demote`, at the key the
reducer folds.  The obligation is the reducer's, exactly as above.

`demote ts` names the column that leaves the key.  `group_by machine`
names the key that stays instead, and is the same stage here: the
checker works out that `ts` leaves.  Stating the key you want keeps the
stage right when the input's key grows, say by a window upstream.  The
key columns `group_by` keeps stay in their order, and any attribute it
names joins the key after them, as with `promote`.  A `group_by` may do
both: over a table keyed by `id`, `group_by category` moves `id` out of
the key and then `category` in, so each category holds a bag of the
rows that had it.  It groups by columns only: to group by a computed
value, compute it as a column in a `flat_map` first.

## A statistic of the whole table

`group_by ()` makes the whole table one bag, whatever its key.  The
result has no key at all: it is **keyless**, and a keyless table has a
single fiber, so a reducer over it gives at most one row.

```mensura
{{#include ../examples/view-whole-table.mensura}}
```

`amount_summary` has no key columns and one row, holding the count and the
mean amount of every order.  The `assume { complete }` is the reducer's
obligation, as for any coarsened bag: it claims that `orders` holds
every order the mean is about, which is what a whole-table mean
silently assumes everywhere else.

Over an empty `orders` there is no bag to reduce, so `amount_summary`
has **no row**, not a row of missing values: the count of an empty table
is no row rather than `0`.  `demote` of every key field, as
`demote cohort id`, is the same stage.

Every row can read a keyless table with a lookup that names no key; see
[Looking up a whole-table statistic](../splitting/lookup.md#looking-up-a-whole-table-statistic).

## What a view tracks

A view carries the same content and qualifiers as any table (see [What the
types track](../concepts/what-the-types-track.md)), each derived from the
pipeline, not declared:

- **Content**: the key and non-key columns the pipeline yields.
- **Cardinality**: `singletons` (at most one row per key) or `bag`.  A view that
  ends in a summarizing `map_bags` is `singletons`; one that ends in a
  bag-shaped stage is `bag`.  A view declares no cardinality the way a store
  does: the pipeline decides, and a derived table may genuinely be a bag.
- **Totality**: whether each value is known or may be missing.
- **Completeness** and **lineage**: carried as the pipeline carries them.

## Constraining a view with a shape

A view may claim a shape with the same `: Shape` clause a store uses.  The claim
constrains the view's *output*, and the check is the store conformance check
run against the computed schema rather than a declared one.

```mensura
{{#include ../examples/view-shape.mensura}}
```

This is the `celsius` view from the top of the page with a `: Celsius` shape
claim added.  Its `flat_map` stage rewrites each reading row for row, so the
output is still a bag of `celsius` values per machine: the shape says so with an
`attr*` block, and the conformance check confirms both the column and the
cardinality.  A shape written with plain `attr` blocks demands `singletons`
instead; `hottest` above could claim one, since its reducing `map_bags`
leaves one row per machine.

## Reading another view

A view can be the source of another view.  Anywhere a pipeline names a store,
it can name a view instead, so a derived table that several views need is
written once and shared.

```mensura
{{#include ../examples/view-chain.mensura}}
```

`hottest_celsius` reads `celsius` as it would read a store, and sees
everything the checker worked out about it: its columns, its cardinality,
which values may be missing, and whether each bag is complete.  Nothing is
forgotten at the view's name, so reading a view checks exactly as if its
pipeline had been written in place with `let`.  Here `celsius` rewrites row
for row and keeps each machine's bag of readings, so the reducing `map_bags`
downstream still carries the completeness obligation from
[Aggregating over a bag](#aggregating-over-a-bag), and the `assume` sits where
the fold happens.

A view cannot read itself, directly or through other views: a view is
computed from its sources, so a cycle among views is an error.  The order in
which views are declared does not matter.

## Creating a view

`mensura run` materializes a view the same way it creates a store: it scans the
sources, evaluates the pipeline, and writes the result to a table that can be
queried like any other.  A view is recomputed from its sources on each run, so
re-running an unchanged program leaves the same rows.  When one view reads
another, the one it reads is computed first, and once per run however many
views read it.

The chapters that follow look at the row operations most worth seeing on
their own: [`flat_map`](flat-map.md), which rewrites and expands rows,
[`filter`](filter.md), which keeps the rows that meet a condition, and
[`pivot`/`unpivot`](pivot.md), which move between long and wide form.
