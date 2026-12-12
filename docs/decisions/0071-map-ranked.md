# 0071: `map_ranked`, each element with its place in an order

## Status

Accepted and implemented.  Adds one primitive, `map_ranked`, a sibling
of `map` whose mapper also receives where its element stands in an
order: the total weight strictly below the element's key and the total
weight up to and including it.  Rewrites `stats.median` and
`stats.quantile` with it, at the same values and in O(n log n), and adds
`stats.quantile_w`, the quantile of counted observations.  Builds on
`0031-fold-and-scan-primitives.md` (decisions 1 to 3 and 7: the fiber,
`map`, `scan`'s order key and `desc`), `0029-fold-and-scan.md`
(Decision 11, the tie tiers),
`0023-completeness-consumed-by-the-reducer.md`,
`0030-const-functions.md`,
`0037-streaming-windows-and-closedness.md` (decision 5, the demand
axis), `0039-missing-aware-expressions.md` (Decision 3),
`0056-failure-marker.md`, `0062-correctly-rounded-sums.md`, and
`0069-ordered-fold-and-unicode-join.md`.  Motivated by issue #179.

No grammar change.  `fold`, `scan`, `prescan`, `fold_by`, and the
`series` module are unchanged.  Touches `expr_check` (a
`Builtin::MapRanked` beside `Map`), the resolver's ambient builtins,
`eval/fold.rs` (beside `eval_scan`, with the mapper hoisting of
`hoist_invariants`), `crates/mensura-types/stdlib/stats.mensura` and its
oracle, `06-expressions.md`, `09-typing-reference.md` section 5.4,
`12-modules-and-imports.md`, the book's views, statistics, and syntax
reference pages, and `formal/Mensura/Arranged.lean`.

Two amendments from the implementation.  Decision 7's item 4 needs a
second hypothesis: a bag may hold the same row twice, and two copies of
one row are peers with an injective key, so the coherence with `scan`
holds for an injective key over a bag with no repeated element
(`m.Nodup`).  And invariant hoisting (decision 5) now treats a nested
lambda's parameter as shadowing, not mentioning, an outer one: the
`(|_| 1)` inside an invariant count no longer ties it to a mapper's own
`_` parameter, which had kept `stats.quantile`'s bounds inside the
per-element loop.

## Context

`stats.quantile` is quadratic by construction.  Its `order k xs` maps
every value `v` to `at_or_below v xs`, a full pass over `xs`, so one
order statistic costs n² comparisons, and one quantile evaluates
`order` three times.
`stats.median` has the same shape: `lower` and `upper` each count, per
value, the values at or below it.  Measured on one group of random
readings (issue #179), one `stats.quantile` takes 1.3 s over 2,000
values and 5.8 s over 4,000; `stats.mean` over the same bags takes
0.01 s.  Memoizing reducer results per bag removes only the repeated
passes, about a factor of two, and the cost stays quadratic.

The cause is that nothing in the language pairs an element with its
place in an order.

- `fold` and `map` see one element at a time, with no position.
- `scan`, `prescan`, and `fold_by` arrange a fiber by a key, but they
  demand a **tie-free** key (by a grading or `assume { arranged }`).
  Order statistics of measured values have ties routinely: two
  readings of `21.5` are ordinary, and claiming `arranged` over them
  would be false.
- `series.rank` is the ones-scan: positional, and so tie-free only.
  Its result is also a separate bag, aligned with the fiber's rows by
  provenance, which a function over a projected bag (`b.temperature`)
  cannot pair back with the values, since there is no `zip`
  (ADR 0031 decision 2).

What the quadratic code computes per value, though, is well defined
with ties: the number of values at or below it.  That count is a
function of the multiset and of the element's key alone; it never
depends on how peers (elements with equal keys) are arranged among
themselves.  A sort computes it for every element at once in
O(n log n).  The primitive this ADR adds is that count, generalized
to a weight and handed to a mapper, so the element and its place
arrive together.

The weight answers a second, frequent need.  A row often stands for
several observations (a reading that occurred `count` times, an order
line of `quantity` units), and the quantile of those observations is
today built by hand from a `scan` of cumulative counts over the order
key, a sentinel value, and a `bag.min`: long, and tie-free only.  With
a weight the cumulative count is the same quantity, with ties handled
the same way.

## Decision

### 1.  `map_ranked`, the mapper sees the element's place

```
map_ranked : (element -> W) -> (W -> W -> element -> value)
             -> (element -> key) -> bag -> bag
```

`map_ranked w f key b` maps every element `e` of `b` to
`f below through e`, where, summing `w` over the elements of `b`:

- `below` is the total weight of the elements whose key is **strictly
  less** than `key e`;
- `through` is the total weight of the elements whose key is **less
  than or equal** to `key e`, `e` and its peers included.

Its arguments follow `fold_by`'s positions: what is accumulated (here
the weight, always summed with `` `+` ``), the mapper, the order key,
and the bag.  The bag is any bag, as for `map` and `fold`: the fiber
`b`, whose elements are rows, or a projection such as `b.temperature`,
whose elements are values.  The result is a bag with one element per
element of `b`, like `map`'s, so over the fiber inside `map_bags` it is
the window shape (ADR 0031 decision 1, typing reference section 6.2),
one output per row.

With weight `|_| 1`, `below` and `through` are counts: the element's
peers occupy positions `below + 1` to `through` (from 1) in every
arrangement of `b`.  For instance, over the temperatures
`20.0, 21.5, 21.5, 23.0`, the two readings of `21.5` both receive
`below = 1` and `through = 3`.

```mensura
// Each reading's rank among its machine's readings, hottest first, as
// SQL's RANK(): ties share the lowest position.
view hottest {
  readings
    |> demote taken_at
    |> assume { complete }
    |> map_bags |_, b| (
         .place = map_ranked (|_| 1) (|below| |_| |_| below + 1)
                             (|r| desc r.temperature) b)
}
```

**The name.**  `map_ranked` is `map` with the rank supplied, and it
reads as what the mapper gets.  `rank` alone names a number, not a
transform, and `series.rank` already names the positional ones-scan;
`map_by` would echo `fold_by` but suggests grouping in most libraries;
`sort` promises an ordered result that a bag cannot hold.

### 2.  Ties: no demand, because peers are treated alike

The key obeys `scan`'s rules for its **domain** (orderable, total,
`desc` per component, `text` not orderable) and **not** for tie-freedom:
`map_ranked` demands neither a grading nor `assume { arranged }`.

