# 0059: A state test narrows the branch it guards

## Status

Accepted.  Lifts ADR 0039's deferred alternative 4 and ADR 0056's
alternative 5.  Touches `06-expressions.md`, `09-typing-reference.md`,
`expr_check` (`type_if`), the row-level `if` of a `flat_map` body
(`pipe_check/rows.rs`), and the book page "Missing and invalid values".
The runtime and storage are unchanged.  `formal/` gains the two facts of
decision 5.  Issue #146.

Amended by `0077-guards-discharge-failure.md`: comparisons carry sign
facts, `T(a or b)` and `F(a and b)` keep the facts both sides share, and
`(c) ?? false` and its mirrors carry facts (reversing decision 2's last
paragraph and alternative 1).

## Context

A state test never changes the type of the value it tests today:

```mensura
if r.previous is missing then 0.0 else r.temp - r.previous   // real?
```

The `else` branch runs only where `r.previous` is present, yet it is
typed as if it might not be, so the result needs a `??` the data cannot
reach.  At the table level the cost is a column: a `flat_map` that drops
every row whose `previous` is missing still outputs `previous` as
optional, and every reader downstream discharges an absence that cannot
occur.

ADR 0039 deferred narrowing because no consumer needed it and because it
looked like a large typing feature.  Two things have changed.  The
failure marker (ADR 0056) made the tests a pair, so the gap shows twice.
And the feature is small here: values are immutable and an `if`
evaluates only the branch it takes, so a fact the condition establishes
cannot be invalidated inside the branch.  There is no assignment to
track and no aliasing.

## Decision

### 1.  What narrows

A **path**: a name or a field path through records, at any depth
(`x`, `r.previous`, `k.id`, `r.course.name`).  A computed expression does
not narrow, since nothing names it; view expressions have no value-level
`let`.

### 2.  Which conditions carry facts

A fact is a path with a marker removed.  A condition `c` carries two
sets of facts, those that hold where it is true, `T(c)`, and those that
hold where it is false, `F(c)`:

| `c`              | `T(c)`              | `F(c)`              |
|------------------|---------------------|---------------------|
| `p is missing`   | none                | `p` has no `?`      |
| `p is invalid`   | none                | `p` has no `!`      |
| `not a`          | `F(a)`              | `T(a)`              |
| `a and b`        | `T(a)` and `T(b)`   | none                |
| `a or b`         | none                | `F(a)` and `F(b)`   |
| `(a)`            | `T(a)`              | `F(a)`              |
| anything else    | none                | none                |

So `not (x is missing) and not (y is missing)` narrows both in the
`then` branch, and `x is missing or y is missing` narrows both in the
`else` branch.  `and` and `or` are strict (ADR 0039), so `b` is typed
without `a`'s facts.

`(a > b) ?? false` carries nothing, although it is true only where both
operands are present.  The policy a `??` encodes stays where the author
wrote it; the narrowing form of the same filter is an explicit first
branch, `if p is missing then () else ...`.

### 3.  Where facts apply

In `if c then a else b`, `a` is typed under `T(c)` and `b` under `F(c)`.
A narrowed path has its type with the marker removed: `real?` becomes
`real`, `real?!` tested by `is missing` becomes `real!`.  The rule holds
in every `if`, in a value expression and in the row-level `if` of a
`flat_map` body alike.

### 4.  Facts reach the table

A `flat_map` body forwards the row `r` with its fields at their narrowed
types, so the output column is total:

```mensura
|> flat_map |_, r| if r.previous is missing then () else r
```

outputs `previous` as a total column.  Nothing else about the table
changes: the body may drop rows, so the existing size bounds of the
row-level `if` already account for completeness.

### 5.  Formal backing

Two facts, in `formal/Mensura/Expr/Missing.lean`:

- **The expression rule** (`narrowIf_eq`).  For `x : Option α`, the
  branch taken where `x` is present receives its value; typing it with
  `x : α` is the dependent elimination of `Option`.
- **The filter rule** (`filter_isSome_present`).  A multiset of rows
  filtered on "column `c` is present" has `c` present in every row it
  keeps.

The checker relies on nothing else: the column optionality of a
`flat_map` output is computed from the row it forwards, so the table
level needs no new propagation rule beyond the second fact.

## Consequences

- The examples drop a discharge the data could never reach: `warming`
  in `docs/examples/fleet-monitoring.mensura` becomes an explicit first
  branch and outputs `previous` as total.
- "The mean of the scores that exist" is a drop of the missing rows
  before the reduction, instead of a default that changes the statistic.
- `??` and `!!` remain the discharges for a default; narrowing is the
  discharge for a branch.  No existing program changes type except to
  lose a marker, which only widens what it is accepted by.

## Alternatives considered

1. **Narrowing through `??`.**  Rejected for now (decision 2): a rule
   about `??` inside conditions, for one idiom that has a clearer form.
2. **One-level paths only.**  Rejected: rows are already nested records
   in the checker, so a path at any depth costs nothing more.
3. **A value-level `let`** so a computed expression can be named and
   narrowed.  Out of scope; it is its own feature, with its own
   consumer.
