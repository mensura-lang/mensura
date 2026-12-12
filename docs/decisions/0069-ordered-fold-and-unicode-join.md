# 0069: `fold_by`, the ordered fold; `unicode.join`, text concatenation

## Status

Proposed.  Adds one primitive, `fold_by`, the many-to-one sibling of
`scan`, whose combiner is any function `T -> T -> T`; and one function,
`unicode.join`.  Builds on `0029-fold-and-scan.md` (Decision 2, the
closed combiner; Alternative 4 and Decision 10, folds over ordered
content), `0030-const-functions.md` (curried lambdas, substitution
typing), `0031-fold-and-scan-primitives.md` (the table, `scan`, the
intrinsic words), `0037-streaming-windows-and-closedness.md` (decisions
5 and 7), `0044-last-the-arrangement-relative-reduction.md`,
`0054-nfc-strings.md`, `0056-failure-marker.md`, and
`0061-scalar-modules.md` (Alternative 3, `++`).  No grammar change, and
`text` stays unordered.  `fold`, `scan`, and `prescan` are unchanged.
Would touch `expr_check` (a `Builtin::FoldBy` beside `Scan` and
`Prescan`, and a combiner slot that takes a function for it), the
resolver's ambient builtins, the lowering (a function value in the
combiner slot), `eval/fold.rs` (beside `eval_scan`),
`crates/mensura-types/stdlib/unicode.mensura` and its oracle,
`06-expressions.md`, `09-typing-reference.md` section 5.4, the book's
reference and `unicode` pages, and `formal/Mensura/Arranged.lean`.

## Context

A program cannot write one text that lists the values of a group: the
flagged order numbers as `"9, 10, 1041"`, or the sensors of a machine
by installation date.  SQL has `string_agg`, Python `", ".join(xs)`.

Two things are missing.

1. **Text concatenation.**  `format` joins a fixed number of texts, one
   per placeholder; ADR 0061 deferred a `++` operator until a second
   use.
2. **An ordered reduction to one value.**  Checked against the code:
   - `fold` takes a backticked operator from `COMBINERS`
     (`expr_check.rs`) and refuses the non-commutative rows, because it
     reduces an unordered bag and `Multiset.fold` needs commutativity
     and associativity (`formal/Mensura/Arranged.lean`, module note).
   - `scan` and `prescan` (`type_scan`, `eval_scan` in `eval/fold.rs`)
     admit every row but give one value per row.
   - `last p` (`op_last` in `pipe_check/windows.rs`) is a pipeline
     stage that keeps a whole row.
   - So no expression reduces a group in order to one value.  Joining
     today would take a running scan, then a `last` stage, and the
     window-shaped `map_bags` between them drops the tie fact.

The order cannot come from the text: `text` is unordered (ADR 0014),
and any order on it, code point order included, is a collation decision
the language does not make.  It comes from the data, through the
machinery that already orders a bag: an order key, tie-free by a
grading or by `assume { arranged }`.  That is the honest cost of a
join: **a list has no answer unless the data has an order.**

Once the order is given, the closed table has no job left.  It exists
because `fold` must give the same answer in every order, a law no
lambda can be checked for (ADR 0029 Decision 2).  A left fold over one
fixed list is one value whatever the combiner, and `scanFiber_splitSafe`
already holds for every combiner, with no law.

## Decision

### 1.  `fold_by`, the ordered fold

```
fold_by : (T -> T -> T) -> (row -> T) -> (row -> key) -> rows -> T
```

`fold_by op f key b` arranges the fiber `b` by `key`, maps each row
with `f`, and folds left to right: the first value in key order starts
the fold, and each later value `x` turns the accumulator `acc` into
`op acc x`.  Its arguments are `scan`'s, in `scan`'s order, and its
result is the last entry of the corresponding scan where both apply.

It joins the intrinsic words beside `fold`, `scan`, and `prescan`, as a
builtin: no expression takes a scan's last entry, so it is not
definable from them.

**The name.**  `fold_by` keeps the `fold` family name and adds a suffix
for the extra argument, as `count_if` names its predicate; it reads as
"fold, by this order", ADR 0029's phrasing before ADR 0031 made the
order an argument.  `ordered_fold` reads as a property; `foldl` names
the evaluation direction, not the key the program must give; `reduce`
suggests a commutative reduction in most libraries.

### 2.  The combiner is any function `T -> T -> T`

The combiner slot of `fold_by` takes:

- a **function value** of two curried arguments: a lambda
  `|acc| |x| e`, a const binding, or a partial application such as
  `unicode.join ", "`;
- a **backticked operator** from the table, as before, with its domain
  rules (`` `*` `` stays dimensionless).  Every row is admitted, the
  tacks included.

