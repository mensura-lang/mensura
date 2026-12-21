# Reshaping rows with flat_map

`flat_map` is the per-row workhorse.  Its key-first lambda receives the key and
one value row and returns a **collection of value rows**: return one row to
rewrite it, or several to expand it.  In Mensura a row maps to a *multiset* of
rows, not to exactly one, and the name says so: each row's returned collection
is flattened into the key's bag, just as `flat_map` does elsewhere.

A `flat_map` never removes a row: every row it is given yields at least one.
Removing rows is the job of [`filter`](filter.md).

## Rewrite: one row in, one row out

Returning a single record replaces each row with a new one.  The output columns
are those of the returned record; the key columns are preserved.

```mensura
{{#include ../examples/flat-map-rewrite.mensura}}
```

Each reading in kelvin becomes a reading in celsius.  A record literal is
`(.name = expr, ...)`, and `r.kelvin` reads the `kelvin` cell of the current
row.  Because the body returns exactly one row, per-key cardinality is
unchanged.

## Keep the rest: spreading the row

A record lists its columns, so `in_celsius` above keeps only `celsius`.  To
compute a column and keep every other, spread the row into the record with
`...r`:

```mensura
{{#include ../examples/flat-map-spread.mensura}}
```

`...r` stands for one field per column of the row, `.kelvin = r.kelvin` and
`.status = r.status`.  So `with_celsius` has `celsius` beside the row's own
columns.

A field you write explicitly wins over a spread field of the same name, which
is how `recalibrated` replaces `kelvin` in place.  It does not matter where
you write the explicit field: the columns of a row have no order, so
`(.kelvin = ..., ...r)` and `(...r, .kelvin = ...)` are the same row.  Setting
the same field twice by hand is an error, and so is spreading two records
that share a field.

A spread never touches the key: `r` holds only the row's non-key columns, and
the key columns pass through as they always do.

## Keys only: the empty record

`()` is the record with no fields.  Returned as a row, it is the row's key
and nothing else, so a table of keys is one `flat_map` away:

```mensura
{{#include ../examples/flat-map-keys.mensura}}
```

`survivors` keeps the passengers who survived and then drops every
attribute, leaving the set of their ids.  `ports` gives the distinct ports:
it makes `port` the key, folds the passengers away, and lets `map_bags`
return `()`, one row per port.  Like any reduction, that needs the bag to
be complete, as in [aggregating over a bag](views.md#aggregating-over-a-bag).

## Expand: one row in, several out

Returning a tuple of rows emits several rows for one input row.

```mensura
{{#include ../examples/flat-map-expand.mensura}}
```

Here each sample is emitted twice.  A body that may return two or more rows
raises the per-key cardinality to `bag`: the key no longer identifies a single
row, which is exactly the fact the type carries forward.  That distinction is
what a later `pivot` consults, since [pivoting](pivot.md) demands `singletons`.

## Naming a value inside the body

When the body needs one computed value in several places, name it once
with a block, `{ let name = expression; ... }`, whose last expression is
what the body returns:

```mensura
{{#include ../examples/flat-map-block.mensura}}
```

`gross` is computed once per order and read three times, and `net` is
built from it.  A block stands anywhere its last expression may, so the
last expression here is an ordinary `flat_map` body, a record.  The
`filter` after it keeps the orders whose `net` is positive, reading the
column the `flat_map` computed, so nothing is computed twice.  The same
holds for a record returned by `map_bags` and for the key record of a
`lookup`, and a block can also be a single field's value.

Each `let` sees the lambda's parameters and the bindings before it.  A
binding holds a value, such as a number, a row, or the record a `parse`
returns; a record you build yourself is written where the row is
returned, not bound to a name.  Inside a lambda a binding takes a fresh
name, never one already bound there, such as `r`.  And every `let` must
be read: a binding nothing uses is an error.

## Rewriting and removing are separate stages

Underneath, `flat_map` and `filter` are one operation: each maps a row to a
multiset of rows.  The language keeps them apart on purpose.  A stage that
rewrites rows never removes one, and a stage that removes rows never
rewrites one, so where rows disappear is always visible in the stage
names.  It also means a key present before a `flat_map` is present after
it, which later stages can rely on.

The cardinality rule is uniform: the output cardinality is the maximum
collection size the body can return.  A body that always returns one row
preserves cardinality; one that can return several raises it to `bag`, and
the type records the change so downstream stages that need `singletons` are
checked against it.

There is deliberately no bare `map` in Mensura.  It would name the
one-row-in-one-row-out special case that hides the rule, and it is also the name
a reader would expect for the whole-bag operation, which is
[`map_bags`](views.md#aggregating-over-a-bag).  Naming the flattening operation
`flat_map` keeps what the lambda receives, and what it may return, readable at
the call site.