This is not a relaxation.  Tie-freedom is demanded where a result
depends on the order among peers: a scan's prefix at a row includes
some peers and not others, and which ones is not determined by the
data.  `below` and `through` treat every peer of `e` identically (all
of them are counted in `through`, none in `below`), so the result is a
function of the multiset whatever the arrangement.  Peers receive equal
`below` and `through`, and the mapper decides what a tie means:

| policy | mapper body, weight `\|_\| 1` |
|---|---|
| lowest position (SQL `RANK`) | `below + 1` |
| highest position | `through` |
| midrank, for rank statistics | `cast[real] (below + 1 + through) / 2.0` |
| cumulative share (SQL `CUME_DIST`) | `cast[real] through / cast[real] n` |
| tie-free position (`series.rank`) | `through`, when `through = below + 1` |

The primitive chooses no policy, so none of these is privileged, and
none needs a claim.  Dense rank (distinct keys below) is not among them;
see Open questions.

On a tie-free key, `through` with weight `|_| 1` is exactly
`series.rank`, and `below` is `prescan` `` `+` `` of the ones, at every
row.  `series.rank` keeps its definition and its tie demand: it is the
positional rank, for which ties are genuinely undetermined.

### 3.  The weight

`w` maps an element to a value of a `` `+` `` domain of the combiner
table: `int`, `real`, or a dimensioned `real`.  `below` and `through`
have `w`'s type, dimension included.  A weight may be zero or negative;
the primitive only sums, and a statistic that needs non-negative
weights says what a negative one means (decision 6).  A sum of `real`
weights is correctly rounded, each of `below` and `through` once
(ADR 0062), so both are functions of the multiset, the same under any
order or split, exactly as `scan`'s prefixes are.  An `int` sum is
checked for overflow at each prefix (ADR 0060).