A combiner is curried, because a lambda's parameter list is tupled
(ADR 0030 decision 2): `|acc, x| e` takes one pair and is rejected with
a hint to write `|acc| |x| e`.  It is typed by substitution, as every
const function is: applied to `T` and then `T`, where `T` is `f`'s
result type, its body must have type `T` exactly, dimension included.
So `|acc| |x| acc * x` over a length is rejected, as the table rejects
dimensioned `` `*` ``.

There is **no seed**: the accumulator has the element's type.  A fold
into another type (`A -> T -> A` with a starting value) is out of scope
(Open questions).

A non-commutative example, exponential smoothing of readings in time
order:

```mensura
map_bags |_, b| (
  .smoothed = fold_by (|acc| |x| 0.8 * acc + 0.2 * x)
                      (|r| r.temperature) (|r| r.taken_at) b)
```

### 3.  `unicode.join`, a function

```
unicode.join : text -> text -> text -> text
unicode.join s a b  =  a, then s, then b, renormalized to NFC
```

It is an ordinary `unicode` function, a toolchain primitive like
`lower`.  `unicode.join ", "` is a function `text -> text -> text`, so
it serves directly as a combiner, and `unicode.join "" a b` joins two
texts in any expression.  The join of a group is one step:

```mensura
// The flagged order numbers in ascending order: "9, 10, 1041".
view flagged_orders {
  orders
    |> flat_map |_, r| if r.flagged then r else ()
    |> demote order_id
    |> assume { complete }
    |> map_bags |_, b| (
         .ids = fold_by (unicode.join ", ")
                        (|r| format "{}" r.order_id) (|r| r.order_id) b)
}
```

The key is the integer id, demoted out of the key, so its grading
discharges the tie demand with no claim; `format` writes each id after
the order is fixed, so `9` precedes `10` and no text is compared.
`(|r| desc r.order_id)` lists them descending.  The equivalent two-step
form, a running scan and then `last order_id`, is not the spelling.

### 4.  Ties, completeness, values, the empty group

- **Ties.**  The key obeys `scan`'s rules unchanged
  (`require_orderable_key`, `require_tie_free_key`): orderable, total,
  per-component `desc`, tie-free by a grading or `assume { arranged }`.
  With no second stage, the fact a `demote` provides reaches the fold.
- **Completeness.**  Demanded for every combiner, as every reducer
  demands it (ADR 0023): the one value speaks for the whole group, and
  what a lambda would make of absent rows cannot be classified.  The
  tacks included: the last of some of the rows is not the last row,
  which is why `last` demands it too.
- **Missing and failed values.**  `f`'s values and the key must be
  total, as for every fold and scan (ADR 0056 decision 5, ADR 0039
  decision 3): nothing is skipped silently, and the program filters
  upstream or writes a value with `??` in the mapper.  Inside the
  combiner the markers lift by the existing rules, and the body must
  discharge them (`??`, `!!`), since its type must be `T`.
  Unrepresentable results follow ADR 0060, as in any expression.
- **The empty group** has no result: no identity is required.  A fiber
  is never empty (ADR 0038 decision 1), so the result is total inside
  `map_bags`.  A column `dense` fills is optional for any combiner;
  ADR 0038 decision 2's identity fill covers a single `fold` and is not
  extended here.
- A one-value group is `f` of that row; the combiner is not called.

### 5.  `scan` and `prescan`: same rule, extended later

`scan` and `prescan` are law-free in the same way, but they keep the
backticked table in this ADR.  Their typing reads two columns off the
table that a function does not supply: the identity, which decides
whether `prescan`'s first entry is optional, and the completeness
demand, which ADR 0037 decision 5 sets per row (the tacks demand
nothing).  Extending them means choosing those defaults for a function
(no identity; demand completeness), which also changes what the
`series` bindings could be.  No use needs it now, so it is left to a
later ADR, under the same rule.  `fold`'s table restriction does not
change: an unordered fold needs the laws.

### 6.  `first` and `last`

`` fold_by `<:` f key b `` is the value at the first row of the
arrangement, `` fold_by `:>` f key b `` the value at the last: the
aggregate counterparts of `series.first_value` and `series.last_value`,
which a library could bind.  The `last` stage is not redefined: it
keeps the whole row, and a combiner folds one value, so it stays a
builtin for the reason ADR 0037 decision 7 gives.  Its behaviour and
diagnostics do not change, and no first/last value bindings are added
here.

### 7.  Formal backing

`fold_by` is a new primitive, so its checker rules wait on `formal/`
(ADR 0021).  In `formal/Mensura/Arranged.lean` today:

