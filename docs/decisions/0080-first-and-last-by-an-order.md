# 0080: `bag.first_by` and `bag.last_by`, the value at either end of an order

## Status

Accepted.  Resolves issue #208.  Names the library family that
`0069-ordered-fold-and-unicode-join.md` (decision 6, Open question 2)
and `0078-the-row-at-an-extreme.md` (decision 3) left unnamed: the
first value and the last value of a field by an order, and the value at
the maximum and at the minimum of an order.  Builds on
`0044-last-the-arrangement-relative-reduction.md` (decision 3, the
arrangement-relative family), `0031-fold-and-scan-primitives.md`
(decision 8, the `bag` and `series` modules), `0061-scalar-modules.md`
(the `math` module), and `0075-module-scope-and-exports.md` (a module
imports a module).  Adds no primitive, no grammar production, and no
checker rule.

## Context

Four questions are asked of a group in order:

- the first value of a field by an order (the opening price, the first
  reading's status);
- the last value (the closing price, the current setpoint);
- the value at the maximum of an order (the time of the hottest
  reading);
- the value at the minimum (the label of the lowest level).

All four are one primitive at one of two combiners.  `fold_by` keeps
the value at the first row of the arrangement with `` `<:` `` and at
the last row with `` `:>` `` (ADR 0069 decision 6).  The arrangement's
first row is the row at the minimum of the key and its last row the row
at the maximum, so "first" and "at the minimum" are the same fold, and
"last" and "at the maximum" are the same fold.  A tie order is written
as the trailing components of a lexicographic key, and checked when it
ends in the row's identity (ADR 0078):

```mensura
// The time of the hottest reading, the latest among equally hot ones.
.hottest_at = fold_by `:>` (|r| r.taken_at) (|r| (r.temperature, r.taken_at)) b
```

It works, but nothing in `` fold_by `:>` `` says what it computes, and
the reader has to know which tack keeps which side.

The vocabulary around it is already fixed:

- **The row** at the maximum of an order is the `last` stage, and at
  the minimum `last (desc p)`.  ADR 0044 named it after the
  arrangement, not after time or the maximum, and declined `argmax`,
  `top`, and a dual `earliest`.  Its decision 3 makes that the rule for
  every later point reduction: "any later point-reduction takes a name
  relative to the arrangement rather than to time".
- **Every row's view** of the first and last values is
  `series.first_value` and `series.last_value`, scans that give one
  value per row.
- **Reductions to one value** live in `bag` (`bag.max`, `bag.sum`),
  and their per-row counterparts in `series` (`series.running_max`,
  `series.cumsum`).
- **The most frequent value** is `stats.mode`, over a projected bag,
  with the value order as its tie order (ADR 0078 decision 6).  It
  counts before it picks, so it is not a member of this family and is
  not changed.
- **`text` is unordered** by design (ADR 0014, ADR 0069): it can be the
  value picked (the label at the highest level) but never the order.

## Decision

### 1.  Two bindings, `bag.first_by` and `bag.last_by`

```
bag.first_by : (row -> T) -> (row -> key) -> rows -> T
bag.last_by  : (row -> T) -> (row -> key) -> rows -> T
```

`bag.first_by f key b` is `f` of the first row of `b` arranged by
`key`, and `bag.last_by f key b` is `f` of the last.  Each is a partial
application of `fold_by` at one tack, exactly as `series` binds `scan`:

```mensura
// The value at the first row of the arrangement, and at the last.
export let first_by { fold_by `<:` }
export let last_by  { fold_by `:>` }
```

The value at an extreme is the same call with the measured value
leading the key:

```mensura
import bag

view tag_summary {
  tags |> demote seq
       |> assume { complete }
       |> map_bags |_, b| (
    // The level of the first tag and of the last.
    .opening = bag.first_by (|r| r.level) (|r| r.seq) b,
    .closing = bag.last_by  (|r| r.level) (|r| r.seq) b,
    // The label at the highest level, the latest among equal levels.
    .highest = bag.last_by  (|r| r.label) (|r| (r.level, r.seq)) b,
    // The label at the lowest level, the latest among equal levels.
    .lowest  = bag.first_by (|r| r.label) (|r| (r.level, desc r.seq)) b
  )
}
```

Reasons:

- **The `_by` says an order follows**, as `fold_by`'s does: "the first
  level by `seq`", "the last label by `(level, seq)`".  A bag has no
  first element of its own, so a bare `first` would read as something
  the bag cannot give.
- **They do not shadow the `last` stage.**  The stage keeps a row and
  the binding keeps a value; `last (level, seq)` and
  `bag.last_by (|r| r.label) (|r| (r.level, r.seq)) b` are told apart at a
  glance, where `bag.last` beside `last` would be a near-homonym for a
  different shape.
- **One fold, one name in `bag`.**  "The value at the maximum" and "the
  last value" are the same computation, so `bag` binds it once.  The
  name stays arrangement-relative, as ADR 0044 decision 3 requires:
  direction is a marker (`desc`), never a second word.
- **Both ends are bound**, unlike the stage, which has only `last`.  A
  stage is grammar and a dual stage would be a second production; a
  binding is one line of library, and `series` already binds both
  `first_value` and `last_value`.  "The opening value" written as the
  last by a descending order is correct but reads as a puzzle.

### 2.  They live in `bag`

`bag` holds the reductions to one value per bag and `series` the
per-row operations, and the pair keeps that split: `bag.last_by` beside
`bag.max`, `series.last_value` beside `series.running_max`.  The
module's shape, not its primitive, says what comes back.  `bag`'s note
widens from "one `fold`" to "one `fold` or `fold_by`", and its oracle
pins the primitive and the combiner of each binding.

Unlike `bag`'s other bindings, these take a row mapper and the fiber,
not a projected bag: the order reads a sibling of the value, so the row
that carries both must be seen.  That is `series`' convention and
`stats.corr`'s, stated once in the module note.

### 3.  Arguments: value, order, bag

The value mapper, then the order key, then the bag: `fold_by`'s
positions with the combiner fixed, which `series.first_value`,
`series.cumsum`, and `stats.quantile_w p x w b` (parameters, mappers,
bag) also follow.  The bag comes last, so a partial application
`bag.last_by (|r| r.level) (|r| r.seq)` is a reducer.  It also matches
the outside precedent for the value at an extreme: SQL's
`max_by(x, y)` (DuckDB, Spark, Trino) and ClickHouse's `argMax(arg,
val)` both take the value first and the order second.

### 4.  `math.argmax` and `math.argmin` are synonyms

```mensura
import bag