### 4.  Completeness, values, the empty bag

- **Completeness** is demanded for every weight, as a fold-admitting
  scan's is (ADR 0037 decision 5): `below` and `through` quantify over
  the whole bag, so over a partial bag they count only the rows that
  arrived.  The demand axis is ADR 0037's: an output's claim quantifies
  over absent rows.
- **Missing and failed values.**  The key and the weight must be total
  and valid, as every fold, scan, and order key must (ADR 0039 decision
  3, ADR 0056 decision 5): an element with no key has no place, and an
  absent weight is not silently zero.  The mapper is any curried
  function of three arguments, typed by substitution (ADR 0030): applied
  to `W`, `W`, and the element, its result type is the output bag's
  element type, optional or failed if the body is.  A tupled mapper
  `|below, through, e|` is rejected with a hint to curry it, as
  `fold_by`'s tupled combiner is.
- **The empty bag** maps to the empty bag; a fiber is never empty, so
  over a present group the output is never empty either.

### 5.  Evaluation: one sort per call

The runtime evaluates the key and weight of every element once, sorts
the element indices by key (O(n log n)), walks the sorted indices
grouping runs of equal keys, accumulates the weights run by run (an
exact accumulator for `real`, rounded at each run boundary), and applies
the mapper to each element with its run's `below` and `through`, writing
the result at the element's original index.  The sort need not be
stable: peers receive the same arguments, so their relative order is
unobservable.  Total cost is O(n log n) comparisons plus n mapper
applications.

The mapper's element-invariant subexpressions are hoisted as a `map`'s
or `fold`'s are (`hoist_invariants`, issue #179), so a bound such as
`top xs` inside it is evaluated once per call, not per element.

### 6.  The order statistics in `stats`

`median` and `quantile` keep their definitions, conventions, and
signatures; only the count changes hands.  Where today's mapper calls
`at_or_below v xs`, a pass over `xs`, it now receives `through`, which
at weight `|_| 1` and key `|v| v` **is** `at_or_below v xs`: the number
of values `w` in `xs` with `w <= v`.  Each `fold` therefore folds the
same values in the same bag, and every result is the same, bit for bit:
selection does no arithmetic, and the interpolation expression is
untouched.

```mensura
// The order statistics.  The `k`-th smallest value (from 1) is the least
// `v` with at least `k` values at or below it.  `map_ranked` hands each
// value that count, so ties need no rule and no order key is claimed.  A
// value that does not qualify maps to the maximum, which always does, so
// the minimum is never disturbed; for `k > n` that is the maximum itself.
// One sort per order statistic: O(n log n).
let median {
  let n = |xs| fold `+` (|_| 1) xs;
  let top = |xs| fold `>>` (|w| w) xs;
  let lower = |xs| fold `<<` (|v| v)
    (map_ranked (|_| 1) (|_| |through| |v| if 2 * through >= n xs then v else top xs)
                (|v| v) xs);
  let upper = |xs| fold `<<` (|v| v)
    (map_ranked (|_| 1) (|_| |through| |v| if 2 * through > n xs then v else top xs)
                (|v| v) xs);
  |xs| (lower xs + upper xs) / 2.0
}

let quantile {
  let top = |xs| fold `>>` (|w| w) xs;
  let order = |k| |xs| fold `<<` (|v| v)
    (map_ranked (|_| 1) (|_| |through| |v| if through >= k then v else top xs)
                (|v| v) xs);
  let h = |p| |xs| cast[real] (fold `+` (|_| 1) xs - 1) * p;
  let j = |p| |xs| cast[int, floor] (h p xs);
  |p| |xs| order (j p xs + 1) xs
       + (order (j p xs + 2) xs - order (j p xs + 1) xs) * (h p xs - cast[real] (j p xs))
}
```

