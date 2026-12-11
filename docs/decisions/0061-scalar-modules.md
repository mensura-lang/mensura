# 0061: Scalar operations in bundled modules: `math`, `calendar`, `unicode`

## Status

Accepted and implemented: `math`, with `stats` rewritten on it
(decision 10), then `calendar` and `unicode`.  Four refinements came
with the implementation: the primitives are spelled `__abs` and
so on, under a new rule that a name starting with `__` is reserved for
the toolchain, a lex error in a program and allowed in a bundled
module's source (`04-grammar.md`); a const expression
computes a `math` call, a failure there being a diagnostic; and the
facts table gains two rows, each proved in `Sign.lean`: `abs` and
`sqrt` also keep exactly one, and `mod` by a positive divisor is
non-negative; and `year`, `month`, and `day` are positive and
`byte_length` and `code_points` non-negative, facts read off the date
domain's range and a count's, not derived by rounding, so they need no
lemma.  The IANA release is tzdata 2026f, bundled in `jiff-tzdb`; the
case mapping is the standard library's, held to the pinned Unicode
version by a test.  Issue #112.  Builds on ADR 0027 (bundled modules), ADR 0031
(primitives as values, derived vocabulary as const bindings), ADR 0053
(`cast`), ADR 0054 (NFC, the pinned Unicode version), ADR 0056 (the
failure marker and the sign facts), ADR 0057 (`format`), and ADR 0060
(undefined and unrepresentable results).  Touches
`06-expressions.md`, `09-typing-reference.md`, `11-physical-units.md`,
`expr_check`, the evaluator, the `stats` module, and
`formal/Mensura/Expr/Sign.lean`.

## Context

The scalar types are close to right but have almost no operations:
`int` has no division, `real` no root, logarithm, or closeness test,
`date` no parts, and `text` only `==`.  Three modules supply them, and
they share one set of rules, which this ADR fixes once.

## Decision

### 1.  Shape: few primitives, the rest written in Mensura

Each module is a bundled source like `bag`: a handful of primitives and
const bindings over them, each binding pinned by an oracle test.  The
primitives are visible only to bundled sources, so a program reaches
them through the module (`math.sqrt`), and the initial environment does
not grow (ADR 0031 decision 11).

### 2.  Names

No module is named after a type, since types may become values
(`cast[real]` already puts one in expression position): hence `unicode`,
not `text`, and `calendar`, not `date`.  `bytes` stays reserved for a
future raw-data type.  `time` is a dimension, so it is not a module.

### 3.  Markers lift as for operators

Every function lifts `?` and `!` on each argument as an operator does
(ADR 0039, ADR 0056 decision 2), and narrowing (ADR 0059) applies to
its arguments as to any expression.

### 4.  Failure follows ADR 0060

- An operation the data can make **undefined** returns `!`, unless a
  sign fact rules the case out (ADR 0056 decisions 6 and 7): `sqrt` of
  a negative, `ln` of a non-positive, `div` and `mod` by zero, an
  unknown zone.
- A result that exists but **cannot be represented** keeps the plain
  type, as `int` and `real` overflow do: `exp` too large, a `date` past
  the representable range.  A program handles it with `try`; otherwise
  the output is dropped and reported.

### 5.  Dimensions follow the function

Each function states what it does to a dimension, and the checker
enforces it: `abs` keeps it, `sqrt` halves it and needs every base
exponent even (`sqrt` of an area is a length, of a length is rejected),
`exp` and `ln` take dimensionless values only.  `calendar` and `unicode`
take no quantities.

### 6.  Reproducible by construction

No operation reads a locale, the clock, or an ambient zone.  External
tables are pinned by the toolchain and documented with the version each
release accepts: the Unicode version (ADR 0054) and the IANA time zone
database.  `sqrt` is correctly rounded (IEEE 754); `exp` and `ln` come
from a portable implementation (the `libm` crate), so their bits are the
same on every platform, though not correctly rounded.

### 7.  `math`

| Binding | Type | Notes |
|---|---|---|
| `abs` | `D[real] -> D[real]`, `int -> int` | primitive; non-negative, keeps non-zero |
| `sqrt` | `D^2[real] -> D[real]` | primitive; non-negative, keeps non-zero |
| `exp` | `real -> real` | primitive; non-negative (underflow gives `0`) |
| `ln` | `real -> real` | primitive |
| `sign` | `D[real] -> real` | `-1.0`, `0.0`, or `1.0`, written with `x < -x` |
| `div`, `mod` | `int -> int -> int` | primitives; floor division, `mod` has the divisor's sign |
| `close_abs` | `D[real] -> D[real] -> D[real] -> bool` | `abs (a - b) <= tol` |
| `close_rel` | `real -> D[real] -> D[real] -> bool` | `abs (a - b) <= r * (abs a >> abs b)` |

