# 0069: `fold_by`, the ordered fold; `unicode.join`, a text combiner

## Status

Proposed.  Adds one primitive, `fold_by`, the many-to-one sibling of
`scan`, and one combiner family, `unicode.join sep`, supplied by the
`unicode` module.  Builds on `0029-fold-and-scan.md` (Alternative 4 and
Decision 10: concatenation and `first`/`last` are folds over ordered
content), `0031-fold-and-scan-primitives.md` (the closed table, `scan`,
the intrinsic words), `0037-streaming-windows-and-closedness.md`
(decision 5, the completeness demand per combiner; decision 7, `last`),
`0044-last-the-arrangement-relative-reduction.md`,
`0054-nfc-strings.md`, `0056-failure-marker.md`, and
`0061-scalar-modules.md` (Alternative 3, `++`).  No grammar change, and
`text` stays unordered.  Would touch `expr_check` (a `Builtin::FoldBy`
beside `Scan` and `Prescan`, the combiner slot, the table's admission
and demand columns), the resolver's ambient builtins, `eval/fold.rs`
(beside `eval_scan`), `crates/mensura-types/stdlib/unicode.mensura` and
its oracle, `06-expressions.md`, `09-typing-reference.md` section 5.4,
the book's reference and `unicode` pages, and `formal/Mensura/Arranged.lean`.

## Context

A program cannot write one text that lists the values of a group: the
flagged order numbers as `"9, 10, 1041"`, or the sensors of a machine
by installation date.  SQL has `string_agg`, Python `", ".join(xs)`.

Two things are missing.

1. **A text operation over many values.**  `format` joins a fixed
   number of texts; ADR 0061 rejected a `++` operator.
2. **An ordered reduction to one value.**  Checked against the code:
   - `fold` admits the commutative combiners only; a tack under `fold`
     is an error, because `Multiset.fold` does not typecheck without
     commutativity (`formal/Mensura/Arranged.lean`, module note).
   - `scan` and `prescan` (`type_scan` in `expr_check.rs`, `eval_scan`
     in `eval/fold.rs`) admit every row, but give one value per row.
   - `last p` (`op_last` in `pipe_check/windows.rs`, `eval_last` in
     `eval/windows.rs`) is a pipeline stage that keeps a whole row.
   - So no expression folds a non-commutative combiner over a bag in
     order.  Joining a group today would take a running scan and then a
     `last` stage, and the window-shaped `map_bags` between them drops
     the tie fact, forcing an `assume { arranged }` the data did not
     need.

The order cannot come from the text: `text` is unordered (ADR 0014),
and any order on it, code point order included, is a collation decision
the language does not make.  It comes from the data, through the
machinery that already orders a bag: an order key, tie-free by a
grading or by `assume { arranged }`.  That is the honest cost of a
join: **a list has no answer unless the data has an order.**

## Decision

### 1.  `fold_by`, the ordered fold

```
fold_by : combiner -> (row -> value) -> (row -> key) -> rows -> value
```

`fold_by op f key b` arranges the fiber `b` by `key`, maps each row
with `f`, and folds the values left to right with `op`.  Its arguments
are `scan`'s, in `scan`'s order, and its result is the last entry of
the corresponding scan:

```
fold_by op f key b  ==  the last entry of  scan op f key b
```

It joins the intrinsic words beside `fold`, `scan`, and `prescan`, as a
builtin, because it is not definable from them: a scan is window
shaped, and no expression takes its last entry.

- **Combiners.**  Every row of the closed table, the tacks and
  `unicode.join` included.  Determinism needs a total order, not a law
  (decision 3).  At a commutative row it equals `fold` (the coherence
  theorem below), so `fold` remains the spelling there.
- **The key** obeys `scan`'s rules unchanged (`require_orderable_key`,
  `require_tie_free_key`): an orderable, total value, per-component
  `desc` allowed, tie-free by a grading or by `assume { arranged }`.
- **The result** is one value per group, so a `map_bags` body using it
  is aggregate shaped and yields `singletons`, as with `fold`.

