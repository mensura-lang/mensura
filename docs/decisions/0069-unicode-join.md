# 0069: `unicode.join`, a combiner that joins texts in the data's order

## Status

Proposed.  Adds one combiner to the closed table, supplied by the
`unicode` module, and lets the combiner argument of `scan` and `prescan`
take it.  Builds on `0029-fold-and-scan.md` (Alternative 4 and Decision
10: concatenation is a fold over ordered content, reached by a table
row), `0031-fold-and-scan-primitives.md` (the closed table, `scan`),
`0037-streaming-windows-and-closedness.md` (decision 5, the completeness
demand per combiner; decision 7, `last`),
`0044-last-the-arrangement-relative-reduction.md`,
`0054-nfc-strings.md`, `0056-failure-marker.md`, and
`0061-scalar-modules.md` (Alternative 3, `++`).  No grammar change, no
new primitive operation, no change to `text`'s domain: `text` stays
unordered.  Would touch `crates/mensura-types/stdlib/unicode.mensura`
and its oracle, `expr_check` (the combiner slot and the table), the
evaluator, `06-expressions.md`, `09-typing-reference.md` section 5.4,
the book's `unicode` page, and one lemma in `formal/`.

## Context

A program cannot write one text that lists the values of a group: the
flagged order numbers as `"1041, 1043, 1050"`, or the sensors of a
machine.  SQL has `string_agg`, Python `", ".join(xs)`.  Mensura has no
concatenation over rows, for two reasons.

1. `format` joins a fixed number of texts, one per placeholder; a bag
   has a number known only at run time.  ADR 0061 rejected a `++`
   operator, since `format` covers the fixed case.
2. A bag has no order, and a joined text spells its elements in one.
   Concatenation is associative and not commutative, so `fold` cannot
   take it, and ADR 0029 placed it among the folds over ordered
   content.

The order cannot come from the text.  `text` is unordered (ADR 0014):
any order on it, code point order included, is a collation decision
the language does not make.  So the order comes from the data, through
the machinery that already orders a bag: an order key, tie-free by a
grading or by `assume { arranged }`.  This is the obligation `scan` and
`last` carry, and it is the honest cost of a join: **a list has no
answer unless the data has an order.**

What the existing machinery offers, checked against the code:

- `fold` admits the commutative rows only; a tack under `fold` is an
  error, because `Multiset.fold` does not typecheck without
  commutativity (`formal/Mensura/Arranged.lean`, module note).
- `scan` and `prescan` admit every row, the associative-only tacks
  included, but are window shaped: one output per input row.
- `last p` is a builtin pipeline stage (ADR 0037 decision 7), not a
  combiner: it keeps the row whose point is last in the arrangement.
- So there is **no ordered many-to-one reduction in expressions**: no
  user-visible combiner is folded in order outside `scan`.  The one
  ordered reduction to a row is the `last` stage.
- The combiner argument is a backticked operator token, resolved
  against a fixed table of binary operators (`COMBINERS` in
  `expr_check.rs`); nothing else is accepted there.

## Decision

### 1.  `unicode.join sep` is a combiner

```
unicode.join : text -> combiner(text)
a (join s) b  =  a, then s, then b, renormalized to NFC
```

For every separator `s` this is associative and not commutative, with
no identity (`""` is not one: `""` joined to `b` is `s` then `b`), the
algebra of the tacks.  It joins the closed table as a family of rows:

| combiner | domain | algebra | identity | admitted under | demands completeness |
| --- | --- | --- | --- | --- | --- |
| `unicode.join s` | `text` | semigroup (not commutative) | none | `scan`, `prescan` | yes |

The table stays closed: only a bundled module can make a combiner, from
a reserved `__join` primitive, and the family extends by ADR.  A program
can name the combiner, pass it, or bind it (`let csv = unicode.join
","`), but not define one.

### 2.  The combiner slot takes a combiner value

The first argument of `scan` and `prescan` accepts a combiner-typed
expression besides a backticked operator: `scan (unicode.join ", ") ...`.
The parser already reads an ordinary expression there; only the
checker's slot rule widens, so there is no grammar change.  `fold`
rejects `unicode.join` exactly as it rejects the tacks, naming the
reason (no order).  ADR 0031's rule that a backtick always quotes an
operator stands: `join` is not backticked, because it is not an
operator.

### 3.  One text per group: a scan, then `last`

The running join is a scan, ordered by a key read from the data, and the
group's whole join is its last entry (`List.getLast_scanl`).  The `last`
stage keeps that row:

```mensura
// The flagged order numbers in ascending order, one text for all:
// "9, 10, 1041".  Ordered by the int, so 9 comes before 10.
view flagged_orders {
  orders
    |> flat_map |_, r| if r.flagged then r else ()
    |> demote order_id
    |> assume { complete }
    |> map_bags |_, b| (
         .ids = scan (unicode.join ", ")
                     (|r| format "{}" r.order_id) (|r| r.order_id) b,
         ...b)
    |> assume { arranged }
    |> last order_id
}
```

The key is the integer id, and `format` writes each id after the order
is fixed: no text is compared.  Descending is `desc` in both the scan's
key and `last`'s point.  Ordering by another column (the sensors of a
machine by installation date) is the same with that column as key and
point.

This is two stages where one would be wished, and the ADR says so
rather than adding a primitive: it is the existing `scan` and the
existing `last`, composed.

### 4.  Ties: the key's uniqueness, as for `scan` and `last`

The scan's key and `last`'s point must be tie-free in each fiber,
discharged as today: a grading (a column demoted out of the key carries
it), or `assume { arranged }`.  In the example, `order_id` came out of
the key, so the scan's key is tie-free by the grading; but a
window-shaped `map_bags` resets the gradings (`09-typing-reference.md`
section 6.3), so `last` needs the claim even though the fact held one
stage earlier.  That is a gap in
grading transport, not in this ADR (Open questions).

