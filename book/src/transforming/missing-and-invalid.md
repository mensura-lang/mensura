# Missing and invalid values

A value in a row can be in one of three states.  It can be an ordinary
value.  It can be **missing**: nothing was recorded.  Or it can be
**invalid**: something was computed, and the computation had no answer.  A
spreadsheet shows the same difference as a blank cell and `#VALUE!`.

Mensura tracks both in the type, with two markers after it:

| type  | the value is                     |
| ---   | ---                              |
| `T`   | always a value                   |
| `T?`  | a value, or missing              |
| `T!`  | a value, or invalid              |
| `T?!` | a value, missing, or invalid     |

You write `?` on an attribute that may be missing ([Stores and
attributes](../modelling/stores.md)).  You never declare a `!`: it appears
on the result of an operation that can fail, and it must be gone before
the value becomes a column.

```mensura
{{#include ../examples/missing-and-invalid.mensura}}
```

## Both flow through operators

An operator applied to a value that may be missing gives a result that may
be missing, so `r.level - r.previous` is a `real?`.  The same holds for a
value that may be invalid.  When one operand is invalid and another is
missing, the result is invalid.

Nothing is skipped or guessed along the way.  The marker stays on the type
until the program says what to do about it.

## Giving a default: `??` and `!!`

`x ?? d` is `x`, or `d` when `x` is missing.  `x !! d` is `x`, or `d` when
`x` is invalid.  The default has the type of `x`, the unit of a quantity
included, so a temperature takes `?? 0.0 * kelvin`, not `?? 0`.

Each one handles its own state only.  `??` leaves an invalid value
invalid, and `!!` leaves a missing value missing.  For a value that may
be both, write both, with parentheses: `(x ?? 0) !! 0`.  The checker asks
for the parentheses, because the two operators have no order between
them.

## The literals `missing` and `invalid`

`missing` is the missing value and `invalid` is the invalid one.

- `x !! missing` turns a failure into a missing value, which a column can
  hold.  In the example, `whole_level` is an `int?`.  Prefer it to a
  literal default unless that number is meant: a failure replaced by `0`
  reads downstream as a computed zero, while a missing value stays
  visible.
- `if r.age_days >= 0 then r.age_days else invalid` declares a failure of
  your own: a rule of the domain that a value must pass.

A literal has no type by itself.  It takes the type of the value beside
it: the left side of `??` or `!!`, or the other branch of an `if`.
Anywhere else the checker rejects it, and it also rejects `x ?? missing`
and `x !! invalid`, which would change nothing.

## Testing: `is missing` and `is invalid`

`x is missing` and `x is invalid` are always `true` or `false`, never
missing themselves.  Each asks about one state: an invalid value is not
missing, and a missing value is not invalid.  A value that is present is
`not (x is missing)`.

A test on a name or a field, such as `r.previous`, removes the marker in
the branch it guards.  In `if r.previous is missing then a else b`, `b`
sees `r.previous` as present, so it can compare it without a default.
`not` swaps the branches, `and` combines what both sides establish in
the `then` branch, and `or` does the same in the `else` branch:
`if x is missing or y is missing then a else b` sees both present in `b`.
Any other condition, `(x > y) ?? false` included, removes nothing.

A row forwarded past the test keeps the narrowed field, so the output
column is not optional: `rising` in the example drops the rows without a
`previous` and its `previous` column is total.

A test on a computed value removes nothing, since there is no name to
narrow.  After `if (cast[int!, exact] r.level) is invalid then ...`, the
`else` branch still casts again and discharges with `!!`, as `whole_only`
does in the example.

## Where a marker must be gone

A decision needs an answer for every row, so these positions accept
neither marker:

- the condition of an `if`,
- the values a reduction such as `bag.sum` adds up,
- a key: the key of a table, the order of a window, the key of a `lookup`.

For a condition, say what the unusual case decides: `(r.level >
r.previous) ?? false`.

An invalid value has one more rule: **it is never a column**.  No store,
registry, or view holds one, at any step of a pipeline.  Discharge it in
the same expression, with `!!`, or drop the row with an `if` around it.  A
missing value, in contrast, is stored as it is.

## What can be invalid

Two things produce an invalid value:

- the exact conversion `cast[int!, exact] x`, when `x` is not a whole
  number ([Scalar types](../modelling/scalar-types.md));
- the literal `invalid`;
- a division `a / b`, unless `b` is known not to be zero;
- a power `a ^ b` with a `real` exponent, unless `a` is known not to be
  negative (and not to be zero, when `b` may be negative).

The checker knows a value is not zero or not negative from how it was
computed: a literal, a unit, a count `#b`, a square `x * x`, and sums,
products, and quotients of such values.  So `x / 2.0` and `x / #b` are
plain, while `x / (a - b)` may be invalid.

## Catching a result too large: `try`

An invalid value means the computation had no answer.  A result too large
for its type is different: the answer exists, but an `int` or a `real`
cannot hold it.  Any multiplication can overflow, so marking those would put
`!` on all arithmetic.  The type stays plain, and a program that expects
large values says so with `try`:

```mensura
{{#include ../examples/try-overflow.mensura}}
```

`try e` is `e`, with an invalid value in place of a result too large
anywhere in computing it.  Its type adds `!` to `e`'s, so it is discharged
like any other: `!! d`, `!! missing`, or `is invalid` to route the row
away.  It applies to one value, as a function does, so write the
expression it covers in parentheses.

A result too large outside any `try` is not an error that stops the run.
The value it reaches is dropped, with every row at its key, and reported;
a view that reads it drops what depends on it.  A batch run stops at the
first by default, and `--keep-going` finishes without them
([Loading and exporting](../getting-started/loading-and-exporting.md#when-a-result-is-too-large)).
A service keeps serving the other keys and lists the dropped ones in its
health report.  A sum of `int`s is exact: it is too large only when the
total is, whatever the order of the values.

## Errors you may see

- `` `n` may be invalid, and a failure is never a column ``: add
  `!! missing` to store the value as missing, or `!! d` when the default
  `d` is the value you mean.
- `` an `if` condition may be invalid ``: add `!! true` or `!! false` to
  the condition, in parentheses.
- `` an `if` condition may be missing ``: add `?? true` or `?? false`.
- ``mixing `??` with `!!` needs parentheses``: write `(x ?? a) !! b`.
- `` `invalid` has no type here ``: use it as the default of `!!` or as a
  branch of an `if` whose other branch is a value.
- `` `is known` was removed ``: write `not (x is missing)`.
