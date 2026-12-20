# 0082: `()` is the empty record; `filter` drops rows, `flat_map` never does

## Status

Accepted and implemented.  Amends
`0015-map-row-multiset-and-key-first-lambdas.md`: the
empty collection `()` becomes the empty record, so a `flat_map` body
yields at least one row, and dropping rows moves to a `filter` stage,
which 0015 left as possible sugar.  The formal `flatMap` is unchanged.
No other grammar change.

## Context

A set of keys is a common answer: the passengers who survived, the
machines that failed, the distinct values of a column.  The table that
holds it has a key and no attributes.  Such tables exist already, as a
store with no `attr` block or a `promote` of a table's last attribute,
but no row value produces one from a table that has attributes:

```mensura
view survivors {
  passengers |> flat_map |k, r| if r.survived then k else ()
}
```

`k` is rejected for setting a key column, and `()` is the empty
collection, so it drops the row.  In the benchmark runs this cost
answers for two models: the only way through was an attribute the
question did not ask for, which then appeared in the answer.

The cause is that `( )` builds both records and collections, and at
zero elements the two collide.  `()` reads as "unit, nothing inside" to
anyone who knows Rust, Haskell, or Python's empty tuple: a row with no
fields, not no row.

The formalism has one general map: `flatMap` over a body that returns a
multiset of rows.  Filtering is already a named instance of it
(`filter` in `formal/Mensura/Laws.lean`, `filterRows` in
`Completeness/Verbs.lean`), as `lookup` and `closed` are.  It also
already separates the maps that never drop: `flatMap_present_iff` and
`flatMap_exhaustive` (`formal/Mensura/Rectangle.lean`) hold under
`φ k f ≠ 0`, and `lookup` keeps the rectangle because its body never
drops.  The surface `flat_map` cannot promise that today, so the
checker cannot use them.

## Decision

### 1.  `()` is the empty record

`()` is a record with no fields, as `(.a = 1)` is a record with one.  A
row with no fields keeps its key, so it is a row of a key-only table:

- `flat_map |k, r| ()` keeps every row with no attributes;
- `map_bags |k, b| ()` returns one row per present key, the distinct
  keys.

A key column in a row stays an error (`0043-record-spread.md`,
decision 8), and its diagnostic offers `()`.

### 2.  `filter` keeps the rows that meet a predicate

```mensura
passengers |> filter |k, r| r.survived
```

The key-first lambda returns `bool`.  A row is kept when the predicate
is `true`.  A predicate that may be missing is an error until it is
resolved, as with `?? false`, so a missing value never decides a row.
Content, key, and cardinality are the input's, and a column the
predicate guards is total on the kept rows.  Completeness carries: a
complete fiber filtered is the whole of what is kept.  The rectangle of
ADR 0020 does not, since a filter can empty one name of a fiber.  It is
the formal `filter`, a `flatMap`, so it is split-safe and every
`flatMap` law applies.

A predicate sees one row, so it works on a `bag` as on `singletons`.  A
condition on a whole group reduces first: `map_bags` computes the
group's value, and a `filter` over that result, or over rows a `lookup`
gave that value, keeps what meets it.

### 3.  `flat_map` never drops a row

A `flat_map` body is one row (a bare record) or a collection of two or
more (`(a, b, ...)`).  With `()` a record, no expression denotes zero
rows, so the body is non-empty by construction: no rule rejects zero,
the language has no way to write it.

The principle: **one map in the formalism; at the surface, a stage that
rewrites rows never removes them, and a stage that removes rows never
rewrites them.**  The stages that remove rows say so by name: `filter`,
the sides of `split`, `closed`, `last`, and `lookup_total`.

## Consequences

- A `flat_map` keeps every key present, and the rectangle of ADR 0020,
  by `flatMap_present_iff` and `flatMap_exhaustive`.  The checker
  already carried the rectangle through a body that could not drop;
  now every body is one.
- Filtering and rewriting in one stage becomes `filter` then
  `flat_map`, the same computation by `flatMap_flatMap`.  A value both
  need is computed first and filtered on after.
- A guard's facts stay in its branch, so a computation that needs one
  (a division by a value tested positive) guards in place, yielding
  `missing` elsewhere, and a `filter` on presence drops those rows.
- The rejection of a body that always drops goes, and the hints for
  `then k` and `(.id = k.id)` point to `()`.
- `if c then r else ()` mixes a row with attributes and one without, a
  type error whose hint names `filter`.  Over a key-only table `r` is
  `()` itself, so the old form keeps every row; an `if` whose branches
  both yield the row with no attributes is reported.
- `map_bags |k, b| ()` reduces like any single-record return, so it
  demands completeness, although it reads nothing of the fiber.
  Relaxing that waits for a lemma.
- The formal `filter` and `filterRows` merge into one definition.  The
  expression formalization does not model collections and is
  unaffected.

## Alternatives considered

1.  **Copy rules for the key: `.f = k.f`, `...k`, and `k` as the key
    row.**  The first draft of this ADR.  Rejected: a carve-out from the
    key-column rule, while `()` would still mean "no row".
2.  **An empty record literal, `(.)`.**  Rejected: new syntax nobody
    guesses.
3.  **A word for the empty collection (`drop`, `none`).**  Rejected:
    the lexer is keyword-free, so the word shadows identifiers, and
    `none` reads as a missing value.
4.  **`[]` for collections.**  Rejected: brackets already carry type
    arguments and units.
5.  **`if c then r` with no `else` drops.**  Rejected: it reads a
    missing value as a missing row, and cardinality and missingness are
    separate axes of the model.
6.  **`filter` beside a `flat_map` that may still drop.**  Rejected:
    two spellings of one thing, and `flat_map` keeps no presence fact.
