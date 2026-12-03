# 0052: `#` counts the fiber

## Status

Accepted.  Amends `docs/decisions/0031-fold-and-scan-primitives.md`
decision 9 by narrowing the operand of `#`, and decision 8 by adding
`bag.count_known` to the `bag` module; the sugar equation and its formal
backing are unchanged.  Touches `mensura-types` (`expr_check`, the
`bag` module), `06-expressions.md`, `09-typing-reference.md`,
`12-modules-and-imports.md`, the examples, the book, and the corpus.
No `formal/` work.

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
keeps the number of rows and suggesting `#b`.  When `x` is optional it
also points to `bag.count_known b.x` (decision 3) for counting present
values, with "after `import bag`" when the module is not imported; over
a total column that count equals `#b`, so it is not offered.  The
grammar is unchanged: the operand still parses as a member access, so
the checker can say what went wrong instead of reporting a parse error.

### 2.  The sugar equation keeps its meaning

`#b == fold `+` (|_| 1) b` still defines `#`, now on a narrower domain.
`fold` over a projection stays legal, so nothing that could be counted
becomes inexpressible.

### 3.  Counting present values is `bag.count_known`

The count that `#b.x` appears to promise is a fold:

```
fold `+` (|r| if r.x is known then 1 else 0) b
```

The `bag` module names it, as a const binding beside `bag.sum`:

```
let count_known { fold `+` (|v| if v is known then 1 else 0) }
```

so `bag.count_known b.x` is the number of rows of the fiber whose `x` is
present.  It is a library definition, not a new primitive: a fold at
`+` over a total mapper, inside ADR 0031's Stage 1 backing, so it needs
no `formal/` work.  Being a fold at `+`, it carries the reducer's
completeness obligation like every other reduction, and `dense` fills it
with `0` from the identity of `+`, which is true of an empty window.

It applies to any projected bag.  Over a total column it equals `#b`;
that is not rejected, since the answer is right.

The name says what is counted, because every shorter one admits a
second reading.  `bag.count b.x` matches SQL's `COUNT(x)`, but over a
`bool` column `bag.count b.active` reads as "how many are active", the
pandas or spreadsheet reading, and returns the number of rows where
`active` is present, true or false: a plausible wrong number, the same
kind of error `#b.x` invited.  `bag.present` reads as a boolean.
`known` itself is reserved in expressions (`x is known`), so no `let`
can bind it; `count_known` is not, and it repeats the word the language
already uses for presence.  Counting the true values is a different
fold, `fold `+` (|v| if v then 1 else 0) b.active`.

The language has two counts as a result, `#b` for rows and
`bag.count_known b.x` for present values; they differ only over an
optional column, and the `#b.x` diagnostic names both.  ADR 0031
decision 8 freed the bare name `count` for user bindings, and it stays
free.

### 4.  Future bags widen by decision record

The fiber and its projections are the only bag-valued expressions today.
If a bag whose size can differ from its fiber's arrives (a filtered or
distinct bag), the ADR that adds it also decides whether `#` applies.

## Consequences

- Every `#b.x` in the examples, the book, and the docs becomes `#b`.
  The change is mechanical and the corpus is CI-gated.
- A reject case `cardinality_of_a_projection` joins the corpus.
- `bag.count_known` joins the `bag` module, its oracle test, the module and
  typing docs, and an accept case `bag_count_known_counts_present_values`.
- Implementing decision 3 found that `dense` never filled a `bag` binding
  from its identity: the checker's recognizer for a single fold saw
  `fold` written out but not a module binding, which reaches it as a
  closure, so `bag.sum` was typed optional under `dense`, while the
  runtime's twin recognizer, which runs after the binding is
  beta-reduced, already saw the fold.  The checker now looks through the
  closure, so
  `bag.sum` and `bag.count_known` fill with `0` as ADR 0038 decision 2
  says they should.
