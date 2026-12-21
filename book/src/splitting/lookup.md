# Looking up another table

Most programs need a value that lives in a different table: the region of the
site a machine stands on, the hours of the machine a repair was made on, the
average of the group a row belongs to.  `lookup` brings it in.  For each row
of the input, it computes a key, finds the row with that key in another
table, and adds that row's columns to the input row (if the other table
has several rows at the key, the input row is repeated once for each).
`lookup_total` does the same, but requires every row to find a match: a
row that finds none stops the run.

This part of the book is about splitting tables without leaking information
from one side into the other, and a lookup is where that question first
comes up: a looked-up value can carry information from rows other than the
one it lands on.  This page covers the lookup itself.

## A first lookup

```mensura
{{#include ../examples/lookup-sites.mensura}}
```

`machines` records, for each machine, the code of the site it stands on.
`sites` records each site's region.  `located` adds the region to every
machine, and `located_only` keeps the machines whose site was found:

```mensura,ignore
machines |> lookup sites |_, r| (.code = r.site)
```

Read it as "for each row of `machines`, look up the row of `sites` whose
`code` is `r.site`".  With these rows in the two stores:

| `sites`: code | region |
| --- | --- |
| s1 | north |
| s2 | south |

| `machines`: id | site | hours |
| --- | --- | --- |
| m1 | s1 | 10 |
| m2 | s2 | 20 |
| m3 | s9 | 30 |

the two views hold:

| `located`: id | site | hours | region |
| --- | --- | --- | --- |
| m1 | s1 | 10 | north |
| m2 | s2 | 20 | south |
| m3 | s9 | 30 | *(missing)* |

| `located_only`: id | site | hours | region |
| --- | --- | --- | --- |
| m1 | s1 | 10 | north |
| m2 | s2 | 20 | south |