The clamping is unchanged: for `k <= 0` every value qualifies and the
fold gives the minimum, for `k > n` none but the maximum does.  The
existing runtime test (`stats_order_statistics_interpolate_like_numpy`,
with ties in group `a`) pins the values across the rewrite.

**`stats.quantile_w`**, the quantile of counted observations, is the
same definition at a weight.  Each row stands for `weight r`
observations of `value r`:

```
stats.quantile_w : real -> (row -> T) -> (row -> int) -> rows -> T!
```

Its value is **the `stats.quantile` of the bag in which every row is
repeated `weight r` times** (frequency weights): positions run over the
observations, so `n` becomes the total weight `W` and `h = (W - 1) p`,
and the observations of one row occupy positions `below + 1` to
`through`.  `stats.quantile p (map (|r| r.temperature) b)` equals
`stats.quantile_w p (|r| r.temperature) (|_| 1) b` everywhere.

```mensura
// The `p`-quantile of the observations the rows stand for, each row
// counting `w r` times: `stats.quantile` of the expanded bag.  A row of
// weight zero contributes nothing; a negative weight, or no observations
// at all, is `invalid`.
let quantile_w {
  let total = |w| |rows| fold `+` w rows;
  let low = |x| |rows| fold `<<` x rows;
  let top = |x| |w| |rows| fold `>>` (|r| if w r > 0 then x r else low x rows) rows;
  let order = |k| |x| |w| |rows| fold `<<` (|v| v)
    (map_ranked w
       (|_| |through| |r| if w r > 0 and through >= k then x r else top x w rows)
       x rows);
  let h = |p| |w| |rows| cast[real] (total w rows - 1) * p;
  let j = |p| |w| |rows| cast[int, floor] (h p w rows);
  |p| |x| |w| |rows|
    if fold `and` (|r| w r >= 0) rows and total w rows > 0
    then order (j p w rows + 1) x w rows
         + (order (j p w rows + 2) x w rows - order (j p w rows + 1) x w rows)
           * (h p w rows - cast[real] (j p w rows))
    else invalid
}
```

The order key is the value mapper `x` itself.  A zero-weight row is
excluded explicitly: its `through` equals its predecessor's, so without
the guard it could be selected at the clamped minimum.  `top` is the
largest value carrying weight, which exists once `W > 0`.  A call reads

```mensura
import stats

view reading_quartiles {
  readings
    |> demote taken_at
    |> assume { complete }
    |> map_bags |_, b| (
         .upper = stats.quantile_w 0.75 (|r| r.temperature) (|r| r.repeats) b
                    !! 0.0)
}
```

The weight is `int` in `quantile_w`: a frequency weight has a count's
meaning, and the expanded-bag definition needs one.  Real-valued weights
(probability or survey weights) have several competing quantile
definitions; see Open questions.

### 7.  Formal backing

`map_ranked` is a new primitive, so its checker rules wait on
`formal/` (ADR 0021).  The model needs no arrangement at all, which is
the formal form of decision 2.  To land with the implementation, in
`formal/Mensura/Arranged.lean`, for an `AddCommMonoid` weight and a
`LinearOrder` key, **with no injectivity hypothesis anywhere**:

1. `rankedBag w f key m`, defined on the multiset directly:
   `m.map (fun e => f (((m.filter (key · < key e)).map w).sum)
   (((m.filter (key · ≤ key e)).map w).sum) e)`.  Well defined on
   `Multiset` by construction, so determinism under ties is a
   definition, not a theorem.