export let argmax { bag.last_by }
export let argmin { bag.first_by }
```

`math.argmax f key b` is `bag.last_by f key b`, the value of `f` at the
row where `key` is largest, and `math.argmin` is `bag.first_by`.  The
arguments are the same, and the tie order is written the same way, as
the trailing components of a lexicographic key:

```mensura
// The label of the hottest reading, the latest among equally hot ones.
.hottest = math.argmax (|r| r.label) (|r| (r.temperature, r.taken_at)) b
```

Reasons:

- **Readers search for `argmax`.**  It is the name every numeric
  library and most query engines give this question, and a reader, or
  a model writing a program, who does not find it will write the fold
  by hand or reach for a stage that keeps a row.  A synonym costs one
  line and points at the one definition.
- **A synonym, not a second definition.**  The binding is `bag`'s
  binding, so there is still one fold with one meaning, and the oracle
  pins that the two are the same.  ADR 0078 declined a twin *reducer*
  (Alternative 1) and ADR 0044 declined `argmax` as the *stage's* name;
  neither is reopened.  The arrangement-relative name stays the one
  `bag` defines and the book teaches first.
- **In `math`, not `bag`.**  `math` is where numeric libraries keep
  `argmax`, and `bag` keeps one name per fold.  `math` reaches `bag`
  through an import (ADR 0075 decision 4); `bag` imports nothing, so
  there is no cycle.  `math`'s scalar conventions (markers lift,
  undefined is `!`) do not apply to the pair, and its note says so.

The meaning differs from numpy's and pandas' `argmax`, which return a
position or an index label.  Here the result is the value of the given
mapper at the extreme row: a label, a time, a reading.  The position's
analogue is the mapper that returns the row's key column,
`math.argmax (|r| r.taken_at) (|r| (r.temperature, r.taken_at)) b`.

### 5.  Demands and markers are `fold_by`'s

Nothing is added or relaxed; the bindings inherit, through
substitution, exactly what `fold_by` demands (ADR 0069 decision 4, ADR
0078 decisions 2, 4, and 5):

- **A tie-free order**: by a grading over the key columns and the
  columns the order projects, by an order over every column, or by
  `assume { arranged }`.  A measured value alone (`|r| r.level`) is
  rejected until the order ends in the row's identity.
- **Completeness** at the current key: the last of some of the rows is
  not the last row.
- **Total values and key**: a missing or failed value is not skipped;
  the mapper states a default (`??`, `!!`) or the rows are filtered
  first.  A placement for missing values in the order is a leading
  component, as ADR 0078 decision 4 writes it.
- **The result is total** inside `map_bags`, since a fiber is never
  empty; after `dense`, a filled window has no rows and the column is
  missing (`?`), never `invalid` (`!`).

When the value is the order itself, `bag.max b.level` is the better
spelling: it needs no tie-free order, since equal values are
indistinguishable.  `bag.last_by (|r| r.level) (|r| r.level) b` is
accepted, and rejected only where `level` can tie.

### 6.  What does not change

The `last` stage, `series.first_value`, `series.last_value`, and
`stats.mode` keep their names and meanings.  `fold_by` at a tack stays
valid; the bindings are its names, not a replacement.  No formal work
follows: a partial application of `fold_by` is covered by
`foldByFiber`'s theorems (ADR 0069 decision 7, ADR 0078 decision 7).

## Consequences

- `bag` exports two more names, and its note and oracle widen to
  `fold_by`.  `math` exports two more, imports `bag`, and its oracle
  pins that each synonym is `bag`'s binding.
- The book spells the first value, the last value, and a field at an
  extreme with `bag.first_by` and `bag.last_by`, and names
  `math.argmax` and `math.argmin` beside them, with an example that
  returns a label; `` fold_by `:>` `` remains on the `fold_by` page as
  what they mean.
- ADR 0069's Open question 2 and ADR 0078 decision 3's unnamed binding
  are closed.
- **Tests that would pin it**: the oracles; a corpus program with
  first, last, and an extreme under a lexicographic tie order, through
  both modules; runtime values with ties broken by the second key
  component and by `desc`; one rejection row showing that a binding
  inherits `fold_by`'s tie rule.

## Alternatives considered

Names:

1. **`first` and `last`.**  Shorter, and the earlier recommendation.
   Declined: `bag.last` is a near-homonym of the `last` stage with a
   different shape (a value, not a row), and a bare `first` of a bag
   reads as an element the unordered bag does not have.  The `_by`
   suffix carries the order into the name, as `fold_by`'s does.
2. **`first_value` and `last_value`, in `bag`.**  The SQL names, but
   SQL's `FIRST_VALUE` is a window function, which is what `series`'
   bindings of that name are.  The same name with two shapes in two
   modules invites the wrong one.
3. **`at_max` and `at_min`.**  Reads as the value at the extreme, but
   is direction-bearing, and either duplicates `first_by`/`last_by` or
   replaces them, so that "the last reading's value" is spelled
   `at_max (|r| r.level) (|r| r.seq) b`.
4. **`max_by` and `min_by`.**  The strongest outside precedent (DuckDB,
   Spark SQL, Trino, with this argument order; Kotlin's `maxBy` and
   Rust's `max_by_key` return the element).  Declined as the primary
   names for the reasons ADR 0044 declined `argmax`: direction-bearing,
   so the dual is a second word rather than `desc`; and beside
   `bag.max` it reads as "the maximum of the value" rather than "the
   value at the maximum of the order".  It also reads poorly for first
   and last by time.
5. **`arg_max` and `arg_min`** (ClickHouse `argMax`, DuckDB `arg_max`),
   or pandas' `idxmax`, as the synonyms.  `argmax` is the spelling
   numpy, pandas, and most numeric code use, so it is the one searched
   for; `idxmax` names the index label, which is one field among
   others here.
6. **No synonym.**  One name per fold, the book teaching `bag.last_by`
   with the value leading the order.  Declined: the reader who looks
   for `argmax` and does not find it is the cost, and a synonym in
   another module does not add a second definition.
7. **The synonyms in `bag`**, beside `first_by` and `last_by`.
   Declined: two names for one fold in one module, the twin ADR 0078
   refused; in `math` the synonym is where the reader looks and `bag`
   keeps one name.
8. **`last_by` only**, as the stage has only `last`.  Consistent, but
   the first value is common enough, and cheap enough in a library,
   that spelling it as the last by a descending order is a cost with no
   gain.

Placement and shape:

9. **In `series`**, beside `first_value` and `last_value`, where
   `bag`'s note sends the ordered siblings.  Declined: `series`
   returns one value per row, and a reduction there would break the
   module's shape.
10. **A new module** (`order`) for two bindings.  Declined: a module
    per pair of functions scatters the reductions.
11. **The order first** (`bag.last_by key f b`, "at the last of `key`,
    the value `f`").  Declined: it departs from `fold_by`'s and
    `series`' positions, and the bindings would stop being partial
    applications.
12. **A new reducer** keeping one field of the row at an extreme.
    Declined: `fold_by` already is that reducer (ADR 0078 decision 3).
