# 0069: `bag.join`, the values of a bag as one text, in their order

## Status

Proposed.  Adds one binding to the `bag` module, backed by a new
primitive.  Builds on `0029-fold-and-scan.md` (Alternative 4 and
Decision 10, which reach text concatenation through an ordered
combiner), `0031-fold-and-scan-primitives.md` (the `bag` module, the
open mapper), `0054-nfc-strings.md` (text is NFC), `0056-failure-marker.md`
(decision 5: a fold's values are total), `0057-format-and-parse.md`, and
`0061-scalar-modules.md` (Alternative 3, `++`).  Changes no grammar and
no qualifier rule.  Would touch `crates/mensura-types/stdlib/bag.mensura`
and its oracle, `expr_check`, the evaluator, `06-expressions.md`,
`09-typing-reference.md` section 5.4, the book's `bag` table, and one
definition in `formal/`.

## Context

A program cannot write one text that lists the values of a group: the
open orders of a machine as `"1041, 1043, 1050"`, or the sensors that
alarmed in a window.  SQL has `string_agg`, Python `", ".join(sorted(xs))`.
Mensura has neither, for two reasons.

1. **No concatenation over rows.**  `format` joins a fixed number of
   texts, one per placeholder; a bag has a number of values known only
   at run time.  ADR 0061 rejected a `++` operator because `format`
   covers the fixed case and a grammar change wants a second use.
2. **A bag has no order.**  A view's result must not depend on how its
   input rows happened to be stored, and a joined text spells its
   elements in some order.  `fold` admits only commutative combiners
   for this reason; text concatenation is associative and not
   commutative, so ADR 0029 placed it among the folds "over ordered
   content", reachable only once an order is established.

The ordered machinery exists (`scan`, `last`, `assume { arranged }`),
and it carries a tie obligation: an order key that ties on two rows
leaves their relative order, and so the result, undetermined.  The
question is whether a joined text needs that machinery at all.

It does not, if the order is the order of the values being joined.
Sorting a multiset by a total order on its elements gives one list,
whatever order the rows arrived in: two elements that tie are equal,
and equal elements are interchangeable.  The result is then a function
of the bag, exactly as `bag.sum` is, and nothing about ties needs to be
established or claimed.

## Decision

### 1.  `bag.join sep f xs`

```
bag.join : text -> (T -> text) -> bag<T> -> text
```

`join sep f xs` sorts the values of `xs` ascending, writes each with
`f`, and puts `sep` between consecutive texts.  The bag is the trailing
argument, as in every `bag` binding, so `b.id |> bag.join ", " f`
pipes.

```mensura
import bag

// The flagged order numbers, one text for the whole table:
// "1041, 1043, 1050".
view flagged_orders {
  orders
    |> flat_map |_, r| if r.flagged then r else ()
    |> demote order_id
    |> assume { complete }
    |> map_bags |_, b| (.ids = bag.join ", " (|v| format "{}" v) b.order_id)
}

// The sensors of each machine, by name.
view sensor_names {
  sensors
    |> demote sensor
    |> assume { complete }
    |> map_bags |_, b| (.names = bag.join "; " (|v| v) b.label)
}
```

The binding is a primitive (`__join`), the first in `bag`: it is a
fold, but into the multiset of the values followed by a sort, and the
closed combiner table has no row for it (decision 7).  The oracle test
pins it as a primitive.  The name follows Python, JavaScript, and Rust;
it is always qualified, so it collides with no pipeline stage.

### 2.  The order is the elements' own

`T` is an orderable domain (`int`, `real`, a dimensioned `real`,
`date`, `instant`, an `ordered` enum) or `text`.

- An orderable `T` sorts by its order: numbers numerically, so `9`
  comes before `10`, which a sort of the formatted texts would not
  give.  This is why `f` runs after the sort and is an argument, not a
  prior `map`.
- `text` sorts by **code point**: the order of the NFC texts as
  sequences of Unicode scalar values, the same as their UTF-8 byte
  order, Python's `str` order, and SQL's binary collation.  It reads
  no locale (ADR 0061 decision 6).  This order is internal to `join`:
  `text` stays unorderable for `<`, `<<`, and order keys (ADR 0014),
  which this ADR does not revisit.
- `bool` and an unordered enum are rejected, with a hint to write them
  as text first: `bag.join ", " (|v| v) (map (|v| format "{}" v) b.state)`.

The order is ascending, always; there is no `desc` form here (Open
questions).  Ties are equal values, which `f` writes identically, so
the result does not depend on how they are broken and no
`assume { arranged }` applies.

### 3.  `f` is open; its result is total `text`

`f` is any function from `T` to `text`, as a fold's mapper is open (ADR
0029 Decision 2): `format` with the anonymous placeholder and a spec
(`|v| format "#{:05}" v`), `unicode.upper`, or the identity on a `text`
bag.  A dimensioned value is written through `format` as everywhere,
divided by its unit first.

### 4.  Missing and failed values are rejected, not skipped

The values of `xs` and the texts `f` returns must be total, as the
value of every fold must be (ADR 0056 decision 5, ADR 0039 decision 3):
a missing value has no place in the order, and `join` does not drop it
silently, as SQL's `string_agg` does.  The program states the policy:
filter the rows upstream (`if r.v is missing then () else r`), or
substitute a value first (`map (|v| v ?? 0) b.v`).  `sep` is a total
`text`, usually a literal.

### 5.  The empty bag and the text produced

The join of no values is `""`.  A reducer never sees an empty bag (ADR
0038 decision 1), so this case fixes the definition rather than a
result; a column computed by `join` and filled by `dense` stays
optional, by ADR 0038 decision 2's rule for anything other than a
single fold at an identity-carrying combiner (Open questions).  A bag
of one value is `f v`, with no separator.

