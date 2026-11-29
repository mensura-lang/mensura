# Looking up another table

Most programs need a value that lives in a different table: the region of the
site a machine stands on, the hours of the machine a repair was made on, the
average of the group a row belongs to.  `lookup` brings it in.  For each row
of the input, it computes a key, finds the row with that key in another
table, and adds that row's columns to the input row (if the other table
has several rows at the key, the input row is repeated once for each).  `lookup_total` does the
same, but keeps only the rows that found a match.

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
machine:

```mensura,ignore
machines |> lookup sites (|_, r| r.site)
```

Read it as "for each row of `machines`, look up `sites` at the key
`r.site`".  With these rows in the two stores:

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
`region` missing; `lookup_total` drops it.

## The two arguments

A lookup takes two arguments, in this order:

1. **The table to look into**, written as a name: a store, a registry,
   another view, or a table bound with `let` earlier in the same view body.
2. **The key lambda** `|k, r| key`, which receives the current input row
   and returns the key to look up.  As everywhere else in a pipeline, `k`
   holds the row's key columns and `r` its other columns, and `_` ignores a
   parameter you do not need.  The examples write the lambda in
   parentheses.

The key lambda is an ordinary expression, so the key can be computed rather
than read straight from a column.  Three rules apply to what it returns:

- **It must be one value.**  The table looked into must have a single key
  column, and the lambda returns a value for it.  A table whose key has two
  or more columns cannot be looked into (see
  [When the key has several columns](#when-the-key-has-several-columns)).
- **Its type must match that key column.**  `machines` keys `sites` by
  `r.site`, a `string`, because the key column `code` of `Site` is a
  `string`.  Looking `sites` up by `r.hours`, an `int`, is an error.
  The match is on the value's type, not on column names: `site` and `code`
  need not share a name.
- **It must be total.**  An optional value cannot be a key, because a row
  whose key is missing has nothing to look up.  Supply a default with `??`
  (below) to make it total.

### Keys that are unit references

When the key to follow is a unit reference, in a compound key or in an
attribute resolved through `domain`, descend to the referenced unit's key
field with a dot:

```mensura
{{#include ../examples/lookup-unit-refs.mensura}}
```

`r.home` is a `Site`, and `r.home.code` is its `string` key, which is what
`sites` is keyed by.  Likewise `k.machine` is the `Machine` part of a
repair's key, and `k.machine.id` is the value `machines` is keyed by.
Writing `r.home` or `k.machine` alone is rejected: the lookup needs the key
value itself, not the reference.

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
| `lookup_total` | dropped | as total as they were in the looked-up table |

Because `lookup` may leave a row unmatched, every column it adds is
optional, even one that is total in the table looked into.  Arithmetic on an
optional value gives an optional result, and a `??` supplies a value for the
missing case:

```mensura,ignore
machines |> lookup sites (|_, r| r.site)
         |> flat_map |k, r| (...r, .region = r.region ?? "unassigned")
```

`lookup_total` adds the columns as they are, so a column that is total in
`sites` is total in the result.  Use it when you know every row will find a
match (as with the `domain`-backed keys above), or when dropping the rows
that do not is what you want: `lookup_total` is a lookup and a filter in one
stage.

The checker does not try to prove that every key is present, so it cannot
make `lookup`'s columns total for you.  When you know they will be, write
`lookup_total`.

Dropping rows has one more consequence: the input's bags can lose rows.
`lookup` keeps every row, so a fact like the `exhaustive` axis of
[pivoting](../transforming/pivot.md) survives it, while `lookup_total`
forfeits that fact.  Completeness (see
[Views](../transforming/views.md#aggregating-over-a-bag)) survives both when
the table looked into has one row per key, so a reducing `map_bags` after
either needs no new `assume` if none was needed before.  Looking into a bag
is the exception, covered [below](#looking-into-a-bag).

## What comes out

- **The key is the input's key.**  Every output row stays under the key of
  the input row it came from.
- **The looked-up table's non-key columns are added.**  Its key column is
  not, since the input already holds that value in whatever column the key
  lambda read (`site` above).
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
`s1`, 9.0 at `s2`, and the machines of the first example:

| `inspected`: id | site | score |
| --- | --- | --- |
| m1 | s1 | 7.5 |
| m1 | s1 | 4.0 |
| m2 | s2 | 9.0 |

`m1` appears twice, once per inspection of its site, so `inspected` is a
bag keyed by machine; `m3` is dropped because `lookup_total` found no
match (`lookup` would keep it once, with `score` missing).  To get back to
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

### When the key has several columns

The table looked into must have exactly one key column.  A table keyed by
two columns, such as a store of a compound unit or a store keyed by
`(machine, ts)`, cannot be looked into directly.  Look into a view that has
been coarsened to the key you need instead: `demote` the extra key columns
and reduce what remains with `map_bags`, as the next section does.

## Looking up a table's own statistics

A common feature compares each row to its group: a patient's age against the
mean age of the patient's cohort.  The group statistic is a view computed
from the same table, and a lookup brings it back:

```mensura
{{#include ../examples/lookup-own-statistic.mensura}}
```

`patients` is keyed by `(cohort, id)`.  `cohort_mean` demotes `id` so each
cohort's patients form one bag, and reduces each bag to its mean, so it has
one row per cohort and the single key column `cohort`.  That is exactly the
shape a lookup needs.  `age_gap` then looks each patient's cohort up with
`k.cohort`, read from the patient's key, and spreads the row with `...r` to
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
built from the same patients, so `lookup_total` drops nothing and keeps
`mean_age` total.  With `lookup`, `mean_age` and `gap` would be optional.

The `assume { complete }` is the usual obligation of a reducing `map_bags`
over a coarsened bag (see
[Coarsening a composite key](../transforming/views.md#coarsening-a-composite-key)),
not something the lookup asks for.

Notice what `mean_age` is: a number computed from *every* patient in the
cohort, now sitting on each patient's row.  Patient 1's row carries
information about patient 2.  That is harmless here, but it matters as soon
as `age_gap` is split into a training and a test set, because a test
patient's age may then be inside a training row.  A later page in this part
covers how splitting such a table is checked.

## Reading the errors

Each of these is reported by `mensura check` at the expression it is about.
A failed lookup is usually followed by `a view body must end in a table
expression` on the same view; that second message is a consequence of the
first and goes away with it.

- ``join key does not match `sites`'s key domain``: the key lambda returns
  a value of a different type from the looked-up table's key column, such
  as an `int` where the key is a `string`.  Check which column the lambda
  reads, and which unit keys the table.
- `a join key must be a single known value`: the key lambda returns
  something that is not one total value.  The usual causes are an optional
  column (supply a default with `??`) and a unit reference used whole
  (descend to its key field, as in `r.home.code`).
- `a join's right table must have a single key column`: the table looked
  into is keyed by two or more columns.  Look into a view that demotes it
  to a single key column and reduces it, as `cohort_mean` does.
- `` join would duplicate column `hours` ``: the looked-up table has a
  column with the same name as one of the input's.  Rename it in a `let`
  binding with `flat_map` and look into the binding.
- `a join's right side must be a source name`: the first argument is a
  pipeline written in place.  Bind it with `let` and pass the name.
- `` `p` is a pair of tables, not a single join target ``: the name is
  bound to the two sides of a `split`.  Name the sides with
  `let (a, b) = ...` and look into the one you mean.
- `` unknown source `nowhere` ``: no store, registry, view, or `let`
  binding has that name.
