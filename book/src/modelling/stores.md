# Stores and attributes

A **store** tabulates observations of a unit.  Where a unit declares identity,
a store declares the attributes carried for each observation.

```mensura
{{#include ../examples/store-machines.mensura}}
```

The `unit { Machine }` clause says which unit these rows are about.  The store's
key is that unit's key, so each `Machine` has at most one row in `machines`.

## Attributes

The `attr` block lists the non-key attributes, each a `name: type` pair.  A
store may write several `attr` blocks; they merge into one attribute list.
How attributes may change over time (auditing, versioning, per-attribute
mutability) is change-control policy that later milestones attach to stores;
today a store records structure only.

## Optional values

By default every attribute is **total**: each row has a value for it.  A
trailing `?` marks an attribute whose value may be **missing** for a row,
without the row itself being absent.

```mensura
{{#include ../examples/optional-values.mensura}}
```

A machine that has never been serviced has no `last_service` date: the value is
missing, but the row still exists.  `operating_hours`, with no `?`, is always
present.

## Recurring observations

By default a store holds **at most one row per key**: a `Machine` is observed
once or not at all, and an accidental duplicate is rejected: a file that
lists a key twice fails to load, even when both rows agree (see
[Loading and exporting](../getting-started/loading-and-exporting.md)).  Some
observations of an entity genuinely recur, though: sensor readings from a
machine, transactions of an account.  Writing the attribute block as `attr*`
(the `*` is "many") declares a **bag store**, which holds many rows per key:

```mensura
{{#include ../examples/bag-store.mensura}}
```

The key still says what a row is *about* (the machine), no longer that a row
is unique.  A store is one or the other, never mixed: all of its attribute
blocks are `attr`, or all are `attr*`.  Keeping the entity as the key, rather
than working a timestamp into the key, is what later lets a split route
whole machines to one side, so a training set and a test set cannot share a
machine.  A per-entity constant (a machine's commissioning date) does not
belong in the bag; it lives in a companion default store of the same unit,
like `machines` above.

## A single-row store

A unit may have no fields at all.  It tells nothing apart, so it
identifies exactly one thing, and a store of it holds **at most one
row**: a configuration value, a constant, a fleet-wide threshold.

```mensura
{{#include ../examples/store-settings.mensura}}
```

`settings` has no key columns.  Every reading looks it up with no key
function, since there is no key to compute, and compares its temperature
with the one threshold.  Writing a second row is rejected, whether in
one file, one `mensura ingest` batch, or one request to a running
service; writing the stored row again changes nothing.  An `attr*` store
of such a unit holds any number of rows, all in one bag.

A unit with no fields is for stores of it.  An attribute or a key field
of that type would name the one thing and carry nothing, so it is not
yet supported and is rejected.

## What the key gives up

A store's key is a claim about meaning: the columns that identify what a
row is about, all of them and only them.  The data cannot confirm it, and
each way of getting it wrong loses a check:

- A key by position, or a unit with no fields under `attr*`, makes every
  row its own entity or puts every row in one bag.  A duplicated or
  conflicting row can never be caught.
- A key missing a column rejects rows that are fine: two rows about one
  entity in different periods look like a repeated key.
- A key with a column that does not identify, such as a measured
  attribute, splits a conflict into two entities, so it is never caught
  either.

## Enumerations

A named `enum` is a fixed set of string values, referenced by name as an
attribute type:

```mensura
{{#include ../examples/enum-status.mensura}}
```

A `status` value must be one of the three variants; anything else is a type
error.  When the store is created, the column is stored as text constrained to
those values.

The variants of a plain `enum` are categories with no order between them, so
a status can be compared with `==` but not with `<`.  When the categories
*are* ranked (a severity, a satisfaction score, an education level), mark the
declaration `ordered`.  The order is the order the variants are written in,
the first least:

```mensura
{{#include ../examples/enum-severity.mensura}}
```

`r.severity >= "medium"` keeps the medium and high tickets.  The comparison
follows the declaration, not the spelling: as text, `"high"` would sort
before `"low"`, but a `Severity` never compares as text.  The literal is
checked against the variants, so a typo such as `"meduim"` is a type error,
and `bag.max` over a team's tickets gives its most severe one.  Ordering an
enum that is not marked `ordered` is a type error that suggests adding the
marker.

The order is part of the type.  Reordering the variants, or adding or
removing `ordered`, changes the meaning of every comparison over data already
stored, so a running service refuses the edit like any other change to a
store.

## Stores of compound units

When a unit's key references other units (a [compound unit](units.md)), a
store of it must say where each referenced unit's observations live.  The
`domain` block resolves each unit-reference field into a store of that
unit:

```mensura
{{#include ../examples/compound-store.mensura}}
```

Rows of `student_grades` are constrained to `student` values observed in
`students` and `course` values observed in `courses`.  Which store a
reference resolves into is a per-store choice: a `student` resolved into an
alumni store would mean something else, and that difference is now visible
in the declaration.  The target must be a default (at-most-one-row-per-key)
store, not a bag store.

Attribute types today are the primitives (`text`, `int`, `real`, `bool`,
`date`), named enums, and unit references resolved through `domain`.
Dimensioned physical-unit attributes get their own chapter later; see
[What's next](../whats-next.md).
