# 0076: A batch load establishes no completeness; a keyless file needs no row key

## Status

Accepted.  Issue #188.  Changes no rule: it settles where the fact a
batch run seems to supply lives, using what
`0033-registry-declarations.md`, `0035-completeness-cleared-by-demote.md`,
`0058-batch-load-and-export.md`, and `0067-keyless-tables.md` already
decide.  The checker accepts nothing it rejects today, so there is no
proof obligation (`0021-formal-proof-pipeline.md`).

## Context

A whole-table statistic, one mean over every row used on each row, is
written today as

```mensura
view amount_stats {
  orders |> demote id
         |> assume { complete }
         |> map_bags |_, b| (.mean_amount = stats.mean b.amount)
}
```

and looked up by every row with no key function (ADR 0067).  In
`mensura run --data` or `--load` the store holds the whole file, so the
completeness the reducer demands looks true by construction, yet it is
asserted by hand.  Many files also have no natural key, and the
bindings invent one with `index = true`.

Two questions follow.  Is a store loaded whole by a batch run complete
by mechanism, as a registry is at its own key?  Does a keyless file get
a row key without a binding?

Four facts bear on the first.

- **The same text runs in every mode.**  `mensura check` and the
  language server type a program with no run mode and no bindings;
  `run --db`, `run --data`, and `serve` run that one text.  In a served
  program a store grows with every append.
- **Bindings carry no meaning.**  ADR 0058 decision 2: they say which
  file feeds a store and which header feeds a field; the program
  declares units, keys, cardinality, and `domain`.
- **The motivating case is a genuine coarsening.**  The `demote` to
  the empty key merges every fiber, so it clears the fact even on a
  registry (ADR 0035 decision 4, ADR 0067 decision 6).  A source-level
  fact at the store's own key would leave the `assume` above exactly
  where it is.  Only a fact about every coarser key would remove it, and
  that is the reading in which the table is its own population
  (`completeWrt_refl` in `formal/Mensura/Completeness/CompleteOver.lean`),
  which ADR 0035 rejected (alternative 1) because it makes the reducer's
  obligation vacuous.
- **A file is a record, not a census.**  The tracked fact is
  `FiberCompleteWrt` against the intended population (ADR 0035
  decision 1).  A file holds everything recorded in it; whether it holds
  everything that happened is the worldly claim the obligation exists to
  surface.  A file of a sample loads as whole as a file of a census.

ADR 0058 already draws the line once: no floor is inferred from the end
of a file, because the end of a file does not say that a quiet entity
has stopped (decision 5).  Without a floor the last windows stay open
in a batch run exactly as in a served one.

## Decision

### 1.  A program's type does not depend on how it is run

The run mode and the bindings supply rows and floors, which are data.
They never supply a type fact.  A batch load therefore establishes no
completeness: a `store` enters a batch run with the qualifiers its
declaration gives it (ADR 0035 decision 2), as it does under `--db` and
under `serve`.

This is what lets one text be checked once.  A fact that held only in
batch would make `mensura check` choose a mode, and a program accepted
for `run --data` could then be served and compute a mean over the rows
that have arrived as if it were the mean over all of them.

### 2.  The claim that a source is whole lives in the program

The program already has two forms for it, and each means the same thing
in every mode:

- **`registry`**, the claim at the source.  A registry is the sole,
  append-only intake for its observations, so it is complete at its
  declared key (ADR 0033 as amended by ADR 0035).  In a batch run its
  load is its whole intake and the claim is about the file (ADR 0058
  decision 4); served, it is about every row received.
- **`assume { complete }`**, the claim at the key a reducer folds,
  placed after the last `demote` (ADR 0035 decision 3).  After a
  `demote` of every key column it states that the table holds every row
  of the population the statistic is about (ADR 0067 decision 6).

A user who means "this file is the population" writes one of them, and
the reader, the checker, and the service all see it.

### 3.  The ceremony-free whole-table statistic is a keyless bag registry

A file whose rows are one population, with no key that tells them
apart, is an `attr*` registry of a unit with no fields (ADR 0067
decision 9).  Its one fiber is complete at its own key, the empty key,
so the reducer needs neither `demote` nor `assume`:

```mensura
unit Row {}

registry orders {
  unit { Row }
  attr* { amount: real }
}

view amount_stats {
  orders |> map_bags |_, b| (.mean_amount = stats.mean b.amount)
}

view amount_gaps {
  orders |> lookup_total amount_stats
         |> flat_map |_, r| (.gap = r.amount - r.mean_amount)
}
```

The default bindings load it with no bindings file.  Served, the one
fiber grows with every append and the statistic is over every row
received, which is what the declaration claims.  A keyed source keeps
the `demote` and the `assume`, because its declaration does not claim
that its keys cover the population.

### 4.  A keyless file gets no implicit row key

A row key is a modelling claim, that each record is an entity
(ADR 0058 decision 2), and the loader does not make it.  A file with no
natural key is declared one of two ways:

- **as one population**, an `attr*` store or registry of a unit with no
  fields (decision 3), which needs no binding;
- **as entities**, a unit with an `int` key field bound with
  `index = true`, when rows must be told apart: split or partitioned
  (a keyless table lies wholly in one part, ADR 0067 decision 5), or
  looked up one by one.

A default that bound an unmatched `int` key field to the record
position would turn a misspelled header into a column of positions, the
silent load ADR 0058 forbids for attributes, and would give a key that a
served append, which has no record number, cannot supply.

## Consequences

- No change to the checker, the loader, or the bindings.  The issue's
  ceremony is answered by declarations the language already has.
- A whole-table statistic over a keyed store still writes
  `assume { complete }` after the `demote`; that line is the program's
  statement that the file is the population, and it stays visible.
- The keyless bag registry becomes the recommended form for a file read
  as one population.  It gives up what a key gives: splits, partitions,
  and row-wise lookups, which need `index = true`.
- Type facts stay a function of the program text, the property that
  keeps a batch-tested program correct when served.

## Alternatives considered

1. **Every store is complete in a batch run.**  Makes typing depend on
   the run mode, so `check` and the language server cannot type a
   program alone, and a program accepted in batch is wrong when served.
   It also removes nothing from the motivating case, since the `demote`
   clears the fact.  Rejected.
2. **A `complete = true` flag in the bindings.**  Bindings carry no
   meaning, the claim would sit outside the text every reader and agent
   sees, and the serve configuration would need a twin.  Rejected.
3. **A batch-loaded store is complete at its own key only.**  Buys
   exactly what writing `registry` buys, a reducer over an `attr*` store
   at its own key, but invisibly and only in one mode.  Rejected for the
   one-word declaration.
4. **An implicit row key for a file without one.**  Rejected by
   decision 4.

## Open questions

- **`demote *`.**  ADR 0067 leaves open a form that names the whole key.
  It would shorten the keyed path of decision 2 without changing what
  it claims.
- **Teaching the keyless registry.**  Whether the diagnostic for a
  reducer over an incomplete keyless `bag` store should suggest
  `registry` beside `assume { complete }`.
