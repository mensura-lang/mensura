# 0067: Keyless tables: the empty key

## Status

Accepted and implemented.  Issue #169.  Amends decision 1 of
`0051-lookup-keys-are-labelled-records.md` (a lookup into a keyless
table takes no key function) and the diagnostic of decision 3 of
`0066-aligned-lookup-key-records.md` (decision 5).  Extends, without
changing their rules, `0020-reshape-as-a-true-inverse-pair.md` (the
inverse pair with the
empty key on the wide side), `0024-key-moves-as-a-true-inverse-pair.md`
and `0035-completeness-cleared-by-demote.md` (the coarsest
`demote`), and the reach rules of
`0048-reach-and-self-derived-lookups.md`,
`0050-partitions-and-required-flow.md`, and
`0066-aligned-lookup-key-records.md`.  The reach and partition rules
of decision 5 are proved in `formal/Mensura/Keyless.lean`
(`Pipe.reach_sound_keylessLookup`, `Pipe.gatheredAlong_keyless`,
`Pipe.keylessLookup_reads_root`, `Pipe.side_keyless`, and
`Pipe.stat_in_part`).  Gives a unit with no fields, which the grammar
and the resolver already admit, a meaning (decision 9).  The
implementation touches `crates/mensura-types/src/pipe_check/keys.rs` (`demote`,
`pivot`), `pipe_check/join.rs` (the arity rule), the resolver in
`crates/mensura-types` (stores and registries of a unit with no
fields, and the references decision 9 defers), `crates/mensura-runtime`
(storage, the ingestion decoder and appends, evaluation, CSV load and
export), `crates/mensura-serve` (`append` into a single-row store),
`01-units.md`, `07-pipelines.md`, `09-typing-reference.md` sections
6.3, 6.4, and 6.6, `docs/toolkit/00-storage-backend.md`,
`docs/toolkit/05-ingestion.md`, `docs/toolkit/08-batch-io.md`, and the
book.  The grammar is unchanged.

## Context

Most questions asked of a table end in one number over all of it: a
mean, a count, a correlation.  Mensura cannot compute one:

```mensura
import stats

unit Passenger {
  id: int
}
store passengers {
  unit { Passenger }
  attr { fare: real }
}

view mean_fare {
  passengers |> demote id
             |> assume { complete }
             |> map_bags |_, b| (.mean_fare = stats.mean b.fare)
}
```

```
error: `demote` must leave at least one key column
```

`pivot` has the same check.  Neither is backed by a decision: the docs
say nothing about a table with no key columns, and the checks were
written as guards.  The only way around them is to aggregate by some
key and finish outside the language.

