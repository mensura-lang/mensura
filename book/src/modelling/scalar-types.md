# Scalar types

Every attribute and key field has a **scalar type**, the domain of values it
may hold.  Mensura keeps this set small on purpose: a few well-understood
domains, each with clearly defined behaviour, rather than a sprawling type
zoo.  The core stays minimal and grows only when a feature needs it.

There are eight scalar types today:

```mensura
{{#include ../examples/scalar-types.mensura}}
```

- `text` for labels, names, and identifiers: Unicode text.
- `int` for discrete whole numbers: counts, years, integer identifiers.
- `real` for continuous measurements: a temperature, a vibration amplitude.
- `bool` for a yes/no flag.
- `date` for a calendar day, such as `2026-03-14`, with no time of day.
- `instant` for a moment on the physical timeline, in UTC to the
  millisecond, such as `2026-03-14T08:26:53.000Z`.
- `datetime` for a wall-clock reading with no zone, a day and a time of
  day, such as `2026-03-14T09:26:53.000`.
- A named `enum` for a fixed, finite set of string variants.

`instant` and `datetime` look alike but mean different things.  An
`instant` names one moment everywhere; a `datetime` is what a clock
showed, and which moment that was depends on where the clock was.  So a
timestamp written with an offset (`Z`, `+01:00`) is an `instant`, and
one written without is a `datetime`.  Both are read with a `T` or a
space between the date and the time, with seconds and up to three
fraction digits; a text of the wrong kind is rejected, with a pointer to
the other type.  Nothing turns one into the other without a zone: see
[Dates and times](../transforming/calendar.md).

## Properties

A type's behaviour is described by four properties.  Each one decides which
operations a value of that type admits.

| type     | equatable | orderable | numeric | enumerable |
| ---      | ---       | ---       | ---     | ---        |
| `text`   | yes       | no        | no      | no         |
| `int`    | yes       | yes       | yes     | no         |
| `real`   | **no**    | yes       | yes     | no         |
| `bool`   | yes       | no        | no      | no         |
| `date`   | yes       | yes       | no      | no         |
| `instant` | yes      | yes       | no      | no         |
| `datetime` | yes     | yes       | no      | no         |
| `enum`   | yes       | no        | no      | **yes**    |
| `enum ... ordered` | yes | yes  | no      | **yes**    |

- **equatable** values support `==` and `!=`.  Every type is equatable except
  `real`: two continuous measurements are never reliably "equal" (the
  floating-point equality problem), so the type system forbids the question
  rather than letting it mislead.
