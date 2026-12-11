# 0065: `lookup_total` requires a match for every row

## Status

Accepted and implemented.  Issue #164.  Changes the meaning of
`lookup_total` given in `0025-nomenclature-consistency-sweep.md` (a
lookup and a filter in one stage).  Touches `07-pipelines.md`,
`09-typing-reference.md`, `docs/toolkit/06-serving.md`,
`docs/toolkit/08-batch-io.md`, the evaluator, and the book.  The
grammar, the checker, and the storage are unchanged.

## Context

`lookup_total` drops a row whose key finds nothing.  ADR 0025 named it
for its postcondition (the looked-up columns are total) and paid for that
postcondition with the unmatched rows.

The price is invisible.  A benchmark task (#164) changes a partition
from a split by country to a split by year.  A statistic keyed by
continent and year, fitted on the training part, then holds no test
year, and the test view's `lookup_total` drops every one of its 568
rows.  The program checks and runs, and its test table is empty.  Small
models made this change in three of four runs.  An inner merge in
pandas fails the same way, so the language gave no advantage although
the program said enough: the author wrote `lookup_total` because every
row was expected to match.

Two things in the language make the drop unnecessary.  `lookup` keeps
an unmatched row with the looked-up columns missing, and a narrowing
`flat_map` (ADR 0059) drops a row whose column is missing and leaves the
column total.  So the filter `lookup_total` performed is already
expressible from the general primitives, and spelled out where it is
meant.

## Decision

### 1.  An unmatched row is an error

`lookup_total` adds the looked-up columns as they are, and requires
every input row to find at least one row at its key.  A row that finds
none is an evaluation error of the view, which names the table looked
into, the key that was not found, and the number of rows that found
nothing.  `lookup_total` never drops a row; on success its output is
exactly `lookup`'s, with the added columns total.

### 2.  The error drops the view's output

No single output carries the error (a later stage may coarsen the key or
filter the row), so the view's whole output is dropped and reported, as
an unrepresentable value at a key is (ADR 0060 decision 3):

- **Batch.**  The run stops with the error, naming the view.  With
  `--keep-going` it completes without the view, and without every view
  that reads it, and reports them.
- **Service.**  The view is degraded and listed in `health`.  It returns
  when a write supplies the missing row or the program changes.

`try` does not catch it: `try` is about a value outside its type's
range, and an unmatched key is a fact about the tables.

### 3.  Filtering is `lookup` and a narrowing `flat_map`

A lookup meant to keep only the rows that match is written as such:

```mensura
machines
  |> lookup sites |_, r| (.code = r.site)
  |> flat_map |_, r| if r.region is missing then () else r
```

The `flat_map` leaves `region` total, so nothing is lost against the old
`lookup_total` except the stage count.

### 4.  The checker is unchanged

The typing of `lookup_total` (the added columns keep their totality,
completeness against a bag, reach) is unchanged.  The rules that treat
it as possibly dropping rows (it forfeits an `exhaustive` axis, and a
bag of its output is not whole unless both sides are) stay: they are
sound for a stage that drops nothing, and relaxing them needs its own
argument in `formal/`.  The theorems about `lookup_total` model the
old filter; on every input where the new stage succeeds, its output is
the old one, so they still hold.

## Consequences

- A lookup that was meant to match and does not is a failure that names
  the key, not an empty or shrunken table.  In the benchmark program the
  test view fails at its first test year.
- A key resolved through `domain` (a unit reference) always matches, so
  those lookups cannot fail.
- A program that used `lookup_total` as a filter fails at run time and
  must write decision 3's two stages.  There are no users, so there is
  no compatibility mode.

## Alternatives considered

1. **A new strict lookup beside the filtering one.**  Three lookups,
   where two primitives and a filter already express the third; and the
   name with "total" in it would still be the silent one.
2. **A coverage claim on a placed view** (a view in a part has a row for
   every key of its part), checked at run time.  It applies only to
   placed views, many of which legitimately drop rows, and it reports
   the loss at the view rather than at the stage that lost the rows.
3. **A static check.**  Whether a key is present is a fact about the
   data, so in general it can only be known at run time.  One case is
   decidable: a table confined to one part, looked up with every column
   the partition's predicate reads, from a view in another part, can
   match nothing.  That rule needs the argument issue #163 asks for, and
   is left for it.
4. **A warning when a view comes out empty.**  Misses a partial loss,
   and an empty view can be right.
