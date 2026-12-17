# 0078: the row at an extreme, with a lexicographic tie order

## Status

Accepted.  Resolves issue #187.  Makes expressible the second tier of
the tie model that `0029-fold-and-scan.md` (Decision 11) introduced and
`0031-fold-and-scan-primitives.md` (decision 7) spelled as a tuple key,
`|r| (r.date, r.seq)`, but left with no type (its Open questions: "Tuple
keys need a value-tuple type, which does not exist").  Builds on
`0037-streaming-windows-and-closedness.md` (decision 7, the
reduction), `0044-last-the-arrangement-relative-reduction.md`,
`0024-key-moves-as-a-true-inverse-pair.md` (gradings),
`0023-completeness-consumed-by-the-reducer.md`,
`0069-ordered-fold-and-unicode-join.md` (decision 6), and
`0071-map-ranked.md`.  Adds no primitive and no grammar production.

## Context

"The row with the largest value" is a frequent request, and today it
takes several stages or a false claim.

- `last p` (ADR 0044) is the reducer that keeps the row at the maximum
  of `p`, and `last (desc p)` the one at the minimum.  It demands that
  `p` be tie-free in the fiber, because the row at a tied maximum is not
  determined.  A grading discharges the demand only when `p` itself
  completes one (`last taken_at` after `demote taken_at`); for a
  measured value (`last temperature`) nothing does.
- The writer then has two routes.  The honest one computes the maximum
  with a reducer, attaches it back with a `lookup`, and filters with
  `>=`, since `==` is not defined on `real`; that keeps every tied row,
  which is rarely what was asked.  The short one writes
  `assume { arranged }`, which claims the data has no ties when it does,
  and leaves the choice among tied rows to the storage order.
- The field at the maximum is `` fold_by `:>` f key b `` (ADR 0069
  decision 6), under the same demand.

The reducer exists.  What is missing is a way to **state the tie
order**: to say "the largest temperature, and among equal temperatures
the latest reading".  Such an order ends in a column that identifies the
row, and an order that ends in the row's identity has no ties, which the
checker can verify from the gradings it already tracks.  ADR 0031 chose
the spelling (a tuple-valued key orders lexicographically) and stopped
at the type: a value tuple collides with ADR 0030's tupled lambdas,
under which `f (a, b)` binds two parameters.

The mode, the most frequent value, has the same shape: the value at the
maximum of its count, with a tie order among equally frequent values.

## Decision

### 1.  A lexicographic order key

Wherever an order key is accepted, it may be a parenthesized sequence
of two or more components, compared lexicographically: the first
component decides, and each later one decides only among elements equal
on every earlier one.

```mensura
// The hottest reading per machine; among equally hot readings, the
// latest.
view hottest_reading {
  readings |> demote taken_at
           |> assume { complete }
           |> last (temperature, taken_at)
}
```

- **The sites** are the order-key arguments of `scan`, `prescan`,
  `fold_by`, and `map_ranked` (`|r| (r.temperature, r.taken_at)`), and
  `last`'s point (`last (temperature, taken_at)`, column names).
- **Each component** obeys the order key's existing rules: an orderable
  domain, total and valid, `text` not orderable.  Components need not
  share a type.
- **Direction is per component**, with `desc` (ADR 0031 decision 7):
  `last (temperature, desc taken_at)` breaks ties toward the earliest
  reading.  `desc` of a whole sequence distributes to its components,
  and a component that is itself a sequence flattens into its place,
  since lexicographic comparison is associative.
- **A key is not a value.**  Like a `desc`-marked value, a sequence in
  key position has a checker-internal type with no spelling, consumed
  only by the order-key sites.  It cannot be stored, ascribed, returned
  from a non-key position, or passed to a function, so ADR 0030's
  convention for `f (a, b)` is untouched, and outside a key a
  heterogeneous `( ... )` stays an error.  A lambda that returns a key
  (`|r| (r.temperature, r.taken_at)`) may be named with `let` and
  passed to an order-key site, as a scalar key lambda may.

### 2.  When a lexicographic key is tie-free

The demand is unchanged: `scan`, `prescan`, `fold_by`, and `last`
require a key with no ties in the fiber, and `map_ranked` requires none.
A sequence is tie-free when the tuple of its components is injective on
the fiber, and the checker discharges that in two ways, beside the
`assume { arranged }` claim.

- **A grading over the union.**  When the current key columns together
  with the columns the components project (`r.c`, `desc r.c`, or a bare
  column name in `last`) contain a grading, two rows of one fiber that
  tie agree on that grading, and are the same row.  It is the union
  that must be graded, not one component: `(temperature, taken_at)`
  after `demote taken_at` is tie-free because `{machine_id, taken_at}`
  is a grading, though `temperature` is not.  This is ADR 0031's "the
  lookup generalizes from one column to a set".
- **Every column.**  When the current key columns and the projected
  columns together cover every column of the row, two tied rows are
  equal rows, and choosing between equal rows chooses the same row.  A
  bag registry, which seeds no grading, reaches a determined result
  this way: `vibrations |> last (sampled_at, amplitude)` keeps the
  newest sample, breaking a shared instant by amplitude, with no claim.

A computed component (`r.a - r.b`) contributes no column, and does not
spoil the others: a sequence is injective whenever a sub-sequence of it
is.  An order that the checker cannot show tie-free is still an error,
and the diagnostic names the remedy first: end the order in the columns
that identify the row, and only then the claim.

So the tie order is written as the trailing components of the order,
it may be any orderable components the writer chooses, and it is
**checked** when it ends in the row's identity.  When ties remain
possible and the writer accepts any of the tied rows, the claim is
still `assume { arranged }`, visible at the site.

### 3.  The row and the field at an extreme need no new reducer

- **The row** is `last` with a sequence point: the last row of the
  arrangement is the row at the maximum, `last (desc ...)` at the
  minimum.  Its result, demands, and Tier are those of ADR 0037
  decision 7 as amended by ADR 0044.
- **A field of that row** is `` fold_by `:>` f key b ``, and at the
  minimum `` fold_by `<:` f key b ``, inside `map_bags`, where it sits
  beside the group's other aggregates.  This ADR names no binding for
  it: first, last, and the value at the maximum and the minimum are one
  library family over `fold_by`, to be named together (issue #208).
- **Every tied row** is already expressible, with no tie demand:
  `map_ranked` gives each row `through`, and a row is at the maximum
  exactly when `through` equals `#b`, an `int` comparison.

### 4.  Missing values in the order

Each component must be total and valid, as every order key must (ADR
0039 decision 3, ADR 0056 decision 5): a row with no value has no place
in the order.  No rule places missing values first or last.  The
writer states a placement as a leading component, which the
lexicographic key makes expressible:

```mensura
// The row with the largest setpoint; a row with no setpoint wins only
// when no row of the group has one.
|> last (present, setpoint_or_zero, taken_at)
```

where `present` and `setpoint_or_zero` are columns computed upstream
(`if r.setpoint is missing then 0 else 1`, `r.setpoint ?? 0.0`), or,
in a key lambda, the same expressions as components.

### 5.  The empty bag and completeness

- **No empty case arises.**  `last` and `fold_by` run once per present
  fiber, and a fiber is never empty, so the row and the field are
  always present, with neither `?` nor `!`.  After `dense`, a filled
  window has no rows and its `fold_by` is missing (`?`), as every
  reducer over a filled row is: absence of rows is not an undefined
  computation, so it is not `!` (ADR 0060).
- **Completeness is demanded** at the current key, as before (ADR
  0023): the row at the maximum of a partial bag is silently wrong.

### 6.  The mode is the counting case

The mode of a column is the row at the maximum of a count, with the
value itself as the tie order, so it is a count followed by `last`:

```mensura
// The most frequent status per machine; among equally frequent
// statuses, the first declared (`status` is an ordered enum).
view usual_status {
  readings |> demote taken_at
           |> promote status
           |> assume { complete }
           |> map_bags |_, b| (.n = #b)
           |> demote status
           |> assume { complete }
           |> last (n, desc status)
}
```

After the second `demote`, `{machine_id, status}` is a grading, so
`(n, desc status)` is tie-free by decision 2 and the result is
determined.  `last n` alone would be rejected: two statuses can share a
count.  The second claim is true by construction (the counts come from
whole machine fibers), but no tracked fact carries it through the
coarsening `demote` (ADR 0035).  Re-deriving completeness across such a
round trip is a question about ADR 0035, outside this ADR (issue #206).

The tie order must be orderable, so the mode of a `text` column or an
unordered enum needs a tie order on another column, or the claim.  This
limitation is accepted: `text` stays unordered on purpose (ADR 0014),
and an ordered mode over text belongs to a future string type with
explicit order semantics, not to an order imposed on `text`.

Over a projected bag, the same reduction is a library binding.  The
bundled `stats` module gains `mode`, the smallest of the most frequent
values, written from `map_ranked` and `fold` with no tie demand, since
over values the tie order is the value order itself and equal values
are indistinguishable:

```mensura
// The most frequent value; among equally frequent values, the smallest.
// A value's frequency is its peers' count, `through - below`.
let mode {
  let freq = |xs| map_ranked (|_| 1) (|below| |through| |_| through - below)
                             (|v| v) xs;
  let most = |xs| fold `>>` (|f| f) (freq xs);
  let top = |xs| fold `>>` (|v| v) xs;
  |xs| fold `<<` (|v| v)
    (map_ranked (|_| 1)
       (|below| |through| |v| if through - below == most xs then v else top xs)
       (|v| v) xs)
}
```

Its argument is a bag of any orderable, total domain (`int`, an ordered
enum, `date`, a `real`), unlike the module's other bindings, which take
`real`.  It inherits `map_ranked`'s completeness demand.  The smallest
value is the documented convention, and no twin returns the largest:
the table-level form chooses either through the direction of its tie
component.

### 7.  Formal backing

The determinism argument needs no new arranged structure.  A
lexicographic key is a key into Mathlib's `Lex` of the components'
orders (`OrderDual` where a component is `desc`), which is a
`LinearOrder`, and every arranged theorem is polymorphic in the order:

- the row is `getLast (arrange key fiber)`, unique by
  `Mensura.IsArrangement.unique` at the `Lex` order;
- the field is determined by `Mensura.foldByFiber_eq_of_isArrangement`;
- `map_ranked` needs nothing, as before.

`IsArrangement.unique` asks for injectivity on the fiber's **support**
(`Set.InjOn key {a | a ∈ m}`), so equal rows are never a tie, which is
what the "every column" discharge rests on.

The checker's discharge of decision 2 is a new propagation rule, so it
waits on a theorem (ADR 0021), stated in `formal/Mensura/Arranged.lean`
beside `keyInjOn_demote_tag`, which covers the single demoted column
today:

- **The union rule**: over a table functional on a column set `G`, a
  key whose components project columns `P` is injective on every fiber
  when `G` is contained in the current key columns together with `P`.
  Rows of one fiber agree on the key columns, a tie makes them agree on
  `P`, so they agree on `G` and are one row.
- **The every-column rule**: when the key columns and `P` cover every
  column, a tie makes two rows of one fiber equal as functions, hence
  the same member of the support.
- Both pass through one lemma: a tuple of components is injective when
  a sub-tuple is (`Set.InjOn.of_comp`), and `toLex` is a bijection, so
  the lexicographic key is injective exactly when its tuple is.

## Consequences

- `last temperature` with an `assume { arranged }` over tied data
  becomes `last (temperature, taken_at)` with no claim; the book's
  `last` page and its tie diagnostic lead with the extended order.
- The reduce, `lookup`, `>=` filter route for "the row at the maximum"
  is no longer needed; the all-tied-rows variant moves to `map_ranked`.
- Every ordered primitive gains lexicographic keys at once, so a scan
  over `(day, seq)` and a rank over `(score, desc age)` become
  expressible, each with the same tie rule.
- The typing reference's tier 2 paragraph (section 5.4) and the `last`
  rule (section 6.9) change with the implementation, as do
  `06-expressions.md`'s order-key paragraph and `stats`' oracle.
- **Tests that would pin it**, each once, at its layer: rejection rows
  for a heterogeneous `( ... )` outside a key, a key returned as a
  value, a non-orderable or optional component, and a sequence whose
  union reaches no grading; corpus programs for `last` over
  `(temperature, taken_at)`, the bag-registry every-column case, a
  `scan` over a two-column key, and `usual_status`; runtime values for
  `desc` per component and for `stats.mode` with tied frequencies.

## Alternatives considered

1. **A new reducer, `argmax`/`argmin` or `top`.**  Declined: ADR 0044
   already weighed these names, and the operation would be `last` under
   another name.  The missing piece was the tie order, which every
   ordered primitive needs, not a second row-picking reducer.
2. **A separate tie-order argument** (`last temperature by taken_at`,
   or `then`-chaining as ADR 0029 first wrote it).  Declined: ADR 0031
   already moved tier 2 into the key, a separate argument would exist
   only at `last`, and `then` is reserved by `if`.
3. **A value tuple type.**  Declined: it would reach columns and
   lambdas and reopen ADR 0030's tupled-parameter convention, for a
   value whose only use is to be compared.
4. **A record key**, `(.t = r.temperature, .at = r.taken_at)`.
   Declined: the labels carry no meaning in an order, and the order
   would rest on the written order of labels, which records nowhere
   else observe.
5. **Keeping every tied row as the reducer's result.**  Declined as
   the reducer: the result is a bag, not a row, and it is already one
   `map_ranked` and a filter away (decision 3).
6. **A fixed rule for missing values** (SQL's `NULLS FIRST`/`LAST`).
   Declined: it would be a default the writer did not state, and a
   leading component states it in one expression (decision 4).
7. **A name for the field at an extreme in this ADR.**  Declined:
   naming it alone would fix one member of the first, last, maximum,
   and minimum family before the others (issue #208).
8. **An order on `text`** for the mode's tie order.  Declined: `text`
   stays unordered on purpose; an ordered string type with explicit
   semantics is the place for it.
9. **A largest-value twin of `stats.mode`.**  Declined: a second
   binding for a choice the table-level form already expresses.
