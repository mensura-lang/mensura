# Functions on numbers

Square roots, logarithms, integer division, and closeness tests live in the
bundled `math` module, so a program that uses them says `import math`.

```mensura
{{#include ../examples/math-functions.mensura}}
```

| function | takes | gives |
| --- | --- | --- |
| `math.abs x` | an `int`, a `real`, or a quantity | the same type |
| `math.sqrt x` | a `real` or a quantity | the root, in half the dimension |
| `math.exp x`, `math.ln x` | a `real` with no dimension | a `real` |
| `math.div a b`, `math.mod a b` | two `int`s | an `int` |
| `math.round n x`, `math.round_even n x` | a digit count and a `real` with no dimension | a `real` |
| `math.sign x` | a `real` or a quantity | `-1.0`, `0.0`, or `1.0` |
| `math.close_abs tol a b` | a tolerance and two values | a `bool` |
| `math.close_rel r a b` | a fraction and two values | a `bool` |

## When there is no answer

A function whose answer may not exist gives a value that may be
[invalid](missing-and-invalid.md), as `/` does: `math.sqrt` of a negative
number, `math.ln` of a number that is not positive, and `math.div` or
`math.mod` by zero.  The compiler adds the `!` only when it cannot tell the
case away.  The root of a square, `math.sqrt (x * x)`, is plain, and so is
`math.ln 2.0` or `math.div n 12`.  A column read from a store carries no
such knowledge, so in the example the root of `area` needs `!! missing`,
unless a guard rules the case out: in
`if r.rate > 0.0 then math.ln r.rate else 0.0` the logarithm is plain
([Missing and invalid values](missing-and-invalid.md#a-guard-that-rules-out-a-failure)).

A result too large for its type is different: `math.exp 1000.0` has an
answer that a `real` cannot hold.  Its type stays plain, as `*` does, and
[`try`](missing-and-invalid.md#catching-a-result-too-large-try) catches it.

## Units come along

`math.abs` keeps a quantity's dimension, and `math.sqrt` halves it: the root
of an area is a length.  The root of a length has no dimension to give, so it
is an error, as are `math.exp` and `math.ln` of any quantity; divide by a
unit first, as in `math.ln (d / meter)`.

## Integer division

`int / int` is an error, because there is more than one way to round.
`math.div a b` rounds down, toward negative infinity, and `math.mod a b` is
what is left, with the sign of `b`: `math.div (-7) 12` is `-1` and
`math.mod (-7) 12` is `5`.  For a positive `b`, `math.mod a b` is always
between `0` and `b - 1`, which is what grouping into periods needs.  To turn
a `real` into an `int`, use [`cast`](../modelling/scalar-types.md).

## Rounding to digits

`math.round n x` rounds `x` to `n` digits after the decimal point and keeps
it a `real`: `math.round 2 3.14159` is `3.14`.  A negative `n` rounds to
tens, hundreds, and so on: `math.round (-2) 1250.0` is `1300.0`.  The digit
count comes first, so `x |> math.round 2` reads left to right.

The two functions differ only at a tie.  `math.round` sends a half away from
zero, as `cast[int, round]` does, so `math.round 1 0.25` is `0.3`.
`math.round_even` sends it to the even digit, as `cast[int, round_even]`
does and as Python, NumPy, and R do by default, so `math.round_even 1 0.25`
is `0.2`.  A tie is judged on the exact value the `real` holds.  `2.675` is
held as a binary number just below it, so it is not a tie, and both give
`2.67` at two digits.

Decimal places depend on the unit: two digits of metres are not two digits
of millimetres.  So a quantity is an error; divide by a unit first, as in
`math.round 1 (r.area / (meter * meter))`.

## Close, not equal

Two `real`s are never compared with `==`.  Ask whether they are close:
`math.close_abs tol a b` is within an absolute tolerance, which has the
values' unit, and `math.close_rel r a b` is within the fraction `r` of the
larger one.  Nothing is relatively close to zero but zero, so combine the
two with `or` when values can be near zero.  There is no default tolerance:
how close counts as equal depends on the measurement.  Closeness is not
transitive, so it cannot be a key or match rows in a `lookup`.