There is no site `s9`, so `m3` finds nothing.  `lookup` keeps `m3` with its
`region` missing, and the `filter` of `located_only` then drops the rows
whose `region` is missing (see
[Missing and invalid values](../transforming/missing-and-invalid.md)).
`lookup_total` would refuse `m3` instead, as
[below](#lookup-or-lookup_total).

## The two arguments

A lookup takes two arguments, in this order:

1. **The table to look into**, written as a name: a store, a registry,
   another view, or a table bound with `let` earlier in the same view body.
2. **The key lambda** `|k, r| key`, which receives the current input row
   and returns the key to look up.  As everywhere else in a pipeline, `k`
   holds the row's key columns and `r` its other columns, and `_` ignores a
   parameter you do not need.  The lambda is the last argument, so it
   needs no parentheses of its own: its body ends at the next `|>`.  The
   parentheses in `(.code = r.site)` are the record's.

The key is a **record** that names the key fields of the table looked into
and gives a value for each: `(.code = r.site)` says "the row whose `code` is
`r.site`".  The record is written even when the key has one field, so a
lookup always says which field each value is matched against.  Four rules
apply:

- **The labels are exactly the key fields.**  Every key field of the table
  looked into is named once, and nothing else is.  The order of the labels
  does not matter.
- **Each value has its field's type.**  `code` is a `text`, so
  `(.code = r.hours)`, an `int`, is an error.  The left side's column need
  not share the field's name: `site` on `machines` matches `code` on
  `sites`, and the label is where you say so.
- **Each value is total.**  An optional value cannot be a key, because a row
  whose key is missing has nothing to look up.  Supply a default with `??`
  (below) to make it total.
- **The whole key is named.**  A record that names only some of the key
  fields is an error, even though it could match several rows (see
  [When the key has several fields](#when-the-key-has-several-fields)).

The values are ordinary expressions, so a key can be computed rather than
read straight from a column.

### Keys that are unit references

A unit reference, in a compound key or in an attribute resolved through
`domain`, already stands for the referenced unit's key, so it can be the
key on its own:

```mensura
{{#include ../examples/lookup-unit-refs.mensura}}
```

`r.home` refers to a `Site`, and a `Site` is identified by its `code`, which
is what `sites` is keyed by; `r.home` is the record `(.code = ...)` already.
Likewise `k.machine` is the `Machine` part of a repair's key, and it is the
key of `machines`.  A reference can also be one field's value in a larger
record, when that key field is itself a reference to the same unit.

Both views use `lookup_total`, and here the choice costs nothing: `domain`
guarantees that every `home` is a site in `sites` and every repaired machine
is in `machines`, so no row can go unmatched, and `lookup_total` records
that in the type by keeping the added columns total.

## `lookup` or `lookup_total`

The two differ only in what happens to a row whose key is not found, and the
types say so.

| | unmatched row | added columns |
| --- | --- | --- |
| `lookup` | kept, with the added columns missing | **optional** |
| `lookup_total` | an error: the run stops | as total as they were in the looked-up table |

Because `lookup` may leave a row unmatched, every column it adds is
optional, even one that is total in the table looked into.  Arithmetic on an
optional value gives an optional result, and a `??` supplies a value for the
missing case:

```mensura,ignore
machines |> lookup sites |_, r| (.code = r.site)
         |> flat_map |k, r| (...r, .region = r.region ?? "unassigned")
```

`lookup_total` adds the columns as they are, so a column that is total in
`sites` is total in the result.  Use it when every row is meant to find a
match, as with the `domain`-backed keys above.  Whether a key is present
depends on the rows, so the checker cannot prove it; `lookup_total` checks
it when the program runs.  With the rows of the first example,
`machines |> lookup_total sites |_, r| (.code = r.site)` stops the run:

```console
$ mensura run fleet.mensura --data .
error: view `located_total`: dropped every output: `lookup_total` found no
row of `sites` at (code = s9); check which rows `sites` is computed from and
how the key is built; only if these rows are meant to find nothing, use
`lookup` and handle the missing columns
1 error; no output was written
```

A lookup that finds nothing is often a sign that the table looked into was
computed from the wrong rows.  `lookup_total` says so at the first key it
cannot find, rather than handing on a smaller table.  When some
rows are expected to find nothing, write `lookup`, and either supply a
value with `??` or drop those rows with a `filter`, as `located_only`
does.  `--keep-going` finishes the run without the view (see
[Loading and exporting](../getting-started/loading-and-exporting.md#when-a-result-is-too-large)).

`lookup` keeps every row, so a fact like the `exhaustive` axis of
[pivoting](../transforming/pivot.md) survives it, while `lookup_total`
does not carry that fact.  Completeness (see
[Views](../transforming/views.md#aggregating-over-a-bag)) survives both when
the table looked into has one row per key, so a reducing `map_bags` after
either needs no new `assume` if none was needed before.  Looking into a bag
is the exception, covered [below](#looking-into-a-bag).

## What comes out

- **The key is the input's key.**  Every output row stays under the key of
  the input row it came from.
- **The looked-up table's non-key columns are added.**  Its key fields are
  not, since the input already holds those values in whatever columns the
  key record read (`site` above).
- **Names must not clash.**  An added column may not share its name with
  any column of the input, key or not.
- **Cardinality depends on the table looked into.**  When it has at most
  one row per key (a store or registry with an `attr` block, or a view that
  reduces each key to one row), each input row matches at most once, and
  the input's cardinality is kept.  When it is a bag, an input row is
  repeated once per matching row, and the result is a bag.

### Looking into a bag

```mensura
{{#include ../examples/lookup-bag.mensura}}
```

`inspections` holds several scores per site.  With scores 7.5 and 4.0 at
`s1`, 9.0 at `s2`, and the machines `m1` at `s1` and `m2` at `s2`:

| `inspected`: id | site | score |
| --- | --- | --- |
| m1 | s1 | 7.5 |
| m1 | s1 | 4.0 |
| m2 | s2 | 9.0 |

`m1` appears twice, once per inspection of its site, so `inspected` is a
bag keyed by machine.  A machine on a site with no inspection, such as
`m3` of the first example, would stop the run (`lookup` would keep it
once, with `score` missing).  To get back to
one row per machine, reduce the bag with `map_bags`, as
`worst_inspection` does:

| `worst_inspection`: id | worst |
| --- | --- |
| m1 | 4.0 |
| m2 | 9.0 |

A reducer needs every bag to be whole.  The bags of a lookup into a bag are
whole when both tables' bags are: here `machines` has one row per machine
and `inspections` is a registry, so `worst_inspection` needs no
`assume { complete }`.  Look into a bag *store* instead and the reducer
asks for one, because the store does not promise its bags are whole.

If you want one value per key from the table looked into rather than one
row per match, reduce it first and look into the reduced view.

### Adapting the table looked into

When the table to look into is not quite in the right form, reshape it with
`let` first and look into the binding:

```mensura
{{#include ../examples/lookup-adapt.mensura}}
```

Here both `sites` and `machines` have an `hours` column, so looking `sites`
up directly would duplicate it.  `site_info` renames it to `site_hours` and
keeps `region`, and the lookup goes into `site_info` instead.  The same
example shows an optional key: `site` may be missing, and `r.site ?? "none"`
makes the key total.  A machine without a site is looked up at `"none"`,
finds nothing, and keeps its row with `region` and `site_hours` missing.
Pick a default that cannot be a real key; otherwise rows with a missing key
would pick up that key's columns.

### When the key has several fields

A table keyed by several fields is looked into with a record that names
all of them:

```mensura,ignore
visits |> lookup slots |k, _| (.code = k.site.code, .day = k.day)
```

When the input's key fields have the same names as the key of the table
looked into, the input's key is already that record, and `|k, _| k` is the
whole key.

A record that names only some of the fields is rejected.  To reach every
row that shares a site, whatever the day, say so first: `demote day` on
`slots` gives one bag per site, and the lookup into that bag (see
[Looking into a bag](#looking-into-a-bag)) names `code` alone.  To get one
value per site instead, reduce the bag with `map_bags` before the lookup,
as the next section does.

## `lookup` and a SQL join

`lookup` is how Mensura joins two tables.  The first example,

```mensura,ignore
machines |> lookup sites |_, r| (.code = r.site)
```

gives the rows a SQL left join of `machines` with `sites` on
`sites.code = machines.site` would give, and `lookup_total` is the same
join with the guarantee that no row goes unmatched.  It is narrower than a
SQL join in three ways:

- **The match is by the key of the table looked into.**  The key record
  names exactly that table's key fields, so a lookup always matches on its
  key, never on other columns.
- **Every input row is kept, under its own key.**  The output has the
  input's key, and a row that finds nothing keeps its place with the added
  columns missing (or, with `lookup_total`, stops the run).  When the
  table looked into has one row per key, each input row finds at most one
  match; looking into a bag repeats the input row once per row of the bag
  (see [Looking into a bag](#looking-into-a-bag)).
- **Only the input's rows come out.**  A row of the table looked into that
  no input row finds does not appear: a lookup has no right or full outer
  form.

## Looking up a table's own statistics

A common feature compares each row to its group: a patient's age against the
mean age of the patient's cohort.  The group statistic is a view computed
from the same table, and a lookup brings it back:

```mensura
{{#include ../examples/lookup-own-statistic.mensura}}
```

`patients` is keyed by `(cohort, id)`.  `cohort_mean` demotes `id` so each
cohort's patients form one bag, and reduces each bag to its mean, so it has
one row per cohort and the single key field `cohort`.  `age_gap` then looks
each patient's cohort up with `(.cohort = k.cohort)`, read from the
patient's key, and spreads the row with `...r` to
keep `age` and `mean_age` beside the new `gap`.

| `patients`: cohort | id | age |
| --- | --- | --- |
| north | 1 | 30.0 |
| north | 2 | 50.0 |
| south | 3 | 42.0 |

| `cohort_mean`: cohort | mean_age |
| --- | --- |
| north | 40.0 |
| south | 42.0 |

| `age_gap`: cohort | id | age | mean_age | gap |
| --- | --- | --- | --- | --- |
| north | 1 | 30.0 | 40.0 | -10.0 |
| north | 2 | 50.0 | 40.0 | 10.0 |
| south | 3 | 42.0 | 42.0 | 0.0 |

Every patient's cohort appears in `cohort_mean`, since `cohort_mean` was
built from the same patients, so `lookup_total` finds every row and keeps
`mean_age` total.  With `lookup`, `mean_age` and `gap` would be optional.

The `assume { complete }` is the usual obligation of a reducing `map_bags`
over a coarsened bag (see
[Coarsening a composite key](../transforming/views.md#coarsening-a-composite-key)),
not something the lookup asks for.

Notice what `mean_age` is: a number computed from *every* patient in the
cohort, now sitting on each patient's row.  Patient 1's row carries
information about patient 2.  That is harmless here, but it matters as soon
as `age_gap` is split into a training and a test set, because a test
patient's age may then be inside a training row.  The next page,
[Partitions](partitions.md), shows how splitting such a table
is checked.

## Looking up a whole-table statistic

A statistic of the whole table is a keyless view (see
[A statistic of the whole table](../transforming/views.md#a-statistic-of-the-whole-table)).
There is no key to compute, so a lookup into it takes the table alone,
with no key function:

```mensura
{{#include ../examples/lookup-whole-table.mensura}}
```

Every order matches the one row of `mean_amount`, so every row of
`amount_gap` carries the mean amount beside its own.  `lookup_total` keeps
`mean_amount` total, and fails the view if `mean_amount` has no row, which
happens when `orders` is empty; `lookup` would leave it missing on
every row instead.  A lookup into a keyless bag pairs each row with every
row of the bag.

A store can be keyless too: a store of a unit with no fields holds a
single row, such as a configuration value, and is looked up the same way
(see [A single-row store](../modelling/stores.md#a-single-row-store)).

The mean amount is computed from every order, so it carries information
about every row, as the cohort mean above does about its cohort.  Once
the orders are split, the statistic must come from the part it is
applied to, or from one that may reach it:
[A statistic of the whole part](partitions.md#a-statistic-of-the-whole-part).

## Reading the errors

All but the last are reported by `mensura check` at the expression they
are about.

- ``a lookup key is a record naming the key fields of `sites`: write
  `(.code = ...)` ``: the key lambda returns a bare value.  Wrap it in a
  record with the field the message names.
- ``... and this value gives the fields of its `machine` key field without
  the name: write `(.machine = k.machine)` ``: the key is a unit
  reference, such as `k.machine`, and the table holds that unit under the
  key field `machine`.  Label it with that name.
- ``the key record is missing `day`, a key field of `slots` ``: name every
  key field.  When the missing field is a plain one, the message instead
  suggests `demote day` on the table looked into, for when you meant every
  row that shares the other fields.
- `` `slots` has no key field `crew`; its key fields are `code`, `day` ``:
  a label that is not a key field.  The message lists the ones there are.
- ``` `code` is a `text` key field of `sites`, but the record gives an
  `int` ```: check which column the value reads.
- ``` `code` of the key record may be missing ```: supply a default with
  `??`, as in `(.code = r.site ?? "none")`.
- ``the lookup into `rosters` would duplicate column `hours` ``: the
  looked-up table has a column with the same name as one of the input's.
  Rename it in a `let` binding with `flat_map` and look into the binding.
  When the message adds that `rosters` demotes `hours` without reducing
  its bags, the fix is upstream: that table still has a row per `hours`,
  so reduce each bag with `map_bags` (or drop the column) there.
- `a join's right side must be a source name`: the first argument is a
  pipeline written in place.  Bind it with `let` and pass the name.
- ``a lookup into `sites` needs a key function giving the key record of
  `sites`: write `|k, r| (.code = ...)` ``: the table has a key, so the
  lookup must compute it.
- `` `mean_amount` has no key, so a lookup into it takes no key function ``:
  the table is keyless; drop the key function and write
  `lookup mean_amount`.
- `` `p` is a pair of tables, not a single join target ``: the name is
  bound to the two sides of a `split`.  Name the sides with
  `let (a, b) = ...` and look into the one you mean.
- `` unknown source `nowhere` ``: no store, registry, view, or `let`
  binding has that name.
- ``unsupported operation `join`; to attach columns from a table by its
  key, use `lookup` (a row with no match gets missing values) or
  `lookup_total` (every row must match)``: there is no `join` stage, nor
  `merge` or `left_join`.  Write `lookup` or `lookup_total` as on this
  page.
- ``` `lookup_total` found no row of `sites` at (code = s9) ```, reported
  by `mensura run`: a row's key is not in the table looked into.  Check
  that the table was computed from the rows you meant; if some rows are
  expected to find nothing, use `lookup`.
