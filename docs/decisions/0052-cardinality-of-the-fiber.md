# 0052: `#` counts the fiber

## Status

Proposed.  Amends `docs/decisions/0031-fold-and-scan-primitives.md`
decision 9 by narrowing the operand of `#`; the sugar equation and its
formal backing are unchanged.  Touches `mensura-types` (`expr_check`),
`06-expressions.md`, `09-typing-reference.md`, the examples, the book,
and the corpus.  No `formal/` work.

## Context

ADR 0031 admits `#b` and `#b.x`.  Projection is `map` (`b.x == map
(|r| r.x) b`), and `map` preserves the size of a multiset, so
`#b.x == #b` for every column `x`.  The column name adds nothing.

It also implies a meaning it does not have.  A reader from SQL takes
`#b.temperature` for `COUNT(temperature)`, which skips NULLs, and some
readers take it for a count of distinct values.  `#` counts rows,
missing values included, so both readings are wrong.  The corpus
already teaches the misreading: the examples write
`.n = #b.temperature` beside `bag.max b.temperature`, and the book's
mean divides by `#b.x`.

## Decision

### 1.  The operand of `#` is the fiber

`#e` is well typed only when `e` has the rows type (the `b` of a bag
lambda).  `#b.x` is rejected with a diagnostic stating that projection
keeps the number of rows, suggesting `#b`, and pointing to the
spelling below for counting present values.  The grammar is unchanged:
the operand still parses as a member access, so the checker can say
what went wrong instead of reporting a parse error.

### 2.  The sugar equation keeps its meaning

`#b == fold `+` (|_| 1) b` still defines `#`, now on a narrower domain.
`fold` over a projection stays legal, so nothing that could be counted
becomes inexpressible.

### 3.  Counting present values is a fold

The count that `#b.x` appears to promise is spelled out:

```
fold `+` (|r| if r.x is known then 1 else 0) b
```

Whether this deserves a library name (a `bag.known`, say) is left to a
later decision.

### 4.  Future bags widen by decision record

The fiber and its projections are the only bag-valued expressions today.
If a bag whose size can differ from its fiber's arrives (a filtered or
distinct bag), the ADR that adds it also decides whether `#` applies.

## Consequences

- Every `#b.x` in the examples, the book, and the docs becomes `#b`.
  The change is mechanical and the corpus is CI-gated.
- A reject case `cardinality_of_a_projection` joins the corpus.
