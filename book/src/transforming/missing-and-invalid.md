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

## The literals `missing` and `invalid "reason"`

`missing` is the missing value and `invalid "reason"` is the invalid one.

- `x !! missing` turns a failure into a missing value, which a column can
  hold.  In the example, `whole_level` is an `int?`.  Prefer it to a
  literal default unless that number is meant: a failure replaced by `0`
  reads downstream as a computed zero, while a missing value stays
  visible.
- `if r.age_days >= 0 then r.age_days else invalid "an age is never
  negative"` declares a failure of your own: a rule of the domain that a
  value must pass.  The string after `invalid` is required, and says
  which rule the value broke; it is a string literal, written as it
  should be read.  `missing` takes none: nothing was recorded, and no
  rule was broken.

A literal has no type by itself.  It takes the type of the value beside
it: the left side of `??` or `!!`, or the other branch of an `if`.
Anywhere else the checker rejects it, and it also rejects `x ?? missing`
and `x !! invalid "..."`, which would change nothing.

The same goes for a default with nothing to replace: `x ?? d` where `x`
cannot be missing, and `x !! d` where it cannot be invalid, are errors.
Delete the `??` or the `!!`.  A default the data can never reach would tell
a reader that a failure is possible where it is not.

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

A `filter` narrows the rows it keeps the same way, so a column it tests is
not optional after it: `rising` in the example keeps the rows where
`(r.level > r.previous) ?? false` holds, which have a `previous`, so its
`previous` column is total.  This is how a statistic skips missing values:
see [Over the present values
only](statistics.md#over-the-present-values-only).

A test on a computed value removes nothing, since there is no name to
narrow.  Compute the value into a column first, as `whole_only` does in the
example: a failed cast becomes missing with `!! missing`, and then
`filter |_, r| not (r.level is missing)` keeps the rows that have one.  The
kept rows need no default.

## A guard that rules out a failure

A comparison in an `if` condition tells its branches about the sign of a
name or a field.  In

```mensura,ignore
if r.sd > 0.0 then (r.x - r.mean) / r.sd else 0.0
```

the division runs only where `r.sd` is positive, so it cannot fail, and
the result is a plain `real` with no `!!`.  The same holds for a root
(`if x >= 0.0 then math.sqrt x else 0.0`), a logarithm, a fractional
power, and `math.div` or `math.mod` (`if n != 0 then math.mod k n else 0`).
`per_day` in the example divides by an `int` age only where it is
positive.

- `p > e` makes `p` positive where `e` is not negative, `p >= 0.0` makes it
  not negative, and `p < 0.0` makes it not zero.  The operands may come in
  either order: `0.0 < p` is `p > 0.0`.
- The `else` branch sees the opposite: after `if p <= 0.0 then ...`, the
  `else` branch sees `p` positive.
- On an `int`, `p != 0` makes `p` not zero, and so does the `else` of
  `if p == 0`.
- `not`, `and`, and `or` combine the facts as for `is missing`.  An `or`
  that holds keeps what both sides say: `p < 0.0 or p > 0.0` makes `p`
  not zero.

A guard reaches a name or a field, never a computed value: name the value
in a block first, `{ let d = r.a - r.b; if d > 0.0 then x / d else 0.0 }`.
What the guard establishes stays in its branch.  A value bound before the
`if` keeps the type it had, and a column carries no such fact to the next
stage.

`and` evaluates both sides, so `r.n > 0 and r.x / r.n > 1.0` still divides
where `r.n` is zero, and the condition may be invalid.  Write the guard as
an `if` around the division instead.

A value that may be missing is compared after a test, or with its default
in the condition.  `if (r.previous > 0.0) ?? false then a else b` sees
`r.previous` present and positive in `a`, since the condition is true only
where the comparison had an answer: `ratio` in the example does this.  Its
`else` branch learns nothing, since `false` comes from either case.
`?? true` gives the `else` branch the same, and `!! false` and `!! true` do
it for an invalid value.

A guard on a statistic's input does not help the statistic itself:
`stats.std_samp` fails on a group of one, and no comparison names that.
Store it with `!! missing`, as [Statistics](statistics.md) does.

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
the same expression, with `!!`, or drop the row with a `filter`.  A
missing value, in contrast, is stored as it is.

## What can be invalid

Two things produce an invalid value:

- the exact conversion `cast[int!, exact] x`, when `x` is not a whole
  number ([Scalar types](../modelling/scalar-types.md));
- the literal `invalid "reason"`;
- a division `a / b`, unless `b` is known not to be zero;
- a power `a ^ b` with a `real` exponent, unless `a` is known not to be
  negative (and not to be zero, when `b` may be negative).

The checker knows a value is not zero or not negative from how it was
computed: a literal, a unit, a count `#b`, a square `x * x`, and sums,
products, and quotients of such values.  An expression made only of
literals, constants, and units has the sign of its value, so
`x / (60.0 * second)` is plain too.  So `x / 2.0` and `x / #b` are plain,
while `x / (a - b)` may be invalid, unless a guard rules zero out.

## A value that is always invalid

The checker works out the value of an expression made only of literals,
constants, and units, comparisons and `and`, `or`, `not` included.  An
`if` whose condition it works out this way has the type of the branch it
takes: `if 1 > 0 then x / y else 0.0` is typed as `x / y` is.  The other
branch is still checked.

When the value it works out is invalid, the program is rejected, and
the message is the reason: the string written after `invalid`, or the
language's own for a built-in failure, such as `real division by zero`
for `1.0 / 0`.  The same holds through a function call.  A function that
rejects some of its arguments with `invalid "reason"` costs nothing at a
call whose arguments pass, and a call whose argument fails is an error
at that argument:

```mensura
{{#include ../examples/invalid-reason.mensura}}
```

Here `share 0.25 r.weight` is a plain `real`, and `share r.ratio
r.weight` a `real!`, since the ratio is known only per row.  Writing
`share 25.0 r.weight` would be rejected at `25.0`, with "`share` is
always invalid here: a share is a fraction in [0, 1]".  The bundled
statistics work the same way: `stats.quantile 90.0 b.x` is rejected at
`90.0`.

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
- ``mixing `??` with `!!` needs parentheses``: the message shows both
  ways to group the expression, such as `(x ?? a) !! b` and
  `x ?? (a !! b)`; write the one you mean.  The rest of the program is
  still checked, so the errors after it are reported too.
- `` `invalid` has no type here ``: use it as the default of `!!` or as a
  branch of an `if` whose other branch is a value.
- `` `invalid` needs a reason ``: write the rule the value breaks as a
  string after it, `invalid "an age is never negative"`.
- `` `f` is always invalid here: ... `` and `` this value is always
  invalid: ... ``: the value can never be computed; the message is the
  reason, at the argument or the operation that decides it.  Fix the
  argument, such as `0.9` for a 90th percentile.
- `` `is known` was removed ``: write `not (x is missing)`.
- `` `!!` has nothing to remove: this value cannot be invalid ``: delete
  the `!!`.  A guard, a test, or the value's own facts already rule the
  failure out.
- `` `??` has nothing to remove: this value cannot be missing ``: delete
  the `??`, for the same reason.