The facts in the notes extend ADR 0056 decision 7's table, and each is
proved in `Sign.lean`.  Floor division matches `window`'s grid and keeps
`mod b` in `[0, b)` for a positive `b`.  `int / int` stays undefined;
rounding a `real` stays `cast[int, mode]`.

Closeness is a predicate only: it is not transitive, so it is never an
equivalence, a key, or a `lookup` criterion.  There is no default
tolerance, since how close is equal is a fact about the measurement.
The absolute tolerance carries the operands' dimension, so a bare `0.1`
against kelvins is rejected.  Both forms are symmetric, and
`close_abs t a b or close_rel r a b` is Python's `isclose`; relative
closeness alone treats nothing as close to zero, which the docs say.

### 8.  `calendar`

| Binding | Type | Notes |
|---|---|---|
| `year`, `month`, `day` | `date -> int` | primitives; month `1` to `12` |
| `weekday` | `date -> int` | ISO 8601, Monday `1` to Sunday `7` |
| `day_of_year` | `date -> int` | `1` to `366` |
| `add_days` | `int -> date -> date` | primitive |
| `add_months` | `int -> date -> date` | primitive; clamps to the month's last day |
| `date_in` | `text -> instant -> date!` | the civil date in an IANA zone; an unknown zone fails |

`add_months` is a function, not a difference: months are not group
elements (`Jan 31 + 1 month - 1 month` is not `Jan 31`), as ADR 0036
anticipated.  `diff(date)`, and so `date - date`, stays deferred to the
`period` domain ADR 0036 sketches; nothing here commits to an `int` day
count.  A zone is data, an argument, never a mode.

### 9.  `unicode`

| Binding | Type | Notes |
|---|---|---|
| `lower`, `upper` | `text -> text` | default full case mapping, locale-free (`ß` to `SS`) |
| `trim` | `text -> text` | removes `White_Space` at both ends |
| `contains`, `starts_with`, `ends_with` | `text -> text -> bool` | on NFC code points; the needle first |
| `byte_length` | `text -> int` | UTF-8 bytes |
| `code_points` | `text -> int` | code points of the NFC text |

Every produced text is renormalized to NFC (ADR 0054 decision 3), since
case mapping can denormalize.  There is no `length`: its meaning varies
by language (bytes, UTF-16 units, code points, graphemes), so each
count names its unit.  Graphemes are left out until wanted; the pinned
Unicode version would keep them reproducible.  `contains` may match
inside a combining sequence, which the docs note.  Concatenation is
`format` (ADR 0057): `format "{.a}-{.b}" r`.  No regular expressions.

### 10.  `stats` returns to textbook form

With `abs`, `sqrt`, and `sign`, the `stats` workarounds (the root taken
of a dimensionless ratio, the local `sign`) are replaced.  `std_pop` is
`sqrt (var_pop xs)`, plain by the non-negative fact of a variance; the
`real!` results of ADR 0056 decision 8 are unchanged.

## Consequences

- Three modules and a dozen primitives, with no grammar change.
- One rule for failure and one for dimensions cover every later
  function, so a new one states only its row.
- The toolchain gains `libm` and a pinned time zone database.

## Alternatives considered

1. **One ADR per module.**  Rejected: decisions 1 to 6 would be
   restated three times and could drift.
2. **Functions in the initial environment.**  Rejected: ADR 0031 moved
   the derived vocabulary out to keep the environment small, and
   `sqrt` beside `fold` would undo that.
3. **A `++` operator for text.**  Rejected for now: `format` already
   concatenates, and a grammar change wants a second use.
4. **Missing instead of `!` for undefined results**, as issue #112 first
   proposed.  Superseded by ADR 0056: absence and failure stay apart.
5. **Platform `ln` and `exp`.**  Rejected: their last bit varies by
   C library, which breaks decision 6.

## Open questions

1. Whether `calendar` needs time-of-day parts of an `instant` in a zone
   (`hour_in`), for hour-of-day features.
2. Text slicing by code point, and whether a consumer needs it.