**The name.**  `fold_by` keeps the `fold` family name and adds a suffix
for the extra argument, as `count_if` names its predicate; it reads as
"fold, by this order", ADR 0029's original phrasing before ADR 0031
made the order an argument.  `ordered_fold` reads as a property rather
than an operation; `foldl` names the direction of evaluation, not the
order key the program must give; `reduce` suggests a commutative
reduction in most libraries.

### 2.  `unicode.join sep`, a text combiner

```
unicode.join : text -> combiner(text)
a (join s) b  =  a, then s, then b, renormalized to NFC
```

For every separator `s` this is associative and not commutative, with
no identity (`""` joined to `b` gives `s` then `b`), the algebra of the
tacks.  It joins the table as a family:

| combiner | domain | algebra | identity | admitted under |
| --- | --- | --- | --- | --- |
| `unicode.join s` | `text` | semigroup | none | `fold_by`, `scan`, `prescan` |

The table stays closed: only a bundled module makes a combiner, from a
reserved `__join` primitive, and the family extends by ADR.  A program
can name, pass, or bind it (`let csv = unicode.join ","`), not define
one.  The combiner slot of `fold_by`, `scan`, and `prescan` accepts this
combiner-typed expression beside a backticked operator; the parser
already reads an expression there, so only the checker's slot rule
widens.  `fold` rejects it as it rejects the tacks, naming the reason.
A backtick still quotes only an operator; `join` is not one.

The join of a group is now one step:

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
form, a `scan` at the same combiner and then `last order_id`, stays
valid and is not the recommended spelling.

### 3.  Ties, completeness, and the empty group

- **Ties.**  Demanded at the key exactly as for `scan`; with no second
  stage, the fact a `demote` provides reaches the fold directly.
- **Completeness.**  Demanded for every combiner, as every reducer
  demands it (ADR 0023): the one value speaks for the whole group, so
  a partial bag gives a silently wrong value, the keep combiners
  included (the last of some of the rows is not the last row, which is
  why `last` demands it).  This differs from `scan`, whose keep rows
  demand nothing (ADR 0037 decision 5); a `scan` at `unicode.join`
  demands it, since a running list quantifies over absent rows.
- **Missing and failed values.**  `f`'s value and the key must be
  total, as for every fold and scan (ADR 0056 decision 5, ADR 0039
  decision 3); nothing is skipped silently.  The program filters
  upstream, or writes a value with `??` in the mapper.  The separator
  is a total `text`, usually a literal.
- **The empty group.**  No identity is required, so an empty group has
  no result.  A fiber is never empty (ADR 0038 decision 1), so the
  result is total inside `map_bags`.  A column `dense` fills is
  optional, whatever the combiner: ADR 0038 decision 2's identity fill
  covers a single `fold` application, and this ADR does not extend it.
  No `""` is fabricated.

### 4.  `first` and `last`

At the keep combiners `fold_by` gives the first and last *value* of a
group: `` fold_by `<:` f key b `` is the value at the first row of the
arrangement, `` fold_by `:>` f key b `` the value at the last.  These are
the aggregate counterparts of `series.first_value` and
`series.last_value`, and a library could bind them.

The `last` stage is not redefined.  It keeps the whole row, and a
combiner folds one value, so `last` stays a builtin for the reason ADR
0037 decision 7 gives (no value tuples).  Its behaviour and diagnostics
do not change in this ADR, and no `first`/`last` value bindings are
added (Open questions).

### 5.  Formal backing

`fold_by` is a new primitive, so its checker rules wait on `formal/`
(ADR 0021).  What exists in `formal/Mensura/Arranged.lean`:

- `IsArrangement`, `exists_isArrangement`, and `IsArrangement.unique`:
  a tie-free key arranges a fiber uniquely;
- `scanFiber` and `scanFiber_splitSafe`, which hold for **every**
  combiner, with no law: a strict `fiberMap` is split safe;
- the coherence theorems `scanl_getLast_eq_foldBag` and
  `scanl_getLast_eq_foldBagOpt`, for commutative rows only.

What must land with the implementation, in the same file:

1. `foldByFiber key op f out`, the fiber action: arrange, map, fold in
   the `Option` completion (`optionLift op`, seed `none`), and write
   one row per present fiber.