### 5.  Missing and failed values, the empty bag, `dense`

- The scan's value and key must be total, as for every fold and scan
  (ADR 0056 decision 5, ADR 0039 decision 3): a missing value is
  neither listed nor skipped silently.  The program filters upstream,
  or writes a value with `??` in the mapper.
- The separator is a total `text`, usually a literal; the combiner is a
  const value.
- A bag is never empty (ADR 0038 decision 1).  The join has no
  identity, so the empty case has no answer: `prescan`'s first entry
  is missing, exactly as for `lag`, and a `dense`-filled column built
  from it is optional, as for `bag.min` (ADR 0038 decision 2).  No
  `""` is fabricated.
- A bag of one value is that value's text, with no separator.

### 6.  Completeness: demanded, a third case of the per-row rule

ADR 0037 decision 5 sets the demand per combiner row: the fold-admitting
rows demand completeness, since each output folds a prefix and would be
silently wrong on a partial bag; the tacks demand nothing, since their
outputs speak of adjacency among present rows.  `join` is the first
scan-only row whose outputs quantify over absent rows: a running list is
wrong if a row is missing.  So it **demands** the fiber-completeness
fact, under the decision's own criterion ("does any output row's claim
quantify over absent rows"), and the table's demand column becomes its
own column rather than following admission under `fold`.  `last`
demands completeness too; one `assume { complete }` before the
`map_bags` serves both, as in the example.

### 7.  Split safety

- **The scan stage** is `scanFiber` at the join combiner.
  `scanFiber_splitSafe` (`formal/Mensura/Arranged.lean`) holds for every
  combiner, with no law: the arrangement is computed inside one fiber,
  which a split never tears.  Determinism, the output not depending on
  storage order, is `IsArrangement.unique` under the tie-free key, the
  same as for the tacks.
- **The `last` stage** is already accepted on `IsArrangement.unique`
  for its determinism; no Lean definition names it (ADR 0044).  This
  ADR adds nothing there and claims nothing more for it than `last`
  already has.
- The composition is split safe by `SplitSafe.comp`; the result is
  split safe, hence split invariant, and not a union homomorphism.

**What remains to prove** is one lemma: the join combiner is
associative.  It does not gate determinism or split safety above; it
gates the parallel scan (`scanl_append_decomp` needs no law, but
recombining shards does) and incremental maintenance.  Over plain
strings it is `String.append_assoc`.  With NFC renormalization it needs
that NFC of a concatenation depends only on the canonical equivalence
classes of its parts (Unicode canonical equivalence is a congruence for
concatenation), which the formal model must state as an assumption
about the pinned normalization, since `formal/` does not model Unicode.
Until it lands, the runtime evaluates the scan sequentially.

### 8.  No `++`, no grammar change

ADR 0061's decision stands: there is no binary text operator.  `format`
concatenates a fixed number of texts and `unicode.join` a bag's, as a
combiner only, never in expression position.  `unicode`'s module note
("no concatenation here") narrows to "no binary concatenation".

### 9.  `format` and `parse`

The scan's mapper reads a row, so the named form of `format` (ADR 0057
step 2) applies when it lands: `(|r| format "{.code}@{.qty}" r)` lists
two columns per element.  There is no round trip: `parse` reads a
scalar or a record, never a bag, and a joined text is not uniquely
divisible when the separator can occur in an element.

## Consequences

- A text-valued combiner family and a widened combiner slot; no grammar
  change, no new primitive operation, no text order.
- A join carries `last`'s two obligations, completeness and a tie-free
  order.  A program whose data has no order cannot join, by design.
- The combiner table gains a demand column independent of `fold`
  admission (decision 6); `09-typing-reference.md` section 5.4's tables
  say so.
- Rejection rows: `unicode.join` under `fold`, a non-`text` mapper, an
  optional or failed value, a non-text separator, a text order key, and
  `last` after the scan without a tie discharge.  An accepted program
  in the corpus joins order ids ascending.  The book's `unicode` page
  shows the example.

## Alternatives considered

1. **Sort the texts by code point** (this ADR's first draft).  Rejected:
   it orders `text`, which the language does not, and the order is a
   collation choice.
2. **A `bag.join` primitive** sorting by the element's own order.
   Rejected: a new primitive beside `fold` and `scan`, and the order
   would come from the values rather than from the data's key.
3. **A plain concatenation row** with the separator in the mapper.
   Rejected: the first element would carry a leading separator, and
   there is no slicing to remove it.  The separator belongs to the
   combiner.
4. **A backticked `` `++` `` row.**  Rejected: a backtick quotes an
   operator, and there is no `++` operator (ADR 0061); nor could a
   token carry the separator.
5. **A keyed `fold`**, an ordered reduction in expression position
   (the last entry of a scan).  Not adopted: it is a new primitive, and
   `scan` plus `last` already express the result.  Kept as an open
   question, since it would remove the window detour.
6. **Skip missing values**, as `string_agg` does.  Rejected: absence is
   never dropped silently.

## Open questions

1. **The two-stage spelling.**  Whether the scan-then-`last` detour
   should become one reducer: a keyed `fold` (a scan's last entry as an
   expression, so `(.ids = ...)` is an aggregate field), or a library
   binding once one can be written.  Either removes the window-shaped
   intermediate and the repeated tie claim.
2. **Grading transport through a window-shaped `map_bags`.**  A body
   that spreads `...b` keeps every input row; carrying the gradings
   through it would discharge `last`'s tie demand in the example
   without `assume { arranged }`.
3. **The associativity lemma under NFC** (decision 7): the form of the
   normalization assumption in `formal/`.
