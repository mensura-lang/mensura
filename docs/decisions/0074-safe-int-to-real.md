# 0074: `int` reads as `real` where nothing is lost: literals and `/`

## Status

Accepted.  Amends `0014-scalar-domain-taxonomy.md` ("Operator typing
(strict, no coercion)"): two narrow places now read an `int` as a
`real`.  Everything else in that section stands.  Also makes a cast to
the type its operand already has the identity, which
`09-typing-reference.md` rejects today.  Touches
`docs/language/06-expressions.md`, `docs/language/09-typing-reference.md`,
`expr_check`, and the book's numbers pages.  One `formal/` check (see
"Formal backing").

## Context

ADR 0014 split `number` into `int` and `real` and allowed no implicit
conversion between them.  The strictness exists to stop four mistakes:
truncating integer division (`count / total` is `0`), exact equality on
a measurement, a measurement used as a key, and a `real` silently
truncated to an `int`.  All four live in the `real` to `int` direction,
or in `real` equality.  Reading an `int` as a `real` loses nothing up to
2^53 and hides no choice.

Yet the strictness costs most where it protects least.  Writing data
programs, models and people alike hit three patterns again and again:

- an integer literal beside a `real` column, `r.duration > 180` or
  `r.rate * 100`, rejected as mixed operands;
- a ratio of counts, `hits / total`, rejected because `/` is `real`
  only;
- `stats.mean` of an `int` column, which fails inside the library body:
  its sum is an `int` and its divisor a `real`.

The last one contradicts ADR 0014 itself, which defines the mean of an
`int` bag.  Each is repaired with a `cast[real]` that states nothing the
reader did not already know.

## Decision

### 1.  An integer literal takes `real` from the operand beside it

An integer literal (or a negated one) is read as the `real` literal of
the same value when it stands:

- as an operand of `+ - * /` or `< <= > >=` whose other operand is
  `real`-backed;
- as the default of `??` or `!!` on a `real`-backed value;
- as a branch of an `if` whose other branch is `real`-backed.

These are the positions that already give `missing` and `invalid` their
type (ADR 0056 decision 9).  The literal becomes a bare, dimensionless
`real`, and every other rule then applies unchanged: `mass + 1` is
rejected as `mass + 1.0` is, `2 * mass` is accepted, and `x == 3` on a
`real` is still an error because `real` is not equatable.  Its sign
facts are those of its value, as for any literal.

The literal adapts only where it is written.  A binding keeps the type
of its own expression, so `let limit { 80 }` is an `int` wherever it is
used; a function argument, a record field, and the exponent of `^` do
not adapt.  A literal that is a result (a default or a branch) inside a
function body, which one view applies both to an `int` and to a `real`,
is rejected: it would stand for both types at once.

### 2.  `/` reads an `int` operand as a dimensionless `real`

`/` stays true division with a `real` result.  Either operand may now be
an `int`, read as a bare `real` (exponent vector zero), so `int / int`,
`real / int`, `int / real`, and a dimensioned value divided by an `int`
all typecheck.  The dimension and failure rules of `/` are those of
`09-typing-reference.md`, unchanged; an `int` operand carries the sign
facts it has, as `cast[real]` does.  `stats.mean` of an `int` bag then
typechecks without a change to its body.  Integer division remains
unprovided; a future `div` would name it.

### 3.  Nothing else widens

`+ - *` and the orderings between an `int`-typed expression (a column,
a count, a binding) and a `real` stay errors, and their diagnostic
suggests `cast[real]`.  `real` to `int` keeps its named rounding, `real`
keeps no equality.

### 4.  A cast to the operand's own type is the identity

`cast[real] x` with `x : real` is `x`, and `cast[int, m] n` with
`n : int` is `n` for every mode `m`, since an integer is already whole.
Both were errors ("no cast is needed").  The reason to accept them is
code written once for `int` and `real` alike: a bundled function, or a
future generic one, can convert its argument unconditionally, where
today it must know which type it received.  Optionality and failure
lift as for any cast.

The identity holds for the operand's whole type.  A dimensioned value
still cannot be cast, since `cast[real]` would drop its dimension, and
the exact form `cast[int!, exact]` keeps its rule, since its `!` would
claim a failure an `int` cannot have.

## Consequences

- `09-typing-reference.md` gains the two rules beside the numeric
  operators; the "since nothing coerces" sentence is reworded, and the
  identity cast leaves its list of errors.  The book page on numbers
  shows `r.duration > 180` and `hits / total`.
- Programs that cast only to satisfy these rules keep working; the casts
  become optional.
- Accept rows join the corpus for each adapting position, for each `/`
  combination, and for both identity casts; rejection rows pin a binding
  that does not adapt, `int + real` on columns, `mass + 1`, `x == 3` on
  a `real`, and `cast[int!, exact]` of an `int`.  The existing row for
  "no cast is needed" goes.

## Formal backing

Decision 2 reuses the `cast[real]` row of ADR 0056 decision 7: an `int`
read as a rounded `real` keeps non-zero and non-negative, because
rounding is monotone and fixes zero, and no non-zero integer rounds to
zero where one and minus one are representable
(`Rounding.intCast_nonneg`, `Rounding.intCast_ne_zero` in
`formal/Mensura/Expr/Sign.lean`).
Decision 1 needs none: an adapted literal is an ordinary `real` literal.
Nor does decision 4: the identity keeps every fact of its operand.

## Alternatives considered

1. **Widen `int` to `real` everywhere it meets one.**  Rejected: the
   split between counts and measurements would become advisory inside
   expressions, and `count + temperature` would typecheck.  Once
   literals adapt and `/` accepts `int`, an explicit `cast[real]` on a
   column is rare and says something.
2. **`int / int` gives `real`, mixed `/` stays an error.**  Rejected: it
   leaves `stats.mean` broken for one of `int` and `real`, since a mean
   divides its element type by a count.
3. **Literal defaulting through bindings**, as in Haskell.  Rejected: a
   binding's type would depend on its uses, and the diagnostics on a
   conflict between two uses are hard to make clear.
4. **Keep the identity cast an error, or make it a warning.**  The
   error catches a wrong belief about a column's type, but that belief
   surfaces anyway at the first operation that needs the other type,
   and the error blocks code written for both types.  A warning would
   block nothing yet still fire inside such code at every use.

## Open questions

- Whether `` `<<` `` and `` `>>` `` (and so `bag.min`, `bag.max`) should
  adapt a literal operand as the orderings do.  No use has appeared.