2. `foldByFiber_splitSafe`, by `fiberMap_splitSafe` from strictness:
   the result is split safe, hence split invariant, and not a union
   homomorphism, the standing of every reducer.
3. Determinism: under `KeyInjOn`, the result is the same for every
   arrangement, from `IsArrangement.unique`.  No law on `op` is used.
4. Coherence with `scan`: the result is the last entry of `scanFiber`
   over the same arrangement (`List.getLast_scanl`), and with `fold`:
   at a commutative row it is `foldBagOpt`, needing no injectivity.
5. Presence: a present fiber yields `some`, so the surface type is
   total (`foldBagOpt_isSome_of_ne_zero`'s analogue), and
   `foldByFiber_exhaustive`.

**Associativity is not needed for determinism** under a total order:
a left fold over one list is one value.  It buys evaluation strategy:
splitting the arranged list into shards folded in parallel and
recombined, and incremental maintenance when rows arrive in order.
Every row of the table is associative; for `unicode.join` that is
`String.append_assoc` plus an assumption that NFC of a concatenation
depends only on its parts' canonical equivalence classes, which
`formal/` must state, since it does not model Unicode.  Until that
lemma lands, the runtime folds sequentially.

### 6.  No `++`, no grammar change

ADR 0061's decision stands: there is no binary text operator.  `format`
concatenates a fixed number of texts, `unicode.join` a group's, as a
combiner only.  `unicode`'s module note ("no concatenation here")
narrows to "no binary concatenation".

### 7.  `format` and `parse`

The mapper reads a row, so `format`'s named form (ADR 0057 step 2)
applies when it lands: `(|r| format "{.code}@{.qty}" r)` lists two
columns per element.  There is no round trip: `parse` reads a scalar
or a record, never a bag, and a joined text is not uniquely divisible
when the separator occurs in an element.

## Consequences

- One intrinsic, one combiner family, a widened combiner slot.  No
  grammar change, no text order.
- A join carries a reducer's two obligations, completeness and a
  tie-free order; data with no order cannot be joined, by design.
- The table gains a `fold_by` admission column (every row) and a
  completeness demand that depends on the primitive as well as the row:
  `fold_by` always, `scan` per row, with `unicode.join` demanding.
- Rejection rows: `unicode.join` under `fold`; a non-`text` mapper for
  it; an optional or failed value or key; a `text` key; a key with no
  tie discharge; `fold_by` without completeness; a non-text
  separator.  An accepted program joins order ids ascending.  The book
  documents `fold_by` beside `fold` and `scan`, and `join` on the
  `unicode` page.

## Alternatives considered

1. **Sort the texts by code point.**  Rejected: it orders `text`, a
   collation decision the language does not make.
2. **A `bag.join` primitive** sorting by the element's own order.
   Rejected: the order would come from the values, not the data's key.
3. **`scan` then `last`, with no new primitive.**  Rejected as the
   spelling: two stages, a window-shaped intermediate, and a tie fact
   lost between them.  It remains valid and equal.
4. **A plain concatenation row** with the separator in the mapper.
   Rejected: a leading separator, and no slicing to remove it.
5. **A backticked `` `++` ``.**  Rejected: a backtick quotes an
   operator, there is no `++` operator, and a token cannot carry the
   separator.
6. **Admit non-commutative combiners under `fold` when a key is
   given**, as an optional argument.  Rejected: arguments are
   positional and curried, so `fold`'s arity would depend on the
   combiner.
7. **Skip missing values**, as `string_agg` does.  Rejected: absence is
   never dropped silently.

## Open questions

1. **`first` and `last` value bindings** (decision 4): whether a library
   (`bag` or `series`) should export the aggregate first and last value,
   and under what names beside `series.first_value`/`last_value`.
2. **`dense` fill at identity rows**: whether a `fold_by` at `+` should
   fill an empty window with `0`, as `fold` does.
3. **The NFC assumption** for `unicode.join`'s associativity in
   `formal/` (decision 5).
4. **Ties at commutative rows**: `fold_by` demands a tie-free key even
   where the result cannot observe ties (coherence with `fold`).
   Relaxing it is sound but pointless while `fold` exists; kept strict
   for one rule.