2. `rankedFiber`, the fiber action writing one output row per input
   row, with `rankedFiber_strict`, then `rankedFiber_splitSafe` by
   `fiberMap_splitSafe` (split safe, hence split invariant; not a union
   homomorphism, since a rank changes when rows join the fiber, the
   standing of every reducer), and `rankedFiber_exhaustive` (cardinality
   preserved, as `scanFiber_exhaustive`).
3. **Refinement of the algorithm**: over `arrange key m`, the run-wise
   accumulation of decision 5 computes `rankedBag` (`rankedList_arrange_eq`),
   the statement the evaluator encodes.  The sort's peers are
   interchangeable because `f`'s arguments depend on `key e` only.
4. **Coherence with `scan`**: under an injective key over a bag with no
   repeated element (`m.Nodup`; see Status), `through` at each row is
   the inclusive `scanBag (· + ·) 0` of the weights at that row's
   position in the arrangement, and `below` the exclusive
   `prescanBag` (`rankedBag_eq_scan_of_injOn`), so at weight 1 `through`
   is `series.rank`.
5. **The count**: at `w = 1`, `through = (m.filter (key · ≤ key e)).card`
   (`rankedBag_one_through`), the identity that makes decision 6's
   rewrite value-preserving.  And `through - below` is the weight of
   `e`'s peers, so `below < through` when weights are positive.

The order-statistic characterization behind `stats` (the least `v` with
`#{w ≤ v} ≥ k` is the `k`-th element of `Multiset.sort`) is a library
fact, not a checker rule, and is not gated; it may be stated alongside
item 5 to document the bindings.

The `real` case rests on ADR 0062's model of a correctly rounded sum as
a function of the multiset, as `scan`'s does.

## Consequences

- One intrinsic, `map_ranked`, beside `map`, `fold`, `scan`, `prescan`,
  and `fold_by`.  No grammar change; no change to existing primitives or
  to `series`.
- `stats.median` and `stats.quantile` become O(n log n) at unchanged
  values; the book's statistics page drops its sentence that they
  compare every value with every other.  `stats` gains `quantile_w`;
  its oracle gains the name with three arguments before the bag.  The
  module note's claim that every binding is written from `fold` widens
  to `fold` and `map_ranked`.
- Tie-aware ranks, cumulative shares, and midranks become expressible
  in one call, with no `assume { arranged }` claim.  The book's
  `series.rank` example over `desc r.temperature` (`views.md`) keeps its
  meaning; the page gains the tie-aware form beside it.
- The hand-built weighted quantile (a `scan` of cumulative counts, a
  sentinel, and a `bag.min`) is replaced by `stats.quantile_w`.
- **Tests that would pin it**, each once, at its layer:
  - Rejection rows in `expr_check`'s `(src, needle)` table: an optional
    key; a `text` key; a non-numeric or optional weight; a tupled mapper;
    `map_ranked` without completeness.
  - Corpus accept programs: a tie-aware rank over a tied key with no
    `arranged` claim (the `hottest` view), a midrank, and
    `stats.quantile_w`.
  - Runtime values: `below` and `through` on a bag with a three-way tie;
    `real` weights whose naive running sum rounds differently from the
    exact one; `quantile_w` at weight 1 against `quantile` on the same
    bags, and at weights `2, 0, 3` against `quantile` of the expanded
    bag; `invalid` on a negative weight and on total weight zero.
  - **Cost by size, not wall time**: a counter in the runtime's test
    build of key comparisons and of mapper and fold-mapper applications
    per evaluation.  `stats.quantile 0.5` over generated bags of 1,000
    and 4,000 values must stay within `c n log2 n` for a fixed small `c`
    (today it is quadratic, three passes of n² comparisons), and
    doubling `n` must not quadruple the count.  The same counter pins `stats.median`.

## Alternatives considered