- **orderable** values support `<`, `<=`, `>`, `>=` and the `min`/`max`
  aggregates.  The ordered types are the two numerics, the three temporal
  types (each compared only with its own kind), and an enum declared
  `ordered` (ordered by how its variants are written, see
  [Enumerations](stores.md#enumerations)), so `temperature > 30.0` and
  `min visit_date` are well-typed, while strings and plain enums are compared
  only for equality.
- **numeric** values support arithmetic (`+ - * / ^`) and the `sum` aggregate.
  Both operands of `+ - *` must be the *same* numeric type, with two
  exceptions where nothing is lost.  An integer literal beside a `real`
  reads as a `real`, so `r.duration > 180` and `r.rate * 100` need no `.0`.
  And `/` is true division with a `real` result whatever its operands, so
  `hits / total` and `bag.sum b.x / #b` give the fraction, never a
  truncated integer.  Anywhere else an `int` meets a `real` through `cast`;
  see [Converting between numbers](#converting-between-numbers) below.
- **enumerable** types have a finite, listable set of values.  Only `enum`
  qualifies; this is what lets a reshape spread the values across column names.

## Keys

A key field (a unit's identity, [Units and keys](units.md)) must be
**key-eligible**, which is exactly *equatable*: identity is decided by equality,
so a key must support it.  That admits `text`, `int`, `bool`, `date`,
`instant`, `datetime`, and `enum`, and excludes `real`.  A continuous measurement is not an identity; if
you find yourself wanting to key by one, the value you mean is almost always a
discrete `int` (a tick, a bucket) or an `enum` (a category).

## Writing numbers

The spelling of a number literal decides its type.  Digits alone are an
`int`: `42`.  A dot, an exponent, or both make a `real`: `3.14`, `1e5`,
`1.5e-3`.  The dot may also start or end the number, so `.5` is `0.5` and
`5.` is `5.0`.  A number has no leading zero, so `007` is rejected, and a
sign is the negation operator applied to the literal.

A dot right after a name is still a field access, so `r.x` reads a field and
`r.5` is an error; write `0.5`, or leave a space.  Likewise `5.x` reads the
field `x` of `5`, which is an error too.

## Reals are finite

A `real` is always a finite number.  There is no `NaN` and no infinity.  An
operation the data can make undefined, a division by zero (`x / 0.0`), a
negative number raised to a fractional power (`(-1.0) ^ 0.5`), or zero
raised to a negative power, gives an
[invalid](../transforming/missing-and-invalid.md) value instead, unless the
checker can tell it never happens (dividing by `2.0`, by a count, or by
a unit such as `second^2`, say).  A result too large to represent is
**unrepresentable**, as an `int` overflow is: the value it would be part of
is dropped and reported, unless the program catches it with
[`try`](../transforming/missing-and-invalid.md#catching-a-result-too-large-try).
A literal too large for a `real` is rejected before the program runs.  A result too small to represent rounds to zero, as every
`real` result rounds.

This keeps a failed computation out of your data.  In a dataframe, a z-score
over a constant column or a mean over an empty group becomes a `NaN` that is
stored, averaged, and compared without complaint (every comparison with it
is false).  In Mensura the division says it may be invalid, and the program
must decide what that means before the value is stored.  When a
divisor can be zero, say what that means in the program, for example
`if sd > 0.0 then (x - m) / sd else 0.0`, or compute the ratio where its
denominator cannot be zero.

A failure the program expects and wants to keep running through has its own
state, an **invalid** value, with a marker on the type and an operator that
supplies the default: see [Missing and invalid
values](../transforming/missing-and-invalid.md).

## Text is normalized

Unicode can spell the same visible text more than one way: `é` is either one
code point or an `e` followed by a combining accent.  The two render
identically, and a language comparing raw code points would treat them as
different keys that silently fail to join.  Mensura closes the gap where text
enters.  All text, whether a literal in your program or a value ingested
into a store, is converted to NFC, the composed form, so equality, keys, and
`lookup` agree with what you see.  The conversion is silent: it never rejects
text for being decomposed, and two payloads that differ only in this way land
on the same row.  Enum variants are normalized too, so two variants that
differ only in normalization are reported as a duplicate.  Names (fields,
units, stores, views) are normalized the same way, and a field name in
ingested data matches its column after normalization.

The toolchain pins one Unicode version (18.0) for this.  Text holding a
code point that version leaves unassigned is rejected, in source and at
ingestion alike, with an error naming the code point (`U+0378`, say): its
meaning could change once a later version assigns it.  Private-use code
points are assigned, and are accepted.

## Converting between numbers

An integer literal adapts only where it is written.  A named value keeps its
type, so after `let limit { 80 }`, `limit` is an `int` everywhere, and
`r.duration > limit` on a `real` duration is an error; a literal also does
not adapt as a function argument, a record field, or the exponent of `^`.
An `int` column beside a `real` is likewise an error, and the message names
the conversion: `r.count * r.rate` is written `cast[real] r.count * r.rate`.

Outside the literal and `/`, a conversion is written with `cast`.  The
brackets name the type you want, and, where there is more than one way to
get there, how:

| from     | to     | write                  | result                                  |
| ---      | ---    | ---                    | ---                                     |
| `int`    | `real` | `cast[real] n`         | always succeeds                         |
| `real`   | `int`  | `cast[int, round] x`   | rounds; the mode is required            |
| `real`   | `int!` | `cast[int!, exact] x`  | invalid unless `x` is a whole number    |

A cast to the type a value already has returns the value: `cast[real] x` of a
`real` is `x`, and `cast[int, round] n` of an `int` is `n`, whatever the
mode.  So a function meant for both kinds of number can convert its argument
without knowing which one it received.  Such a cast still cannot fail, so
`cast[int!, exact]` of an `int` is an error.

The rounding modes are `floor`, `ceil`, `trunc`, `round`, and `round_even`.
`round` sends a half away from zero (`2.5` becomes `3`, `-2.5` becomes `-3`);
`round_even` sends it to the even neighbour (`2.5` becomes `2`, `0.5` becomes
`0`), which avoids drifting upward when many halves are summed.  A value too
large for an `int` is unrepresentable rather than wrapped around.

The `!` in `cast[int!, exact]` is part of the result type: a conversion that
can fail must say so, and the compiler rejects `cast[int, exact]` and asks for
the `!`.  The result is an `int!`, a value that may be **invalid**, and the
program says what to do with a failure before the value is stored, for
example `cast[int!, exact] x !! missing`
([Missing and invalid values](../transforming/missing-and-invalid.md)).  A
missing value stays missing through any cast, and a cast over a bag
converts each element, as `bag.sum (cast[real] b.hours)` does.

A few conversions are deliberately not casts.  A physical quantity is read as
a number by dividing by a unit (`d / si.km`), never cast.  Text is not cast
to or from a number: [`format`](../transforming/format.md) writes a value as
text.  A `bool` does not become an `int`: to count true values, use
`bag.count_true` or `bag.count_if`.
