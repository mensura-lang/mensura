# 0056: Failure as a second marker, `T!` and `!!`

## Status

Accepted and implemented.  The facts of decision 7 are proved in
`formal/Mensura/Expr/Sign.lean`.  Three refinements came with the
implementation: the first open question is resolved (a `+` fold of
positives is positive, since a bag is never empty); `#b` is positive
with no condition on `dense` (a fiber is never empty, and `dense` fills
a reduced column without evaluating an expression over an empty
fiber); and a third fact, exactly one, holds of a unit and survives
`*`, `/`, and an integer `^` exactly, so a unit product or power stays
non-zero and `9.8 * meter / second^2` is plain.

Amended by `0060-undefined-and-unrepresentable.md`: an overflow is
unrepresentable, caught by `try` or dropping its output, rather than
an evaluation error (decision 6).

Amended by `0077-guards-discharge-failure.md`: a comparison in an `if`
gives its branch sign facts (lifting the deferral of alternative 5 and
decision 8's "no fact follows an `if`"), a closed expression has the
facts of its folded value, and a `!!` or `??` with nothing to remove is
an error, generalizing decision 9's rejection.

Amended by `0079-invalid-reasons.md`: the `invalid` literal of
decision 9 carries a required reason, `invalid "msg"`, and a value that
folding decides is invalid is a compile error with that reason.

Amends ADR 0039 (decision boundaries also demand `!`-free
values, and `is known` is removed) and ADR 0053 (the exact cast is
`cast[int!, exact]`).  Touches
`04-grammar.md` (the `!` type suffix, `!!`, `is invalid`, and the
literals `missing` and `invalid`),
`06-expressions.md`, `09-typing-reference.md`, `expr_check`, the
runtime's scalar evaluator, and the `stats` module.  Storage is
unchanged.  `formal/` gains the two facts of decision 7.

## Context

A partial operation has three possible answers when the data makes it
undefined.  Folding the failure into a missing value (ADR 0053's exact
cast) makes "the input was absent" and "the input was malformed" the
same value.  Storing `NaN` hides it, and issue #134 closed that door: a
`real` is always finite.  What remains today is the evaluation error,
so one constant column or one zero denominator stops the whole run.

Spreadsheets separate the two states already: a blank cell and
`#VALUE!`, with `IFERROR` handling only the second.

## Decision

### 1.  `!` marks a value that may have failed

| Type | States |
|---|---|
| `T` | a value |
| `T?` | a value or absent |
| `T!` | a value or failed |
| `T?!` | a value, absent, or failed |

The markers are flat and independent, written in that order.  A failure
carries no payload.

### 2.  Operators lift; failure wins

Every scalar operator and function lifts over `!` as it does over `?`
(ADR 0039, decision 1).  The result is failed when any operand is
failed, otherwise absent when any operand is absent.

### 3.  `!!` discharges `!`

`e !! d` is `e`'s value unless `e` failed, and `d` then.  It types as
`??` does: `d` has `e`'s scalar type, dimension included, and the result
keeps a `!` only if `d` has one.  `??` leaves a failure failed and `!!`
leaves an absence absent, so the two commute.  `!!` is unranked beside
`??` (ADR 0040): a chain of one needs no parentheses, and the two
meeting take them, `(x ?? 0.0) !! 1.0`.

### 4.  `is invalid`

`e is invalid` tests for a failure.  It joins `is missing`: a total
`bool` that does not narrow.  Each test asks about one state of a `T?!`,
so a failed value is not missing and a missing one is not invalid.

`is known` is removed.  With two states it was the negation of
`is missing`; with three, "known" would have to mean neither missing nor
invalid, a third word for what is left when both tests are false.  A
present value is `not (x is missing)`, and the parser says so where
`is known` is written.  `bag.count_known` keeps its name, with the body
`if v is missing then 0 else 1`.

### 5.  Failure never passes a decision or reaches storage

- The condition of `if`, the value of a fold or scan, and a key must be
  free of `!`, as they must be total (ADR 0039, decision 3).  `and` and
  `or` lift like any operator.
- No store, registry, or view column has a `!` type.  A view discharges
  every `!` before its last stage, with `!!` or by routing the rows
  away:

  ```mensura
  |> flat_map |_, r| if (r.a / r.b) is invalid then r else ()
  ```

  So a view never reads a `!` from another view, and the table model in
  `formal/` is unchanged: `!` lives only in expressions.

  The rule holds at every stage and not only the last: a table's
  qualifiers have no failure axis, so the record a `flat_map` or
  `map_bags` yields is rejected as soon as a field may have failed.  The
  discharge is written in the expression that produced the `!`, or in an
  `if` around the row.
- A declared type takes no `!`: a store, registry, or shape field, a
  unit's key field, and a const ascription.
- A const expression has no `!`: a failure while folding stays a
  compile error.

### 6.  What produces `!`

An operation produces `!` when the data can make it undefined and the
checker cannot rule that out with the facts of decision 7.

| Operation | Plain when | Otherwise |
|---|---|---|
| `a / b` | `b` is non-zero | `real!` |
| `a ^ b`, `b` a `real` | `a` is non-negative, and non-zero unless `b` is a non-negative literal | `real!` |
| `a ^ n`, `n` a negative `int` literal | `a` is non-zero | `real!` |
| `cast[int!, exact] x` | never | `int!` |
| `parse` | never | `T!` |

`parse` (the ADR proposed in pull request #132) lifts in its scalar
form.  Its record form takes a total `text` and returns the record or a
failure, `R!` with total fields; an optional text is parsed field by
field until optional records exist.  `format` lifts and never fails.
`div`, `mod`, `sqrt`, and `log` (issue #112) follow this rule when they
land.

Overflow is outside `!` and stays an evaluation error: valid data
cannot practically cause it, and otherwise every `+` and `*` would be
`real!`.

### 7.  Two facts on expressions

The checker tracks **non-zero** and **non-negative** on `real` and
`int` expressions, conservatively.

| Expression | Non-zero | Non-negative |
|---|---|---|
| a literal, by its parsed value | if not `0` | if not negative |
| a unit (`si.km`) | yes | yes |
| `#b`, for a fiber with no `dense` upstream | yes | yes |
| `cast[real] e` | as `e` | as `e` |
| `e * e`, the same expression twice | no | yes |
| `a * b`, `a + b`, a `+` fold | no | if every part is |
| `a / b` | no | if both are |
| `a ^ b` | no | if `a` is |
| anything else | no | no |

Non-zero does not survive `*` or `^`: `1e-200 * 1e-200` is `0.0`.
Non-negative survives because rounding is monotone.  `formal/` states
both over an ordered field and admits only rules that also hold after
rounding, which is this table.

### 8.  The `stats` module

`var_samp`, `std_samp`, `cov_samp`, `corr`, `skew_*`, and `kurt_*`
become `real!`: a group of one has no sample variance.  The guards
written as `if range xs > 0` become a `!!`, since no fact follows an
`if`.  The module counts with a fold, which carries no non-zero fact;
see the first open question.

### 9.  `missing` and `invalid` are literals

`missing` is the absent value and `invalid` the failed one.  With the
first a failure discharges into an absence, `rate !! missing`.  With
the second a program declares its own failures, which is how a domain
rule rejects a value:

```mensura
if r.age >= 0 then r.age else invalid
```

Both are reserved words in value position, as `true` and `false` are,
and each shares its spelling with its test.  Neither has a scalar type
of its own: it takes one from the other side of `!!` or `??`, the other
branch of an `if`, or a field annotation, `(.rate : real? = missing)`,
and is an error where nothing supplies one.  The result is `T?` or
`T!`, under the rules above and ADR 0039's.  A const expression cannot
hold `invalid` (decision 5).

A discharge whose default is the state it discharges, `x ?? missing` or
`x !! invalid`, is rejected: it does nothing.  The field annotation is
not a source of the type yet, because a record field's annotation is
parsed and not checked; the other two positions are implemented.

## Consequences

- The runtime gains a failed value that the type system keeps out of
  storage.  The division and fractional-power errors of issue #134
  become failed values; overflow stays an error.
- Of the 21 divisions in the views of `docs/examples`, the corpus, and
  the book, 17 are a mean over `cast[real] #b` and stay `real`.  Four
  become `real!`: a BMI over a squared height, and three rates over a
  time difference, which discharge with `!! missing`.
- The book documents `!`, `!!`, `is invalid`, and the two literals
  beside `?`, and the
  "Reals are finite" section points to them.

## Alternatives considered

1. **Fold failure into absence** (the exact cast today).  Rejected: it
   merges a structural absence with a recording failure.
2. **An evaluation error everywhere** (today, after issue #134).
   Rejected: one bad row stops the run, and the program never says what
   a constant column means.
3. **`NaN` and infinity as values.**  Rejected on issue #133: `NaN`
   breaks comparison and order, and no backend stores it the same way.
4. **A result type with an error payload.**  Rejected: it nests, and
   the reason is already in the expression the author wrote.
5. **Facts following `if` conditions.**  Deferred with ADR 0039's
   narrowing; `!!` covers the one consumer.
6. **Another spelling for `!!`.**  In Kotlin `x!!` asserts non-null,
   nearly the opposite.  Accepted for the symmetry with `??`.
7. **`?` or `none` as the missing literal.**  A bare `?` would clash
   with a postfix `?` on types if types become values (`f x ?`), and
   `none` would be a second word beside `is missing`.
8. **`undefined` or `failed` for the failed value.**  `undefined` means
   absent in JavaScript and fits only the arithmetic cases; `failed`
   describes an operation, where `known`, `missing`, and `invalid`
   describe a value.

## Open questions

- **A count that is non-zero inside a module.**  Resolved: a `+` fold
  of positive values is positive, because every bag is a fiber or
  derived row by row from one and a fiber is never empty
  (`foldSum_pos`).  `stats.mean` stays a plain `real`.
- A count over the paper-1 benchmark tasks of the divisions that stay
  `real!`.