1. **A native `quantile` builtin.**  Rejected: it fixes one statistic's
   interpolation rule in the language, and the next order statistic
   (a trimmed mean, a weighted median, a rank correlation) would need
   its own.
2. **Memoize or hoist only** (issue #179's first direction).  Kept as
   an evaluator property, but it cannot fix this: the per-value count
   depends on `v`, so nothing hoists, and memoizing the repeated passes
   leaves the cost quadratic.
3. **A sorted sequence type**, a list with indexing.  Rejected: bags
   are unordered, a list would be a new collection type reaching columns
   and lambdas, and positions among peers of distinguishable rows are
   not determined, so indexing a sort by key would carry the tie demand
   back in.
4. **An order-statistic selector**, `nth k key b`, the value at position
   `k`.  Rejected as the primitive: it serves selection only (not ranks,
   cumulative shares, or weights), needs its own out-of-range policy,
   and over rows whose value is not the key the element at a position
   among peers is undetermined, so it would demand tie-freedom.  It is
   one line over `map_ranked` if a library wants it.
5. **Positional rank under `scan`'s tie demand**, delivered to a mapper.
   Rejected: order statistics of measured values have ties, and
   `assume { arranged }` over them would be a false claim, with the
   stable sort a courtesy rather than a guarantee (typing reference
   section 5.4).
6. **One tie policy**, SQL's `RANK` (`below + 1`) only.  Rejected: it
   loses the highest position and the midrank, and the weighted quantile
   needs `through`.  Passing both ends lets the mapper choose, and costs
   one argument.
7. **A peer-inclusive scan**, `scan` with SQL's `RANGE` frame (every
   peer sees the fold over all elements up to its key), for the
   fold-admitting combiners.  Rejected as the primitive: its result is a
   separate bag, aligned with the fiber's rows by provenance only, so a
   function over a projected bag cannot pair it with the values.
   `map_ranked` over the fiber gives the same column.  A general
   combiner is Open question 2.
8. **The pair as a record**, `|place| |e|` with `place.below` and
   `place.through`.  Rejected for now: it introduces a checker-internal
   record type for one primitive, where two curried arguments need
   nothing new.

## Relation to `scan`, `prescan`, `fold_by`, and issue #180

`scan`, `prescan`, and `fold_by` depend on an arrangement and keep its
tie demand; `map_ranked` depends only on each key's place among the
others and carries none.  On a tie-free key the two agree (decision 7,
item 4).  `map_ranked` has no combiner argument, so issue #180 (function
combiners for `scan` and `prescan`) neither blocks nor is blocked by it:
the weight is always summed, a law-abiding row of the table, because a
peer-inclusive accumulation folds peers in no order and needs
commutativity and associativity, which only the table can promise.

## Open questions

1. **Real-valued weights in `stats`.**  Probability or survey weights
   have no expanded bag, and the candidate definitions differ (the
   inverted weighted CDF; interpolation at cumulative-weight midpoints;
   Hyndman and Fan's types generalized).  A `quantile_w` over `real`
   weights, and which definition it takes, waits for a use.
2. **Other peer-inclusive accumulators**: whether the weight's `+`
   generalizes to any fold-admitting row of the table (`<<`, `>>`, `or`,
   `and`), for example the largest value strictly below each key.  No
   use needs it now.
3. **Dense rank**, the number of distinct keys below.  Not expressible
   from `below` and `through`; it would need a second count.
4. **Sugar**: whether a library binds the common mappers (a tie-aware
   `rank`, `cume_dist`, a midrank) and under which module, `series` or a
   new one, and whether `series.rank` should then be defined from
   `map_ranked` on tie-free keys.
5. **Sharing a sort**: `stats.quantile` sorts once per order statistic
   it evaluates, three times, and the interquartile range six times.
   An evaluator could share the sort of one `(key, bag)` pair across calls within one
   evaluation; that is an optimization, not a language question.
