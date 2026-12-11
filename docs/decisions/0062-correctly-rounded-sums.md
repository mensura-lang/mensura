# 0062: `real` is accurate up to rounding; sums are correctly rounded

## Status

Accepted and implemented.  Issue #137.  Completes ADR 0060 decision 4
for `real`.  Builds on ADR 0031 (the closed combiner table) and
ADR 0056 decision 7 (the sign facts of a `+` fold).  Touches
`06-expressions.md`, `09-typing-reference.md`, the evaluator, and
`formal/Mensura/Expr/Sign.lean`.

## Context

A `real` is always finite, but how exact a result is was unstated.
Float `+` is not associative: the bits of a sum depend on the order of
its values, so a sum over a bag (which has no order) or over a split
(computed per shard) had no defined value, and split-invariance of a
`real` aggregate held only "approximately", with nothing saying how.
Retracting a value by subtraction did not undo its addition either,
which incremental maintenance needs.

## Decision

### 1.  `real` is accurate up to rounding

Each `real` operation rounds its exact result to the nearest `real`,
ties to even, as IEEE 754 does; `exp` and `ln` are the exception named
by ADR 0061 decision 6.  The language does not promise more: an
expression's bits are fixed by its operations in source order, not by
the algebra of the reals.

### 2.  A `+` fold over `real` is correctly rounded

A `fold` or `scan` at `` `+` `` over `real` (or a quantity) sums its
values exactly and rounds once.  The result is a function of the bag,
the same under any order, split, or parallel plan, and a retraction is
exact on the accumulator.  A scan rounds each prefix once.  The sum is
unrepresentable (ADR 0060) exactly when the rounded sum is beyond the
`real` range, never because an intermediate was.  `bag.sum`,
`series.cumsum`, and every `stats` binding inherit this, since all are
written with `fold` or `scan` at `` `+` ``.

The combiner table is closed (ADR 0031 decision 6), so this covers
every sum a program can write: there is no user combiner whose order
would need keeping.

### 3.  No lower-precision `real`

Rounding to a coarser grid does not restore associativity, no fixed
number of digits survives cancellation, and equality within a tolerance
is not transitive.  Closeness is a predicate (`math.close_abs`,
`math.close_rel`, ADR 0061), never an equality.

## Consequences

- A `real` aggregate is split-invariant exactly, not up to rounding: the
  exact sums of the shards add exactly, and the union is rounded once
  (`exactSum_add` in `Sign.lean`).
- The sign facts survive: an exact sum of non-negatives rounds to a
  non-negative value, and of positive values to a positive one
  (`exactSum_nonneg`, `exactSum_pos`).
- A sum costs a fixed accumulator of a few hundred bytes (a
  Kulisch-style long integer in units of the least subnormal), and
  rounding it is linear in that size.

## Alternatives considered

1. **Compensated summation** (Kahan, Neumaier).  Rejected: more accurate
   but still order-dependent, so it does not give a sum a value.
2. **Binned summation** (ReproBLAS).  Reproducible but not correctly
   rounded; the exact accumulator is both, and simpler to state.
3. **Shewchuk's partials** (Python's `math.fsum`).  Correctly rounded,
   but an intermediate can overflow where the sum does not, which would
   make an unrepresentable result depend on the order.

## Open questions

1. An exact decimal type (a scaled integer: associative, equatable,
   key-eligible) for money and counts of fixed precision, when a consumer
   needs one.