The result is renormalized to NFC (ADR 0054 decision 3): a piece that
begins with a combining mark can compose with the end of the piece
before it.  Nothing escapes a separator that occurs inside an element;
the text is for reading and export, not for splitting back.

### 6.  Completeness and lineage: those of any reducer

`join` lists every value of the bag, so over a partial bag it is
silently wrong exactly as `bag.sum` is.  A reducing `map_bags` whose
body calls it demands "complete over the current key", discharged the
usual ways: a `singletons` input, a registry at its key (ADR 0033),
`assume { complete }`, or the Tier B propagation of ADR 0017 and ADR
0023.  Nothing new is demanded: there is no tie obligation (decision
2).

The result is **split safe**, hence split invariant, and not a union
homomorphism, the same standing as every reducer.  The argument is the
existing one: `join sep f` is a function of the fiber's multiset, so the
reducing `map_bags` is an `aggregate` of a whole-bag function, and
`aggregate_splitSafe` (`formal/Mensura/SplitSafety.lean`) applies; a
split routes a key's whole bag to one side, so the bag is never torn.

**The proof obligation** is the definition, and is small: `joinBag sep f
m := sep.intercalate ((m.sort (· ≤ ·)).map f)` over a `LinearOrder` on
the element type, with a `joinFiber_eq_aggregate` placing it as
`foldFiber_eq_aggregate` places a fold.  `Multiset.sort` makes the
definition well-typed only because the result does not depend on the
order of the multiset's elements, which is the determinism claim.  Per
ADR 0021 it lands with the implementation.  One modelling point the
lemma must state: `real` has two zeros, equal under the order; the
runtime treats them as one value (`format` writes both as `0`), so the
model's `real` has one.

### 7.  Not a combiner, not an operator

ADR 0029 reached ordered concatenation through a non-commutative
combiner row.  That route needs an order key and therefore a tie
obligation, a many-to-one result from a scan (a scan keeps every
prefix), a `++` token, and a way to avoid a leading separator.  Sorting
by the values needs none of these.  ADR 0061's decision on `++` stands:
`format` concatenates a fixed number of texts, `join` a bag's, and
neither needs a binary operator.  `unicode` stays scalar (ADR 0061's
title), so its note that joining texts is `format`'s remains true for
scalars.

### 8.  `format` and `parse`

`f` receives a scalar, so it uses `format`'s anonymous form.  The named
form (ADR 0057 step 2) reads a record, and the bag of a `bag` binding
holds one column's values, so an element written from two columns
(`1041:3`) needs the rows form in Open questions.  There is no round
trip: `parse` reads a scalar or a record, never a bag, and a joined
text is not uniquely divisible when the separator can occur in an
element.  A fixed number of joined fields is read back by the record
form of `parse`, as any template is.

## Consequences

- One binding and one primitive; no grammar change, no new qualifier,
  no new obligation.
- The `bag` module's claim that every binding is a partial application
  of `fold` narrows to "every binding but `join`"; the module comment
  says why.
- Code-point order on text exists in the toolchain, used by `join`
  only.  If `text` later becomes orderable, it should be this order,
  and decision 2's `text` case stops being special.
- The runtime collects and sorts each fiber, `O(n log n)`.  Sorted
  lists under merge are a commutative monoid, so shards and incremental
  maintenance merge rather than re-sort.
- Rejection rows in the module's `(src, needle)` table: an unorderable
  element type, an optional or failed element, `f` returning other than
  total `text`, a non-text separator.  An accepted program joins an
  `int`, a `text`, and an `ordered` enum bag in the corpus.  The book's
  `bag` table gains `join sep f`, with the example's first view.

## Alternatives considered

1. **Require a `text` bag and let the program `format` first.**
   Rejected: the sort would then be by text, and `"10"` precedes `"9"`.
   Sorting before writing is the point of taking `f`.
2. **A template instead of `f`** (`bag.join ", " "{:05}" b.id`).
   Rejected: a function is the general form (it composes with
   `unicode`), and it keeps `join` independent of the template language.
3. **An explicit order key with `assume { arranged }`**, as `scan` takes.
   Rejected for the common case: listing the values in their own order
   needs no key, and a key brings a tie obligation for no gain.  Ordering
   by another column is the rows form in Open questions.
4. **A concatenation combiner row** (ADR 0029 Decision 10).  Rejected by
   decision 7.
5. **Skip missing values**, as `string_agg` does.  Rejected: absence is
   never dropped silently (ADR 0039 decision 3).
6. **Insertion order.**  Rejected: a bag has none, and exposing a storage
   order would leak the backend into results (ADR 0029 Alternative 5).
7. **Put `join` in `unicode`.**  Rejected: `unicode` is scalar functions,
   and `join` is a reducer with a reducer's completeness demand.

## Open questions

1. **Another column's order, and several columns per element.**  A rows
   form, `join_by sep (row -> text) (row -> key) rows`, as `series`
   takes, would list the alarms of a machine by time and write
   `format "{.code}@{.at}" r` with the named form.  Sorting by the key
   and then by the written text keeps it free of a tie obligation:
   rows that tie on both write the same text.  Wait for a use.
2. **Descending order.**  `desc` marks key values, not bag elements.
   The rows form would take `desc` in its key; for the element form, a
   `join_desc` or nothing.
3. **`dense` fill.**  Whether a `join` column filled by `dense` should
   be `""` rather than missing, extending ADR 0038's identity fill to
   this binding.
4. **`text` as an orderable domain** by code point, which would make
   decision 2's text case an instance of the general rule.  Its own ADR.