- `IsArrangement`, `exists_isArrangement`, and `IsArrangement.unique`:
  a tie-free key arranges a fiber uniquely;
- `scanFiber` and `scanFiber_splitSafe`, for an arbitrary
  `op : α → α → α` with no typeclass: a strict `fiberMap` is split
  safe;
- `scanl_getLast_eq_foldBag(Opt)`, coherence with `fold` at
  commutative, associative combiners.

To land with the implementation, every statement for an arbitrary
`op : α → α → α`, **no law assumed**:

1. `foldByFiber key op f out`: arrange, map, fold in the `Option`
   completion (`optionLift op`, seed `none`), one row per present
   fiber.
2. `foldByFiber_splitSafe`, by `fiberMap_splitSafe` from strictness:
   split safe, hence split invariant, and not a union homomorphism, the
   standing of every reducer.
3. Determinism: under `KeyInjOn`, the same result for every
   arrangement, from `IsArrangement.unique`.
4. Coherence: the last entry of the scan over the same arrangement
   (`List.getLast_scanl`); and `foldBagOpt` when `op` is commutative and
   associative, with no injectivity.
5. Presence: a present fiber yields `some`, so the surface type is
   total, and `foldByFiber_exhaustive`.

The model's `op` is a function, which a combiner is: a lambda is pure
(no state, clock, or locale; ADR 0061 decision 6) and total at type
`T` by decision 4.

## Consequences

- One intrinsic and one `unicode` function.  No grammar change, no text
  order, no change to `fold`, `scan`, or `prescan`.
- A join, like any `fold_by`, carries a reducer's two obligations,
  completeness and a tie-free order; data with no order cannot be
  joined, by design.
- **Evaluation is sequential.**  An arbitrary function's associativity
  is unknown, so the runtime folds the arranged list left to right.  A
  table operator, or a function known associative (`unicode.join`,
  under the NFC assumption of Open questions), could later be split
  into shards folded in parallel and recombined, or maintained
  incrementally; that is a possibility, not a promise.
- Concatenation exists only as `unicode.join`.  ADR 0061's `++` stays
  deferred: the second use it waited for is served by a function, so no
  operator is needed.  `unicode`'s module note ("no concatenation
  here") is replaced by `join`'s entry.
- The lowering must pass a function value in the combiner slot to the
  runtime as a lambda, eta-expanding a partial application
  (`unicode.join ", "` to `|a| |b| __join ", " a b`), as mappers are
  passed today.
- Rejection rows: a tupled combiner; a combiner whose body is not `T`
  (a different dimension, a `?` or `!` left undischarged); a `text`
  key; a key with no tie discharge; `fold_by` without completeness; a
  function combiner under `fold` or `scan`.  Accepted programs: the
  join above and the smoothing.  The book documents `fold_by` beside
  `fold` and `scan`, and `join` on the `unicode` page.
- There is no round trip with `parse`: it reads a scalar or a record,
  never a bag, and a joined text is not uniquely divisible when the
  separator occurs in an element.  The mapper reads a row, so
  `format`'s named form (ADR 0057 step 2) applies when it lands.

## Alternatives considered

1. **Sort the texts by code point.**  Rejected: it orders `text`.
2. **A `bag.join` primitive** sorting by the element's own order.
   Rejected: the order would come from the values, not the data's key.
3. **A combiner family made by `unicode`**, accepted in the combiner
   slot as a special value.  Rejected: once the slot takes functions,
   `unicode.join` needs no machinery of its own.
4. **`fold_by` over the table only.**  Rejected: the table encodes laws
   only an unordered fold needs.
5. **`scan` then `last`.**  Rejected as the spelling: two stages, and
   the tie fact is lost between them.  It remains valid.
6. **A `++` operator.**  Still deferred (ADR 0061): `unicode.join`
   covers both uses without a grammar change.
7. **Skip missing values**, as `string_agg` does.  Rejected: absence is
   never dropped silently.

## Open questions

1. **A seeded fold** into another type, `A -> T -> A` with a starting
   value, for accumulators that are not elements (a count with a
   running text, a state machine).  It needs a seed, which the table
   refused for `fold`; under an order the refusal's reason (the seed is
   unsound where the bag splits) needs restating.
2. **First and last value bindings** (decision 6): whether `bag` or
   `series` exports them, and under what names.
3. **`dense` fill at identity rows**: whether `fold_by` at `` `+` ``
   should fill an empty window with `0`, as `fold` does.
4. **The NFC assumption** in `formal/` for `unicode.join`'s
   associativity: that NFC of a concatenation depends only on its
   parts' canonical equivalence classes.