mensura-bench's port of DABench hits this first.  Of the 257
development questions, 209 name no grouping (a text-match estimate),
and many grouped ones still end in one answer ("which class has the
highest...").  A bench program's output must be the answer, in
DABench's own format of `name, value` pairs, so the Mensura arm cannot
start until a whole-table aggregate exists and can be written out as
such pairs.

The table model already has the answer.  A key is a set of columns
whose values identify a row's fiber; the empty set of columns has
exactly one value, the empty tuple, so a table keyed by it has one
fiber.  `formal/` uses this table already:
`formal/Mensura/Leak.lean`'s `meanRef` is a table keyed by `Unit`, and
`joinMean`, the global-mean leak, is a lookup into it.

The same table can be declared, and today that is a gap.  The grammar
admits a unit with no fields (`unit_decl` takes `{ field }`), and the
resolver accepts a store of it:

```mensura
unit Fleet {}
store settings {
  unit { Fleet }
  attr { max_temperature: real }
}
```

Nothing says what such a store holds.  The batch loader refuses a CSV
file of two rows for it (`settings` holds one row per key), but the
SQLite backend adds a primary key only when the key is not empty
(`create_table_sql` in `crates/mensura-runtime/src/sqlite.rs`), so the
table has none, and `mensura ingest` appends any number of rows: two
batches of two rows each leave four.  A store that refers to it through
`domain` fails to create, with an empty `FOREIGN KEY ()` clause.

## Decision

### 1.  A table may have an empty key

A table whose key has no columns is **keyless**.  Its key has exactly
one value, so it has one fiber:

- a keyless `singletons` table holds **at most one row**, a scalar
  table;
- a keyless `bag` holds every row in that one fiber, as a `demote` of
  every key column leaves it before a reducer.

A keyless table arises in two ways, which share this one model: derived,
in a view (decisions 2 and 3), and declared, as a store or registry of
a unit with no fields (decision 9).

Nothing else about a table changes.  `k` in a lambda over a keyless
table binds a record with no fields; a predicate or a key record that
reads it reads nothing.

### 2.  `demote` may remove every key column

`demote` accepts the whole key.  The result's cardinality is derived
from the gradings as for any `demote` (ADR 0024): a genuine coarsening
gives a `bag` at the empty key, and a `map_bags` reduces it to at most
one row.  Removing every key column is the coarsest demotion, and
nothing about it is special beyond its being the last.

### 3.  `pivot` and `unpivot` over the empty key

- **`pivot name value`** may spread a table keyed by `name` alone.  The
  residual key is empty, so the result is keyless: one wide row with
  one column per variant, or no row when the input is empty.  The
  totality rule of ADR 0020 is unchanged: the spread columns are total
  exactly when the input is `exhaustive(name)` and `value` is total.
- **`unpivot name value`** over a keyless table gives a table keyed by
  `name` alone, one row per folded cell that is not missing.  When every
  folded column is total it establishes `exhaustive(name)`, as
  everywhere.

The two stay inverses with the empty key on the wide side: ADR 0020's
contract, `pivot (unpivot W) = W` and `unpivot (pivot L) = L` on their
domains, is stated for any residual key and the empty one is a residual
key.

This is how a program writes a set of named scalar answers in the
`name, value` form:

```mensura
view answers {
  stats_row |> unpivot name value
}
```

where `stats_row` is a keyless view whose columns are the answers.
`unpivot` folds columns of one domain, so answers that mix numbers and
text are first brought to `text` with `format`
(`0057-format-and-parse.md`), which also fixes the decimals a `real`
is written with.

### 4.  A lookup into a keyless table takes no key function

A lookup into a keyless table is written with the table alone:

```mensura
passengers |> lookup_total mean_fare
```

`lookup t` and `lookup_total t` take one argument when `t` is keyless
and two (the table and the key function) when it is keyed.  There is no
key to compute, so there is no function to write.  Every left row
matches the right table's one fiber:

- **Into a keyless `singletons` table**, every left row gets the one
  row's columns.  `lookup` makes them optional, and they are missing on
  every row when the right table is empty; `lookup_total` adds them
  total, and when the right table is empty every left row is unmatched,
  so the view fails as ADR 0065 says, naming the table.
- **Into a keyless `bag`**, every left row is paired with every right
  row.  This is the cardinality rule of `09-typing-reference.md` section
  6.4 unchanged: a non-functional right table raises the bound to `bag`.

Every other rule of the lookup (totality, completeness, lineage) is
unchanged; they depend on the right table's cardinality, not on the
shape of its key (ADR 0051 decision 4).

**No grammar change.**  `lookup` is an ordinary application, and the
application spine stops at `|>` (`04-grammar.md`, the `app_expr`
notes), so `lookup_total mean_fare |> ...` reads one argument with one
token of lookahead.  The rule is an arity rule in the checker, which
already recognizes `lookup` by name with its argument list
(`pipe_check/mod.rs`, `op_join` in `pipe_check/join.rs`).  Its two
errors:

- one argument against a keyed table asks for the key record, naming
  the table's key fields;
- two arguments against a keyless table say that the table has no key
  and the key function is to be dropped.

This amends ADR 0051 decision 1, "always a record, even for one
field": the record is still always written when there is a key, and
when there is none, nothing is.

### 5.  Reach, splits, and partitions

No reach rule changes; this decision states what the existing rules
give at the empty key, and names what must be proved.

- **A keyless table over a partitioned source depends on every part it
  reads.**  The mean of `passengers` reads every passenger, so a view in
  one part that reads it touches every part.  This is exactly the
  global-statistic leak of ADR 0048's Context, at its coarsest, and it
  is rejected as that leak is (ADR 0050 decision 3).
- **A lookup into a keyless table carries no key field**, so the
  alignment of ADR 0066 never applies: its key record carries nothing,
  and a keyless table has no gather grade, since a gather's fields are
  intact key fields and there are none
  (`formal/Mensura/ReachFields.lean`, `Reach.unary`).  The lookup is
  unaligned, and a statistic used in a part must come from a part that
  flows into it: fitted on `train`, looked up from `train` and `test`.
- **A partition or split over a keyless table** has a predicate that
  reads the key, and the empty key has one value, so the predicate is
  constant and the whole table lies in one part.  This holds for a
  partition whose source is a single-row store (decision 9) as for a
  keyless view: it is admitted, and every row lies in the first part
  whose predicate holds.
- **A keyless view can be placed in a part** when its source is confined
  to it.  A statistic of `by_id.train` keeps `train`'s confinement and
  support through the `demote` and the reducer (ADR 0050 decision 4:
  unary stages keep both), so `view train_mean in by_id.train` holds:

```mensura
partition by_id {
  source { passengers }
  parts {
    train { |k| k.id < 700 }
    test { otherwise }
  }
  flow { train -> test }
}

view train_mean in by_id.train {
  by_id.train |> demote id
              |> assume { complete }
              |> map_bags |_, b| (.mean_fare = stats.mean b.fare)
}

view test_features in by_id.test {
  by_id.test |> lookup_total train_mean
             |> flat_map |_, r| (.gap = r.fare - r.mean_fare)
}
```

  A view in `train` that looks up a `mean_fare` computed from
  `passengers` is rejected: its statistic reads the test passengers,
  and `test` does not flow into `train`.  The same lookup from
  `test_features` is admitted, since `test` reads itself and `train`
  flows into it; with `flow { }` it is rejected too.

**Proof obligations.**  ADR 0021 requires propagation rules to be
proved or to stay conservative, and the rules above make the checker
accept programs it rejects today, so they are proved before they are
implemented, next to `formal/Mensura/ReachFields.lean`:

1. `Pipe.reach_sound` holds for pipelines whose shape reaches the empty
   key: a `demote` that erases every key field, and a lookup whose
   right key `G` and carried labels `proj` are empty.
2. A lookup into a keyless table is unaligned: `gatheredAlong` is
   `none` for it, and the result touches every side the right table
   touches.
3. A split predicate that reads only fields of an empty key is constant,
   so a keyless table lies wholly on one side, and its confinement and
   support at that split are those of one side.
4. Support (the row demand of ADR 0050) and confinement survive the
   `demote` to the empty key and the reducer that follows, so a keyless
   statistic of a part is in that part.

The leak itself needs no new theorem: `joinMean_not_splitInvariant` in
`formal/Mensura/Leak.lean` is the keyless lookup.  Its `meanRef` always
has one row, where decision 7 gives none on an empty input; the
obligations are stated over `demote` and `map_bags`, which have the
language's semantics.

The confinement diagnostic (decision 3 of
`0066-aligned-lookup-key-records.md`) changes with it.  Its first fix
names the part to compute the statistic from, as `P.p`.  Its second,
one statistic per field the predicate reads, carried in the lookup key,
changes what is computed rather than where from, and is offered only
when those fields are fewer than the source's key fields.  A predicate
that reads the whole key, as a keyless statistic of a source keyed by
one field invites, would make that statistic one row per source row.
The rules are unchanged; only the message is.

### 6.  Completeness carries over unchanged

Removing every key column is the coarsest genuine coarsening, and the
rules of ADR 0035 apply to it as to any other:

- a `bag` at the empty key is not complete, unless every demoted column
  is an `exhaustive` axis (ADR 0035 decision 6), so a reducing
  `map_bags` over it needs `assume { complete }` after the `demote`;
- a registry's by-mechanism fact holds at its declared key and is
  cleared by the `demote`;
- a keyless `singletons` table is `Complete` by the graded re-derivation
  (`fiberCompleteWrt_of_functional`), as every `singletons` table is.

The `assume { complete }` after a `demote` of every key column claims
that the table holds every row of the population the statistic is
about, which is what a whole-table mean silently assumes.

### 7.  An empty input gives no row

`demote` of every key column of an empty table gives an empty table:
the one fiber is absent, not present and empty.  A reducer over it sees
no bag, as `map_bags` sees none at an absent key, and emits no row.  So
a whole-table aggregate over an empty source is a keyless table with
**zero rows**, not one row of missing values, and a count over an empty
source is no row rather than `0`.

This is the existing semantics read at the empty key, and it keeps the
rule that a reducer runs once per present fiber.  A lookup into such a
table finds nothing (decision 4).

### 8.  Storage and output

- **SQLite.**  A table without a primary key does not enforce at most
  one row, so a keyless `singletons` table, a view's or a store's,
  carries one hidden column as its primary key, constrained to a single
  value (for example `INTEGER PRIMARY KEY CHECK (x = 1)`).  Its name is
  not a Mensura identifier, so it cannot collide with a value column;
  the exact spelling is the implementation's.  The column is never read
  into a table, shown, or exported.  A keyless `bag` is stored as any
  bag is (`docs/toolkit/00-storage-backend.md`), with no key index,
  since there are no key columns to cover.
- **CSV.**  A keyless table is written with its value columns only: one
  row or none for a `singletons` table.  A single-row store is loaded
  from a file of its value columns, and a second row is a repeated key
  (`0064-repeated-keys-rejected-at-load.md`), which the batch loader
  already refuses.

### 9.  A unit with no fields declares the empty key

A unit with no fields is the declared counterpart of the derived
keyless view, on the one model of decision 1.  A unit is an identity
criterion (`0001-unit-as-identity-discipline.md`); one with no fields
tells no two things apart, so it identifies exactly one, and its key
is the empty key.

```mensura
unit Fleet {}
store settings {
  unit { Fleet }
  attr { max_temperature: real }
}
```

- **A `singletons` store or registry** of it (the default, all `attr`)
  holds **at most one row**: configuration, constants, a fleet-wide
  threshold.
- **A `bag` store or registry** of it (`attr*`,
  `0022-observations-as-bags-declared-store-cardinality.md`) follows the
  ordinary rules: any number of rows, all in the one fiber.  A `bag`
  store is not complete, so a reducer over it needs
  `assume { complete }`; an `attr*` registry is complete by mechanism
  at its declared key (`0035-completeness-cleared-by-demote.md`
  decision 4), here the empty key, so a reducer over the whole registry
  needs none.

Everything decisions 4 to 8 say of a keyless table holds of these
stores.  In particular a lookup into one takes no key function:

```mensura
readings |> lookup_total settings
         |> flat_map |_, r| (.over = r.temperature > r.max_temperature)
```

**The writes enforce the bound.**  Today's behaviour, described in the
Context, is the gap this decision closes.  The hidden one-value key
column of decision 8 applies to a `singletons` store of a unit with no
fields, so the schema enforces at most one row, and every write path
applies the rule a keyed `singletons` store follows: `mensura ingest`
and the service's `append` treat a row equal to the stored one as a
no-op and reject a batch that holds a different one, as they do at a
repeated key today, and a batch of two different rows is rejected
whole.  The batch loader already refuses a second row; the
implementation covers `ingest` and `serve`, which today append.

**References to a unit with no fields are not yet supported.**  Its
key has no fields, so a unit-reference field of that type flattens to
no columns.  That reads as "the one fleet", which carries no
information, and the `domain` entry for it would be a foreign key over
no columns, which the backend renders as invalid SQL today.  Until the
open question below is settled, the resolver rejects, with a "not yet
supported" diagnostic:

- an attribute whose type is a unit with no fields;
- a key field of a compound unit whose type is a unit with no fields
  (`unit Slot { fleet: Fleet  n: int }`);
- a `domain` entry naming such a field.

A store or registry *of* the unit, and lookups into it, are supported.

## Consequences

- A whole-table aggregate is a view, and so is a fitted global
  statistic, looked up by every row of the part it is applied to.  The
  DABench port can write its answers as `stats_row |> unpivot name
  value`, once `format` lands for mixed answers.
- The global-statistic leak becomes expressible in its plainest form,
  and the checker rejects it where it already rejects the grouped one.
- `demote` and `pivot` lose their "must leave at least one key column"
  errors, and `lookup` gains two arity errors.
- A count over an empty table is no row (decision 7).  A program that
  wants `0` there needs a population to count against, as it would for
  any key.
- Decisions 2 to 4 are useful only together: without decision 4 a
  keyless statistic cannot be applied to rows, and without decision 3 a
  set of answers cannot be written out in one table.
- A constant or a configuration value is a single-row store, read by
  every row with a lookup that names no key.  A program that today keeps
  more than one row in a store of a unit with no fields gets a write
  error once the bound is enforced; there are no users, so there is no
  compatibility mode.
- A program that refers to a unit with no fields from another unit or
  store is rejected until the reference is designed; today it fails at
  store creation instead.

## Alternatives considered

1. **An empty key record, `lookup t |_, _| ()`.**  Uniform with
   ADR 0051's "always a record", but `()` already means "no rows" as a
   `flat_map` body, and a lambda that ignores both its parameters to
   return nothing reads as a mistake.  Dropping the function says what
   is true: there is no key to compute.
2. **A separate operator, such as `attach t`.**  New vocabulary for what
   is a lookup with zero key fields, with its own rules to keep in step
   with the lookup's.  The language prefers few general primitives.
3. **Keyless tables in views only**, with stores and registries kept
   keyed and a unit with no fields rejected.  It leaves configuration
   and constants to a keyed store with a dummy key, which every lookup
   must then name, and splits one model in two: the derived table would
   be keyless and the declared one could not be.
4. **Aggregate by a constant key** (a `flat_map` that adds a constant
   column, then `promote` it), the workaround available today.  It puts
   a meaningless column in the output and in every lookup key, and the
   bench's answer format would carry it.
5. **One row of missing values for an empty input**, as SQL's
   `SELECT avg(x) FROM t` does.  It invents a fiber that is absent and
   makes the reducer run on no bag, against decision 7's rule.

## Open questions

- **Naming the whole key in `demote`.**  A composite key needs every
  column listed, which is verbose and drifts when the key changes: a key
  that gains a field turns a whole-table aggregate into a grouped one
  silently.  A form such as `demote *` may be worth adding later.
- **References to a unit with no fields.**  Decision 9 rejects them for
  now.  Admitting them needs answers to three questions.  Is a field of
  that type, which flattens to no columns, worth having at all?  Does
  its `domain` entry mean that the referenced store holds its row
  whenever a referring row exists, and how is that enforced without a
  column to put a foreign key on?  And does a compound key with such a
  component differ from the same key without it, which it equals
  column for column?
- **A `dense` population or a `window` grid over the empty key.**
  Neither is touched here; whether `dense` over a single-row population
  means anything is left until a use asks.
