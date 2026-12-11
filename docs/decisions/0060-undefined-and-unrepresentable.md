# 0060: Undefined and unrepresentable results; `try` and dropped outputs

## Status

Accepted and implemented, except magnitude facts (decision 6), which
come later; the `real` fold of decision 4 is
`0062-correctly-rounded-sums.md`.  Open question 1 is
resolved: a degraded read carries the header `Mensura-Degraded: true`.
Amends ADR 0056 decision 6 (overflow is no longer only an
evaluation error), ADR 0045 (the materializer on an evaluation error),
and ADR 0058 (a batch run on an evaluation error).  The scalar modules
of ADR 0061 follow its rule.  Touches `04-grammar.md`, `06-expressions.md`,
`09-typing-reference.md`, `docs/toolkit/06-serving.md`,
`docs/toolkit/08-batch-io.md`, the parser, `expr_check`, the evaluator,
and the materializer.  Issue #155.

## Context

An evaluation error stops the whole run.  In a batch run that is
acceptable; in the service it is not: the write log is append-only, so
one ingested value that a view overflows (a `1e200` squared) fails that
view on every poll, and nothing inside or outside the language recovers
it.

ADR 0056 kept overflow outside `!` because marking it would make every
`+` and `*` fail.  That reasoning holds, but it left overflow with no
recovery at all.

Prior art splits three ways.  SQL engines recover to `NULL`, per
operation (Spark's `try_add`, BigQuery's `SAFE.` prefix, `TRY_CAST`) or
over an expression (DuckDB's `TRY`), which conflates absent with broken.
Streaming frameworks route failing records to a dead-letter output
(Beam, Flink), which silently falsifies aggregates and completeness.
Global modes (Spark with ANSI off, pandas `errors='coerce'`) change what
every operation means.

## Decision

### 1.  Two kinds of failure

| Kind | Meaning | Examples | Route |
|---|---|---|---|
| **Undefined** | no correct answer exists | `x / 0.0`, `sqrt` of a negative, a failed `parse`, an unknown zone | `!`, required (ADR 0056) |
| **Unrepresentable** | the answer exists but is outside the type's range | `int` or `real` overflow, `exp` too large, a `date` past the range | the plain type; decisions 2 and 3 |

Undefined results are common in real data, and the sign facts keep the
marker where it is earned.  Unrepresentable results are rare, and
marking them would put `!` on all arithmetic.  So the first is in the
type and the second is not.

### 2.  `try e` handles the unrepresentable in the program

`try e` has type `T!` where `e` has type `T` (markers join: a `T?`
gives `T?!`).  An unrepresentable result anywhere in the evaluation of
`e`, including the functions and module bodies it calls, makes the
value `invalid`.  It is then handled like any failure, with `!!` or
`is invalid`:

```mensura
try (r.a * r.b) !! missing
if try (bag.sum b.amount) is invalid then () else r
```

`try` applies to one argument as a function does, so its scope is
always a term or a parenthesized expression.  It catches only what the
data causes; a resource limit or a toolchain fault is never caught.

### 3.  Unhandled, the output is dropped and reported

An unrepresentable result outside a `try` drops the **output** whose
computation it was in, never an input row: the view's row, or its
group's row, is absent.  Dropping an input row would leave an aggregate
that looks right and is wrong.

- **Service.**  The view stays live with its other keys.  `health`
  lists each dropped key with the error, the expression, and the write
  position that caused it.  A read of a view with drops is flagged
  degraded, since its static completeness no longer holds, and a view
  that reads a degraded view is degraded too.  A dropped key returns
  when a later write changes its inputs or the program is redeployed.
- **Batch.**  The run stops at the first error by default, as today:
  its input is files the user can fix and run again, unlike the
  service's append-only log, so a partial result should be asked for.
  With `--keep-going` it completes, reports the dropped outputs, and
  exits with a distinct status.

Rejecting the offending write at ingestion is a possible later mode; it
cannot replace dropping, since an error can come from a combination of
rows or from a view added after the data arrived.

### 4.  Whether `try` fires does not depend on the plan

A `+` fold over `int` accumulates in 128 bits and checks only the
result: at most 2^63 values of 64 bits sum below 2^127, so no order,
split, or parallel plan overflows midway.  A `+` fold over `real`
overflows exactly when its correctly rounded sum does, once issue #137
lands.  Binary operators evaluate in source order.

### 5.  `int` does not wrap

Wrap-around is total and makes `+` and `*` a ring, but it is silently
wrong: a wrapped sum of cents is a plausible negative number,
`a + 1 > a` fails, and `<`, `div`, and `mod` stop agreeing with the
arithmetic.
Spark moved away from it for that reason.  Decision 4 keeps the one
benefit, an order-independent sum, without it.

### 6.  Magnitude facts come later, as information

A bound on each numeric value (`|a + b| <= A + B`, `|a * b| <= A * B`,
with field ranges checked at ingestion) would let the checker prove
most arithmetic representable.  It is not needed for this design to be
sound, so it waits.  When it lands it gives `mensura check` a list of
the outputs that may be dropped, a warning on a `try` that cannot fire,
and a strict mode that requires every unproved expression to be inside
a `try`.

### 7.  The scalar modules

In ADR 0061, `sqrt`, `ln`, `div`, `mod`, and `date_in` are undefined
on some inputs and return `!`.  `exp`, `add_days`, and `add_months` are
only unrepresentable on some inputs and return their plain type.

## Consequences

- No ingested value can stall a view, and no failure is silent: it is
  either a `!` the program handles, a `try` the program wrote, or a
  dropped output that `health` and the batch report name.
- One new expression form, `try`, and no new marker.
- The materializer evaluates per output key and records drops; the
  batch runner gains `--keep-going`, with a report and an exit status.

## Alternatives considered

1. **The evaluation error alone** (today).  Unrecoverable, and it
   stalls a service.
2. **`!` on every operation that can overflow.**  Honest, but every
   computed column and condition needs a discharge.
3. **`!` plus mandatory magnitude facts** to discharge most of it.
   Sound and quiet, but a large proof effort on the critical path;
   decision 6 keeps it as an optional strictness.
4. **`try` alone, opt-in, with the error otherwise fatal.**  Forgetting
   `try` stalls the service; with decision 3 forgetting it costs one
   reported output instead.
5. **`NULL` on failure,** as in SQL.  Conflates absent and broken,
   which ADR 0056 separated.
6. **Dead-lettering input rows,** as in Beam and Flink.  Falsifies
   aggregates and completeness.
7. **A global mode.**  One program would mean two things.
8. **Wrap-around `int`** (decision 5).

## Open questions

1. How a degraded read is signalled on the wire (a header beside
   `Mensura-Position`, or a field), for `docs/toolkit/06-serving.md`.
2. Whether write rejection at ingestion is worth offering as a mode.
