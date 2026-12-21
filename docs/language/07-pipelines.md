# Pipelines

A pipeline transforms one table into another.  In Mensura a pipeline is not a
separate construct: it is an ordinary expression of table type, built from the
one expression sublanguage of `06-expressions.md`.  Stages are function
applications composed left to right with the `|>` pipe, intermediate tables are
named with `let`, and several tables are combined by tupling them into a merge.
There is no special pipeline grammar; there is a set of table-valued
operations, catalogued here.

This document specifies those operations.  Each one is a pure function over
`Table<Qs, C>` (a table's qualifiers and content, see
`docs/decisions/0004-qualifier-mechanism.md`), and each is backed by a theorem
in the Lean formalization (`formal/Mensura/`), cited inline.  This round
specifies the **primitives** only; the familiar named forms (`mutate`,
`select`, `aggregate`, `group_by`-style forms, window functions,
`tagged_union`/`tagged_split`) are sugar over these and are deferred to a
follow-up, as are the streaming operations and the hosting of pipelines in
`transform`/`view` declarations.

The syntax shown is preliminary, like the rest of the language docs at this
stage; the design content is not.

## What a pipeline tracks

The point of typing pipelines is that a table carries more than its rows.  An
operation is read by what it does to the table's **content** and its
**qualifiers** (the two parts of `Table<Qs, C>`, ADR 0013), and the type
checker rejects a pipeline that would violate one of them:

- **Content** (`C`): the structure, namely the key columns and the
  non-key columns with their domains.  Reindexing moves columns between the
  key and the non-key part.
- **Cardinality** (table-scoped qualifier): how many nested rows share a key,
  **singletons** (`card <= 1`) or **bag** (`card 0..*`).  Operations
  transform it predictably, and some operations *demand* a particular
  cardinality (`pivot` wants `singletons`, at most one row per key).  The
  evidence behind the scalar is a set of **gradings**, column sets over
  which the table is known **functional** (at most one row per combination
  of values); `singletons` is derived as "some grading fits inside the
  current key" (ADR 0024), which is what makes the key moves invertible.
- **Totality** (column-scoped qualifier): whether each non-key value is
  known or may be missing (`Cell = Option`).  A value is total unless its
  type is marked `?` (ADR 0010); `lookup` makes its right columns
  optional, and the `??` discharge makes a column total again (ADR 0039).
- **Completeness** (table-scoped qualifier): whether a partition is fully
  present, that is, whether every key's bag has all of its rows.
  Completeness is what makes a per-bag fold faithful.  It is established
  (by a check, a source annotation, or a `registry` mechanism), cleared
  by a genuinely coarsening `demote` (the fact is about the current key;
  ADR 0035, whose decision 6 spares a coarsening along `exhaustive`
  axes), and consumed (by a reducing `map_bags`; ADR 0023).
- **Lineage** (table-scoped qualifier): the split ancestry that carries
  disjointness, specified in `08-lineage.md`.  Sampling and dependency, the
  two `std` qualifiers of ADR 0004 with no rules yet written, are deferred;
  this document notes where an operation imposes a qualifier-level
  precondition but does not re-specify propagation rules.

The qualifiers this document makes first-class are **cardinality**,
**totality**, and **completeness**: every operation below states how it
affects each one it changes.

## Composition

Three forms thread operations together, all from the expression sublanguage:

- **`|>`**, the pipe: `data |> op` applies `op` to `data`.  An op is an
  ordinary curried function, so a partially applied stage such as
  `lookup machines |_, r| (.id = r.machine)` is the `Table -> Table`
  value the pipe feeds.  The pipe is reversed application, `x |> g` means `g x`, so a stage
  may always be written either way; the equivalence and its two-class
  consequence are spelled out in `06-expressions.md` and recorded in
  `docs/decisions/0018-application-piping-equivalence.md`.  How the checker
  realizes that equivalence is `docs/toolkit/01-application-checking.md`.
- **`let`**, to name an intermediate table and reuse it (forking a pipeline is
  binding a table once and using it twice).
- **tuples**, to bring several tables together for a merge:
  `(train, test) |> union`.

The central guarantee is **split-safety**.  Every Tier A operation is
`SplitSafe` (`PreservesDisjoint` and `SplitInvariant`), and split-safe
operations are closed under composition (`SplitSafe.comp`, `Core/Defs.lean`).  So a
pipeline built only from Tier A operations commutes with a split: running it on
the whole table and running it on each side of a split and re-binding give the
same result.  That is the formal content of "no leakage between train and
test."  A Tier B operation breaks this: it drops the lineage fact, which must
then be re-established or assumed downstream.

## The primitives

Each entry gives the surface form, the parameters, the effect on **content**,
on **cardinality**, on **completeness** (and on **totality** where the
operation changes it), the Tier, and the backing theorem.
Throughout, lambdas are **key-first** (ADR 0015): `|k, r| ...` binds the key
`k` and a single value row `r`, `|k, b| ...` binds the key and the bag `b`
(a row whose cells are bags), `split`'s `|k|` binds the key alone, and
`|_, r|` ignores the key.  A bare column name (`machine`) is a reference to a
column of the current schema.

### `flat_map` - per-row transform

```
data |> flat_map |k, r| (.bmi = r.mass / r.height ^ 2.0)
```

The key-first lambda receives the key and one value row and returns a
**collection of value rows** (ADR 0015): a bare row or record keeps one,
and `(a, b, ...)` expands to several.  `()` is the row with no attributes,
the key alone, so a body never yields zero rows: a `flat_map` rewrites rows
and never removes one (ADR 0082).  Content: the output columns are those of
the returned rows; the key is preserved.  Cardinality: the maximum
collection size, so a body that returns one row preserves per-key
cardinality and a body that may return two or more yields `bag`.
Completeness: preserved.  Every key stays present, so the rectangle of
`unpivot` carries (`flatMap_exhaustive`).  Tier A (`flatMap_splitSafe`).

A returned record may spread the row to keep the columns it does not
rewrite: `flat_map |k, r| (.celsius = r.kelvin - 273.15, ...r)` adds one
column and keeps every other, and `(.value = r.value * 2.0, ...r)` replaces
`value` in place.  The spread elaborates to an ordinary record body before
the rule above applies, so it adds nothing to the algebra
(`docs/decisions/0043-record-spread.md`).

### `filter` - keep the rows that meet a predicate

```
data |> filter |k, r| r.status == "degraded"
```

The key-first lambda receives the key and one value row and returns a
known `bool`; a row is kept when it is `true` (ADR 0082).  A predicate that
may be missing or invalid is an error until it states what that decides
(`?? false`, `!! false`), so a missing value never decides a row.  Content,
key, and cardinality: the input's, with every column the predicate guards
total on the kept rows (`filter |_, r| not (r.x is missing)` makes `x`
total).  Completeness: preserved, since a complete fiber filtered is the
whole of what is kept.  The rectangle does not carry, since a filter can
empty one name of a fiber.  It is the formal `filter`, a `flatMap` whose
body yields the row or nothing.  Tier A (`filter_splitSafe`).

A predicate reads one row, so it applies to a `bag` row by row.  A
condition on a whole group reduces first: `map_bags` computes the group's
value, and a `filter` over that result, or over the rows a `lookup` gave
it, keeps what meets it.

### `map_bags` - per-key whole-bag transform

```
data |> map_bags |k, b| (.total = bag.sum b.credits)
```

The key-first lambda receives the key and the **fiber** `b`, the bag of rows
at that key (ADR 0031).  Member access on it is projection, defined by
`b.x == map (|r| r.x) b`, so `b.credits` is the bag of `credits` across the
rows at the key, reduced here by `bag.sum`; `#b` is the group's row count, and
a reduction's mapper over `b` itself sees a whole row.  Empty
bags are skipped, so the lambda always sees a non-empty bag.  Content: the
output columns are those of
the return.  Cardinality: **inferred from the return** - returning a single
record yields `singletons` (one row per key, the `aggregate` shape, and it is
what later lets `pivot` satisfy its `singletons` precondition); returning a
bag yields `bag` (the window shape: one output row per input row).
Completeness: **demanded by the reducing shape**
(`docs/decisions/0023-completeness-consumed-by-the-reducer.md`): a body that
folds each key's bag to a single record is silently wrong on a partial bag,
so it consumes the completeness obligation.  The fact itself is carried
through the operation: every body expressible today emits at least one
output row per present fiber (the aggregate shape folds a non-empty bag to
one record, the window shape emits one row per input row), so a key present
before the operation is present after it.  That carry-through is a property
of the current body language, not of `map_bags` in general (see the open
questions).  Over a `singletons` input the
obligation discharges trivially, since a present key's single row is the
identity's whole fiber (`fiberCompleteWrt_of_functional`); the demand bites
only where a present key's bag can be partial, that is, on a `bag` input.  A
window-shaped return demands the same fact when its scan's combiner is
fold-admitting, because such a scan contains its reduction: its last row is
the fold, and every row folds a prefix (ADR 0037 decision 5).  The keep
combiners demand nothing: one output row per input row relating *present*
rows is faithful on a partial bag.  Tier A (`fiberMap_splitSafe`).

Window-style returns (a bag, one row per input row, such as a running total or
a rank) additionally require an **ordering** within the bag.  That ordering is
named at the operator, by a `scan`'s key argument, and needs no qualifier fact:
what a window orders is a single fiber, and a `split` routes a key's whole bag
to one side, so the order is established locally
(`Mensura.scanFiber_splitSafe`, ADR 0029 Stage 2).  Split-safety therefore
holds regardless, and `rank`/`cumsum` are well-defined because the call site
supplies the order rather than because the store carries one.

A window-shaped return keeps the fiber's other columns by spreading it:
since `b.x` is projection, `...b` expands to one bag-valued field per
column, so `(.running = series.cumsum (|r| r.energy) (|r| r.taken_at) b,
...b)` is the running total beside every original column, one row per
input row.  An aggregate-shaped return cannot spread `b`: its fields would
be a mix of aggregates and window values, which stays an error.  Keeping a
column that is constant within the bag needs a reducer that demands that
agreement, a separate design (`docs/decisions/0043-record-spread.md`).  A
return may not name a key column, which rules out `...k` here as it does in
`flat_map`.

### `promote` / `demote` - rekeying

Reindexing is one idea with two directions: move a column into the key, or move
one out.  The direction fixes the Tier.

```
data |> promote machine      // move the `machine` column into the key
data |> demote course       // move `course` out of the key
```

Cardinality at the key moves is **key-graded** (ADR 0024): the gradings are
facts about the flat table, indifferent to which columns currently form the
key, so a key move changes the key, leaves the gradings untouched, and
re-derives the scalar from the subset check.  That is what makes the pair
truly inverse: `promote c |> demote c` and `demote c |>
promote c` both restore the source cardinality (`demote_promote`,
`promote_demote`).  The content-identity stage (`assume`) carries the
gradings; every other operation resets them
to match its own output cardinality until its transport rule is mechanized.

**`promote cols`** promotes non-key column(s) into the key.  Content: the
named columns join the key.  Cardinality: derived from the gradings; a
`singletons` input stays `singletons` (`promote_functional`), and a `bag`
whose grading fits inside the grown key promotes to `singletons`.
Completeness: re-derived from the graded cardinality
(`docs/decisions/0035-completeness-cleared-by-demote.md`): `Complete` at
a graded `singletons` result, preserved at a `bag` result (a whole fiber
partitions into whole sub-fibers).  Tier A (`promote_splitSafe`).

**`demote cols`** drops key component(s) into the non-key part.
Content: the named key columns become ordinary columns.  Cardinality: derived
from the gradings; on a genuine coarsening no grading fits the retained key,
so per-key cardinality **grows** (the result is `bag` over the coarser key
unless a following `map_bags` reduces it), while an exact round trip
re-derives `singletons`.  Completeness: re-derived from the graded
cardinality, never demanded
(`docs/decisions/0023-completeness-consumed-by-the-reducer.md`,
`docs/decisions/0035-completeness-cleared-by-demote.md`): an exact round
trip is graded `singletons` and stays `Complete`, while a genuine
coarsening **clears** the fact, since merging fibers turns an absent fine
key into a gap inside a coarse fiber (ADR 0035's fiber-gap
counterexample).  The one exception is a **rectangular** coarsening: when
every demoted column is an `exhaustive` axis (section 6.6, ADR 0020) the
gaps it would create are ruled out by construction, so the fact survives
(`Mensura.demote_fiberCompleteWrt_of_exhaustive`, ADR 0035 decision 6).
A
`demote` with no downstream reducer is admitted on its own (a possibly
partial bag is an honest rekey); a reducer over the coarsened bag
establishes the fact after the `demote`.  Tier B on the lineage break
alone (`demote_not_preservesDisjoint`).

**The empty key.**  `demote` may name every key column
(`docs/decisions/0067-keyless-tables.md`).  The result is **keyless**:
its key has no columns and one value, so the table has one fiber, and
the rules above apply unchanged.  A genuine coarsening gives a `bag` at
the empty key, not complete, so a reducing `map_bags` needs
`assume { complete }` after the `demote`, which claims the table holds
every row of the population the statistic is about.  The reducer runs
once over the whole table and gives at most one row, a keyless
`singletons` table; over an **empty** input the one fiber is absent, so
it runs not at all and gives **no row**, not a row of missing values (a
count over an empty table is no row rather than `0`).

```
orders |> demote id
       |> assume { complete }
       |> map_bags |_, b| (.mean_amount = stats.mean b.amount)
```

### `group_by` - state the target key

`group_by c1 c2 ...` names the key the table should have, rather than
the columns that move (`docs/decisions/0084-group-by-states-the-target-key.md`).
It is a derived form: the checker computes the move from the input's
key, `demote` of the key columns the target leaves out, then `promote`
of the attributes it names, and checks those stages; when one of the
two moves nothing, the stage is the other alone.  Every rule above, and
every diagnostic, is the derived stages'.  `group_by ()` is the empty
key.

```
readings |> group_by machine      // key (machine, taken_at) -> (machine)
orders   |> group_by ()           // any key -> the empty key
readings |> group_by machine taken_at status   // promote status
readings |> group_by status       // demote machine taken_at, then promote status
```

The kept key columns keep their order, and promoted columns follow in
the order written.  A target equal to the current key is an error, as
is a name that is not a column or is written twice, and a computed key
such as `group_by (r.x + 1)`: compute the column in a `flat_map`, then
group by it.

### `lookup` / `lookup_total` - join a fixed table

```
readings |> lookup machines |_, r| (.id = r.machine)
```

Joins the current table against a fixed right table; the key-first lambda
maps the current row (key `k`, value `r`) to the right table's key, as a
labelled record naming exactly the right table's key fields, matched by
name; a unit reference is the record of its unit's key, and the bare
single value is not accepted
(`docs/decisions/0051-lookup-keys-are-labelled-records.md`).  Content: the
right table's non-key columns are added.
Cardinality: preserved when the right table is functional (`singletons`); a
right table with several rows per key multiplies them in, raising the bound
to `bag`.  Totality:
`lookup` makes the added right columns **optional**, since an unmatched left
row is kept with them missing; `lookup_total` adds no optionality, and
requires every left row to match: an unmatched row is an evaluation error
naming the right table and the key, which drops the view's whole output
(`docs/decisions/0065-lookup-total-requires-a-match.md`).  A lookup meant
to keep only the matching rows is `lookup` followed by a narrowing
`filter` (`filter |_, r| not (r.c is missing)`).  The checker keeps
`lookup_total`'s facts conservative: it does not carry `exhaustive`.
Completeness: preserved on the left when the right table is
`singletons`; against a `bag`, the result is complete only when both sides'
fibers are whole (complete, or `singletons`), since a partial right bag
leaves holes in every fiber that gathers it.  Tier A
(`lookup_splitSafe`, `lookupTotal_splitSafe`).

**Into a keyless table** (a keyless view, or a store of a unit with no
fields), a lookup takes the table alone, with no key function: there is
no key to compute (`docs/decisions/0067-keyless-tables.md` decision 4).

```
orders |> lookup_total mean_amount
       |> flat_map |_, r| (.gap = r.amount - r.mean_amount)
```

Every left row matches the one fiber: into a keyless `singletons` table
it gets the one row's columns (`lookup` leaves them missing on every
row when the table is empty, and `lookup_total` then fails the view),
and into a keyless `bag` it is paired with every row, raising the bound
to `bag`.  One argument against a keyed table, or a key function
against a keyless one, is rejected.  The lookup carries no key field,
so it is never aligned with a split: a statistic used in a part of a
partition must come from a part that flows into it
(`10-views.md`).

### `split` / `union` - partition and merge

```
let (train, test) = data |> split |k| hash k < threshold
let full          = (train, test) |> union
```

**`split |k| pred`** routes each *entity* (each key) wholly to one side of a
pair according to a predicate over the key, never cutting a key's rows apart.
The two halves are disjoint by construction.  Content: unchanged on both sides.
Cardinality: unchanged.  Completeness: each side is complete over the keys it
keeps.  Tier A (`split_disjoint`; `union_split` shows `union` undoes it).

**`(a, b) |> union`** is the multiset union of two tables of the same schema at
each key.  It is **total**: it has no disjointness precondition, and it is
always split-safe and associative/commutative (`bind_comm`, `bind_assoc`).
Content: unchanged.  Cardinality: binding **disjoint** inputs preserves
`singletons`; binding **overlapping** inputs may push an entity above one row,
raising the bound to `bag`.  That lost guarantee is the only thing disjointness
buys; it is not required for the operation to be defined or safe.  Completeness:
the union is complete over a key iff both inputs are.  Tier A.

Disjointness itself (the precondition for *not* leaking across a split) is a
lineage-qualifier matter, tracked in `Qs`, not an algebra precondition on
`union`.  How that fact is established, propagated, demanded, and assumed is
specified in `08-lineage.md`.

### `unpivot` / `pivot` - reshape long and wide

```
wide |> unpivot metric reading    // long, keyed by (..., metric)
long |> pivot metric reading      // wide form
```

The ratified surface is `docs/decisions/0016-reshape-surface.md` as amended
by `docs/decisions/0020-reshape-as-a-true-inverse-pair.md`: `unpivot name
value` names the new key and value columns explicitly and folds **all**
attribute columns (excluding a column is upstream projection), and
`pivot name value` spreads an enum **key** column.  The pair is designed
to be truly inverse; feature coverage comes from composing with the other
primitives.

**`unpivot name value`** turns the value columns (which must share one
domain) into rows, spreading the column *name* into the key.  Content: the
names move into a new `enum` key column, the values into a single column.
**A missing cell yields no row**, so the value column is total by
construction.  Cardinality: preserved.  Completeness: establishes
`exhaustive(name)` exactly when every folded column is total.  Tier A
(`unpivotDrop_splitSafe`).

**`pivot name value`** is the inverse: it gathers, for each residual key,
the values indexed by the `name` key column into one wide row.  `name` in
attribute position is rejected (promote it with `promote` first).  It is
admissible exactly when the input is `singletons` with `value` as its only
attribute, and it consumes **no completeness fact**: an absent
(key, variant) row becomes a missing cell, and the spread columns are total
iff `exhaustive(name)` holds and the value column is total.  Not
split-invariant, so lineage is dropped.  Tier B (`pivot_not_splitInvariant`,
`pivot_total_of_exhaustive`).

The pair is mutually inverse on functional, minimal tables
(`pivot_unpivotDrop`, `unpivotDrop_pivot`): value-missing in the wide table
and row-absent in the long table carry the same information, so a sparse
long table round-trips as it is, with no discharge and no `assume`.

So `pivot` is where cardinality tracking pays off directly: it type-checks
only when each cell it spreads is known to hold at most one value, which
the long form's key discipline provides.

**The empty key on the wide side.**  `pivot name value` over a table
keyed by `name` alone gives a keyless table: one wide row, or none when
the input is empty.  `unpivot name value` over a keyless table gives a
table keyed by `name` alone, one row per cell that is not missing.  The
pair stays inverse, since the empty key is a residual key
(`docs/decisions/0067-keyless-tables.md` decision 3).  This is how a set
of named scalar answers is written as `name, value` rows:

```
view answers {
  stats_row |> unpivot name value
}
```

where `stats_row` is a keyless view whose columns, of one domain, are
the answers.

### `window` - replicate rows onto a time grid

```
readings |> window w taken_at (15.0 * si.minute) (5.0 * si.minute)
```

`window w p size stride` replicates each row into every window that
contains its point `p`, adding the window's start as a fresh key column
`w` carrying `p`'s domain (ADR 0037 decision 1).  Unlike every other
column argument in the algebra, `w` names a column the operation
*creates*, so it must not already exist; `p` must, and it stays wherever
it was, key or attribute.

**Window starts lie on the stride grid anchored at the domain's zero**
(the epoch for an `instant`, ADR 0036 decision 5), so placement is
deterministic with no declaration and no data dependence: a row with
point `p` lands in every window `w` with `w <= p < w + size`.  Tumbling
windows are not a second operation, they are `stride == size`.  When
`stride` divides `size` a row lands in exactly `size / stride` windows;
`stride > size` leaves gaps, and a row whose point falls in one lands in
no window at all, which is legal and occasionally wanted.

**A window containing no rows does not appear in the output.**  `window`
replicates rows, and with no row there is nothing to replicate, so an
empty window is represented by absence.  Materializing one is
rectangularization, not windowing (ADR 0038).

`size` and `stride` are const expressions of type `diff(domain(p))`
(ADR 0037 decision 3): `time[real]` for an `instant` point, `int` for an
`int` point, both positive and, for an instant, a whole number of
milliseconds.  `15 * si.minute` and `15.0 * si.minute` are the same
duration: the integer literal reads as `real` beside one (ADR 0074).
`date` points wait on
`diff(date)` (ADR 0036 decision 4), and count-based windows over a rank
need no special case, being windows over an `int` point.

Properties.  **Content**: `w` joins the key with `p`'s domain.
**Cardinality and gradings**: extended, not reset.  The replication is
injective on (input identity, `w`), so a `singletons` table at key `K`
is `singletons` at `K + {w}`, a `bag` stays a `bag`, and each grading `G`
becomes `G + {w}` (`window_functional`).  That extension is the reason
the fact is tracked: it keeps a downstream scan's tie-freedom derivable
inside a window fiber, so `window` then `demote p` then a scan needs no
`assume { arranged }`, exactly as it needs none without the window.
**Completeness and lineage**: no new rules, since the operation is
specified as a replicating `flat_map` followed by `promote w` and
transports facts as those two do.  Tier A by that same construction
(`window_splitSafe`).

The checker also records a **windowing fact**: `w` windows `p` at this
extent and stride, over a source whose intake contract it inherits.  It
is the sibling of `unpivot`'s `exhaustive(axis)`, established by the
operation's construction and consumed downstream by `closed`
(`13-registries.md`, ADR 0037 decision 4).

### `closed` - keep the windows that can no longer change

```
readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute)
         |> demote taken_at
         |> closed
         |> map_bags |k, b| (.peak = bag.max b.temperature)
```

`closed` drops every window that is still open and **establishes
completeness** at the current key on the survivors (ADR 0037 decision 4).
It is not a new qualifier: it is a new *establishment mechanism* for the
existing completeness fact, joining `assume`, the registry rule, and the
exhaustive-axis rule.

**Why the stage exists: two completenesses, not one.**  A `lateness`
contract gives a *bounded* fact, that nothing will ever arrive below
`watermark - lateness` in this grain.  A reducing `map_bags` demands an
*absolute* one, that this fiber is everything there will ever be
(ADR 0023).  The bounded fact becomes the absolute one only on a fiber
whose whole span lies below the bound, and the only fibers with a finite
span are windows, so `closed` is where the conversion happens.  There is
no such point without a window: `readings |> demote taken_at` is one bag
per machine whose `bag.max` tomorrow's reading can still raise, forever,
which is why no mechanism establishes completeness there and no contract,
however strict, would change that.  A zero bound (`13-registries.md`,
ADR 0041 decision 5) narrows the frontier to its minimum, one open window
per grain under tumbling windows, and does not remove it.

The establishment is mechanism-grade rather than a claim.  The windowing
fact supplies `size` and the source's `lateness` declaration supplies the
bound, both enforced at the intake, so "no row of this window can still
arrive" is a theorem about the intake rather than something the author
asserts.  A window survives when

```
w + size + lateness <= watermark
```

against the watermark of **that row's grain** (the declared key minus the
contracted column, ADR 0041), so a machine whose gateway is behind does
not have its windows closed by a faster machine's traffic.

`closed` is a checked stage rather than a new algebra primitive, and it
**drops** rows instead of claiming over them, because an open window is
not an error, it is a window whose answer does not exist yet.  Its absence from the output is
the honest representation, and it is what makes the design refresh-ready:
**closed windows are final** (`closedWindow_stable`), so rerunning after
further ingestion adds newly closed windows and never changes one already
emitted.

**`closed` against `assume { complete }`.**  The two spellings differ by
one line, and both type-check:

```mensura
view final_peaks {
  readings |> window w taken_at (1.0 * si.day) (1.0 * si.day)
           |> demote taken_at
           |> closed
           |> map_bags |k, b| (.peak = bag.max b.temperature)
}

view peaks_so_far {
  readings |> window w taken_at (1.0 * si.day) (1.0 * si.day)
           |> demote taken_at
           |> assume { complete }
           |> map_bags |k, b| (.peak = bag.max b.temperature)
}
```

With a machine's watermark at today 14:30, `final_peaks` omits today's row
and `peaks_so_far` emits it holding the peak of a half-finished day.  Run
both again at 18:00 over the same program and a grown registry:
`final_peaks` is byte-identical (today is still open, every earlier day
was already final), while `peaks_so_far` reports a different `.peak` for
the same key, with nothing in the row saying that it moved or that it will
move again.  Note what is and is not wrong there: every past row of
`peaks_so_far` is right, and only its newest row is a number the data does
not yet fix.  The claim is a claim about the *whole table*, so one open
window is enough to make it false, and a view row that changes between
runs is the temporal form of reading a value that is not determined yet.

So the two are not a strong mechanism and a weak one.  They are different
statements, one of which is false here, which is why the fallback named
below is for a source with no `lateness` contract to close against rather
than a way to keep the frontier row.

Four demands, each with a diagnostic naming its fix:

- a window column in the current key, carrying a live windowing fact;
- its point demoted **into the fiber**, since a window is only whole once
  its points are grouped into it;
- a `lateness` contract on that point.  Without one there is no
  mechanism, and the author falls back to `assume { complete }`, locally
  and visibly, as ever;
- the contract's **watermark grain** still in the key, since a row can
  only be measured against the producer it came from.

What the fact does and does not say: `closed` re-establishes exactly the
*arrival*-completeness a registry gives at its own key, transported to
the window key.  Whether a device's silence was a genuinely absent
reading or a reading lost before the intake is a deployment property
outside the type system, the same boundary `13-registries.md` draws.

What clears it: nothing new.  Tier A preserves it, and a further genuine
coarsening (`demote w`) clears it, ADR 0035 unchanged.

A machine that has stopped reporting never advances its own watermark, so
its last windows would never close on the data alone.  That is what the
declared **closure floor** is for (`13-registries.md`): it raises every
grain's effective watermark, so silence becomes observable rather than
indefinite.

**Reporting the frontier is a gap, not a policy.**  The dashboard that
wants "the peak so far today" is asking something legitimate that neither
spelling above answers: `closed` withholds the row and
`assume { complete }` misreports it.  What that query needs is `closed`'s
dual, a reduction over the *open* windows that carries the bound it was
computed over, so the row is visibly provisional and a consumer can see
how provisional.  That is establishable rather than claimed, since the
effective watermark is already read once per run and could be exposed as a
column, which is why the direction is recorded as an open question on
ADR 0037 rather than left to each program to improvise with an `assume`.
Until it lands, a provisional aggregate is spelled with a visible claim
and read as provisional by the human, not by the checker.

### `last` - the last row per group

```
vibrations |> assume { arranged } |> last sampled_at
```

`last p` keeps, per fiber, the row whose point `p` is maximal: the last
row of the fiber arranged by `p` (ADR 0037 decision 7).  The name is
relative to the arrangement, not to time (ADR 0044): the point may be any
orderable column, so `last taken_at` is the newest row and
`last (score, taken_at)` the highest-scoring one, the latest among equal
scores: a parenthesized point is compared lexicographically, its later
columns the tie order (ADR 0078).  It is a **reduction**, fiber-to-row, so the result
is `singletons` at the current key with `p` an ordinary total attribute,
and it sits on the reducing side of the line: it demands both facts the
ordered vocabulary demands, with no special case.

- **Tie-freedom** of `p`, because the argmax of a tied key is not
  determined.  Discharged when the point's columns with the key columns
  contain a grading or cover every column, or claimed with
  `assume { arranged }`, exactly as for a scan.
- **Completeness** at the current key, because a partial bag's last row is
  silently wrong, the same demand a reducing `map_bags` makes.

**`p` must already be an attribute.**  A key-borne point is rejected, with
the fix named: write the coarsening out, and the claim lands where it
bites.

```mensura
readings |> demote taken_at |> assume { complete } |> last taken_at
```

Fusing the `demote` into the operation would leave the completeness demand
with nowhere to stand: a claim before it would sit at the fine key, which
a coarsening forfeits, and a claim after it would come too late for the
fold that needed it.

The two source shapes give the two honest cases.  Over an entity-keyed bag
registry nothing coarsens, so completeness holds by mechanism and only
tie-freedom is claimed; over a history keyed by `(entity, time)` the
grading discharges tie-freedom and the coarsening's completeness is
claimed.  After `closed`, both discharge by mechanism and neither claim is
needed.

**The oldest row is the same operation at the dual order.**  The point
takes the `desc` marker, exactly as a scan's order key does, so
`last (desc p)` keeps the row whose point is *minimal*:

```mensura
readings |> demote taken_at |> assume { complete } |> last (desc taken_at)
```

Nothing in the demands moves, because the dual of a total order is total
and the dual of an injective key is injective: totality and tie-freedom
discharge by the same rules, and ties resolve the same way at the dual
order (the earlier row).  The parentheses are load-bearing:
`last desc taken_at` is two arguments, not a marked one.  There is no
`earliest`, since direction is already a marker and a dual name per
point-reduction would double the vocabulary (ADR 0037 decision 7,
direction settled).  None is missed: the last row of the descending
arrangement is the oldest, so the marked spelling reads as what it does.

### `dense` - complete the window grid

```
readings |> window w taken_at (15.0 * si.minute) (15.0 * si.minute)
         |> demote taken_at
         |> closed
         |> map_bags |k, b| (.n = #b, .peak = bag.max b.temperature)
         |> dense w machines activated
```

`dense w population bound` adds one row per population entity per closed
grid slot that produced none, and **establishes completeness** at the
current key (ADR 0038).  A window holding no row is absence (`window`
above), which is right for the operation and leaves "how many intervals
did this machine report nothing" unanswerable, because the intervals in
question are not rows.  Worse, it fails quietly: `#b` never yields zero
in a windowed view, so a filter meant to find sparse windows omits the
sparsest ones.

**It runs after the reduction, which inverts the obvious design and keeps
its conclusion.**  Materializing the empty fibers first and letting the
reduction handle them would break the guarantee that `map_bags` skips
empty bags (ADR 0029 decision 4): every reducing lambda would have to be
total on nothing, `bag.min` and `bag.max` would stop working, and the
accumulator's optionality would surface in every surface type.  Filling
reduced rows preserves all three and computes the same table
(`dense_fiberMap_foldFiber`).  The conclusion that matters survives
either way: **a filled row is a reduced row**, so `n = 0` says zero
readings were reduced, not that a placeholder reading was invented and
counted.

**Four things fix the grid, and two of them are policy that is never
inferred.**  The stride and the origin come from the `window` stage and
the domain's zero; the upper bound is closedness, so the stage runs after
`closed` and inherits its bound, because filling past the watermark would
declare a future that has not happened confirmed empty.  The other two
are arguments:

- **the population**, the store whose rows say which entities should have
  windows.  It cannot be inferred from the windowed bag, which by
  construction knows nothing of an entity that never sent a row, and that
  entity is the case the stage exists to expose.  It must be `singletons`
  and keyed like the windowed rows without the window column, either
  directly or through one unit reference: rows keyed by `sensor.plant`,
  `sensor.serial` beside `w` match a population keyed by `plant`,
  `serial`, since the dotted columns are the referenced unit's key
  (`docs/decisions/0049-the-bridged-demonstration.md` decision 4);
- **the per-entity lower bound**, a total column of that store in the
  window column's domain.  Each entity's first slot is the smallest grid
  multiple at or above its bound: the slot *containing* the bound is
  excluded deliberately, since part of it precedes the entity's history,
  and a zero filled into it would read as silence where the truth is that
  the entity did not yet exist.  Inferring this from the earliest observed
  window would make an entity offline on day one indistinguishable from
  one not yet installed.

**Fill values come from the combiner's identity, and the rest go
optional.**  A column whose defining expression is a *single* fold at a
combiner carrying an identity (`#b`, `bag.sum b.x`, a written-out `fold`)
fills with that identity and stays total.  Every other column, compound
expressions included, becomes optional and is absent on a filled row:
there is no maximum of nothing, so `bag.max b.temperature` is
`temperature[real]` before this stage and `temperature[real]?` after it.
That is where the information lives: an absent `peak` says no readings, a
present low `peak` says cold readings, and without the stage those are
the same row shape.  A ratio is the worked non-example:
`(bag.sum b.v) / #b` is two folds joined by a division, no
single combiner produced it, and filling its parts would compute
`0 / 0.0`, so the column is optional and honestly absent.  Note the trap
in the decomposed spelling: `.sum` and `.n` each fill with a *total*
zero, so recombining them downstream divides zero by zero on the first
filled row, and ADR 0039's lifting cannot save what is not optional.
The checker cannot tell a stored count is non-zero, so that division is
`real!` (ADR 0056 decision 6) and needs a `!!` saying what a filled row
means.  Compute the ratio upstream of `dense`, or let the consumer read
`.n = 0`.

Properties.  **Content**: unchanged, except that the no-identity columns
become optional.  **Cardinality**: `singletons` in and `singletons` out;
a bag input is rejected, since the grid is one row per (entity, slot) and
there is nothing to fill before the reduction.  **Completeness**:
established, mechanism-grade, the mechanism being the grid enumeration
itself.  **Rectangularity**: recorded beside it, and consumed by exactly
one rule, below.  Tier A (`dense_idem`, `dense_stable_of_closed`).

**The fact survives one `demote`, and only that one.**  The motivating
query reduces the grid at the entity key:

```mensura
view silence_per_machine {
  readings |> window w taken_at (1.0 * si.day) (1.0 * si.day)
           |> demote taken_at
           |> closed
           |> map_bags |k, b| (.n = #b)
           |> dense w machines activated
           |> demote w
           |> map_bags |k, b| (.silent = fold `+` (|r| if r.n == 0 then 1 else 0) b)
}
```

The reducing fold demands completeness at `{machine_id}`, and `demote w`
is a genuine coarsening, which clears the fact.  Here it re-derives it
instead: the coarse fiber is the whole rectangle between the entity's
bound and the closed bound, so nothing is missing from the bag being
folded (`demote_fiberCompleteWrt_dense`).  This is the one place a
genuinely coarsening `demote` re-establishes completeness from a checked
fact, beside the `exhaustive`-axis rule, and it is sound only over a
window grid: the stride is a compile-time constant, the origin is fixed,
and closedness bounds the run above, so "are these values a contiguous
run" is a finite question with an answer.  Over a raw order key it is
not, which is why `dense` is not the general `resample` and why that
stage stays deferred.

The count is honest about time in the same way `closed` is: it counts
silent intervals *as of the closed bound*, and because filled rows are
final, reruns only ever grow it.

A **fill policy** that narrows an optional column back to total
(carry-forward being the obvious one) is deferred: it is strictly
additive and wants a consumer.

## Completeness: establish, clear, consume

Two operations are Tier B: **`demote`** and **`pivot`**.  Both change
the key and drop the lineage fact, and that lineage break is all their Tier
means.  Neither demands completeness: `pivot`'s former obligation is
dissolved by ADR 0020 (an absent row becomes a missing cell, and
`exhaustive` decides the spread columns' totality instead), and
`demote`'s is moved by
`docs/decisions/0023-completeness-consumed-by-the-reducer.md` to the
operation whose result is silently wrong without it: a **reducing
`map_bags`** (the aggregate shape) consumes the fact.  Here *consume*
names the demand: the consuming operation is the one that is rejected
when the fact is absent, the one whose obligation an establishment step
discharges.  It does not by itself say what happens to the fact past the
operation; that is stated per operation (for the reducer, see the
`map_bags` entry and the open questions).  The fact itself
does not survive the coarsening
(`docs/decisions/0035-completeness-cleared-by-demote.md`): completeness
is about the *current* key, an absent fine key becomes a gap inside a
coarse fiber, so a genuine `demote` clears the qualifier and the
establishment step belongs after it.  A coarsening along `exhaustive`
axes is not genuine in that sense and keeps the fact (ADR 0035 decision
6); a coarsening of a window column whose grid `dense` completed keeps it
for the same kind of reason (ADR 0038 decision 4).  A coarsening back
to a key the fact was established at keeps it too
(`docs/decisions/0083-completeness-at-a-coarser-key.md`): established
before a `promote`, the fact survives the `promote`, a reducer at the
finer key, and the `demote` back, since the rows were whole at that key.
Those three are the only cases where a reducer below the establishing key
needs no discharge.  Over a `singletons` input the
reducer's obligation discharges trivially, so the ordinary aggregation
over a plain store stays ceremony-free.  The M1 surface for establishing
and consuming the fact is ratified in
`docs/decisions/0017-completeness-establish-consume.md` (as amended by
ADR 0023 and `docs/decisions/0063-retire-completeness-check.md`): the
`assume { complete }` stage.  `registry`-by-mechanism completeness
landed with M4 (`13-registries.md`, ADR 0033 as amended by ADR 0035);
the `@complete_over` annotation stays deferred with its family.
Completeness is established in one of four ways:

- **mechanism**: a `registry` source is complete by construction at its
  **own declared key** (overview pillar 7, `13-registries.md`), so a
  reducer at that key needs no discharge at all.  The fact is established
  at the source, whatever the registry's cardinality: trivially on a
  `singletons` registry, contentfully on an `attr*` one, where it pins
  the full set of observations per entity.  It does not survive a
  coarsening: recording every observation received is not receiving
  every observation that happened, so a reduction below the registry's
  key discharges its own obligation there.

  ```
  events                            // an attr* registry keyed by Machine
  |> map_bags |k, b| (.n = #b)
  ```

- **`closed`**, which converts a `lateness` contract's bounded fact (that
  nothing will ever arrive below `watermark - lateness`) into the absolute
  one a reducer needs, on the windows whose whole span lies below that
  bound (ADR 0037 decision 4).  Mechanism-grade rather than a claim: the
  extent comes from the `window` stage and the bound from an enforced
  declaration, so "no row of this window can still arrive" is a theorem
  about the intake.

- **`dense`**, which materializes the grid slots the reduction produced no
  row for, so completeness holds by enumeration (ADR 0038 decision 4).
  The one establishment whose fact also survives a coarsening `demote` of
  the window column, for the reason the `dense` entry above gives.

- **`@complete_over(col)`** on a source store, establishing the fact globally so
  no per-use check is needed.  This is an annotation; its surface lands with
  the annotation family (`@audited`, `@versioned`, ...), so this document names
  it but does not fix its grammar.

`assume { complete }` remains the escape hatch: it admits the reducer by
fiat, locally and visibly, when no mechanism establishes the fact.  The
fact must hold where the reducer runs, so the claim sits ahead of it and
after any intervening `demote`, whose coarsening would forfeit it.

## Cardinality, totality, and the type

Two orthogonal qualifiers are threaded by every operation above:
**cardinality** (table-scoped: how many rows share a key, `singletons` or
`bag`) and **totality** (column-scoped: whether a value is known or may be
missing, `Cell = Option`).
The rules that consume them are stated in `06-expressions.md`: a scalar
operator requires a **single known value** (`card 1` and not missing);
reduction brings a many-row bag down to one value (`fold` is the primitive,
`scan` is its ordered sibling, `#` counts, `in` tests membership, and the
named reductions and windows are `bag` and `series` module
bindings such as `bag.sum` and `series.cumsum`, with `mean` derived as
`bag.sum b.x / #b`; ADR 0031); and a missing value propagates
through the scalar operators and is made known by the `??` discharge
(ADR 0039).  At the pipeline
level `pivot` is
admitted only at `singletons` (at most one row per key).
ADR 0010 settles the total/optional axis and its `?` marker; how
`singletons` / `bag` (and the derived `exhaustive`) are written in a type
stays the content/types document's job.  This document specifies how each operation
*changes* these properties and where one is *demanded*, and leans on inference
for the rest.

## Qualifiers and purity

Sampling, dependency, and lineage propagate through every operation by the rule
combinators of ADR 0004; this document does not re-state those rules per
operation.  Two qualifier-level preconditions are worth flagging because they
sit next to operations here: window-shaped `map_bags` returns need an ordering
from the dependency qualifier, and leak-free use of `union` is governed by the
lineage qualifier (disjointness, specified in `08-lineage.md`), not by the
algebra.

Every operation is pure and lazy, as everything in the expression sublanguage
is.  A pipeline is a description of a table; the hosting site
(`view`/`registry`/`store`/endpoint) decides when it runs.

## Worked examples

**Summarize by an attribute (Tier A throughout).**

```
readings
|> promote machine
|> map_bags |k, b| (.temp_mean = bag.sum b.temperature / #b, .temp_max = bag.max b.temperature)
```

`promote` adds `machine` to the key (content: key grows; cardinality and
completeness preserved); `map_bags` reduces each bag to one record, so the
result is **singletons** per `(…, machine)` key.  All Tier A, so it composes
safely; it type-checks.

**Coarsen the key, then reduce (cleared, established, consumed).**

```
enrollments
|> demote course
|> assume { complete }
|> map_bags |k, b| (.total_credits = bag.sum b.credits)
```

`demote course` coarsens the key (dropping `course` makes the table `bag`
over `student`) and **forfeits** any completeness fact along the way
(ADR 0035); the claim **establishes** the fact at the key the fold runs
over; the reducing `map_bags` **consumes** it and brings the table back
to **singletons** per student.  It type-checks because the obligation was
discharged where it bites.  Remove the claim, or move it ahead of the
`demote`, and the `map_bags` is rejected; the `demote` alone would still be admitted (ADR 0023).

**Reindex round trip (key-graded cardinality).**

```
readings |> promote ts |> demote ts
readings |> demote channel |> promote channel
```

The gradings survive both moves, so either order restores the source
cardinality (ADR 0024): a `singletons` source comes back `singletons`
(no spurious bag, no vacuous completeness demand downstream) and a `bag`
store comes back a `bag`.  It type-checks against the source's own shape.

**Train/test split and re-merge (cardinality under `union`).**

```
let (train, test) = data |> split |k| hash k < threshold
let full          = (train, test) |> union
```

`split` yields a disjoint pair, each complete over the keys it keeps; binding
the disjoint pair preserves `singletons` and reconstructs `data` (`union_split`).
Binding two *overlapping* tables would instead yield `bag`, the documented
cost of dropping disjointness.  It type-checks.

## Forward references and open questions

- **Consolidated rules.**  The per-primitive rules above are collected, with the
  expression and completeness rules, in `09-typing-reference.md` (the M0
  freeze), which makes the four tracked properties (cardinality, totality,
  completeness, and disjointness via a lineage hierarchy) explicit in
  `Table<Qs, C>`.
- **Named sugar.**  `mutate`, `select`, `reduce`,
  and `tagged_union`/`tagged_split` are sugar over the primitives above and get
  their own round.  `filter` has landed as a stage of its own (ADR 0082).  The record spread (`docs/decisions/0043-record-spread.md`)
  is the construct underneath `mutate` and `select`: a mutate is already
  `flat_map |k, r| (.x = e, ...r)`.  The named forms, `rename`, and dropping
  a column from a spread remain deferred.  The window functions have **landed** instead: `rank` and
  `cumsum` are bindings in the bundled `series` module over the `scan`
  primitive (ADR 0031 Decision 8).
- **Expression features the fuller surfaces need.**  Row-expanding
  `flat_map` is covered by the conditionals and collection literals of
  `06-expressions.md` (ADR 0015), and row-dropping by `filter` (ADR 0082);
  bag-returning `map_bags` (windows) now
  has its ordering, named at the operator by a `scan`'s key argument rather
  than drawn from the dependency qualifier, since a fiber's order is
  established locally.
- **The cardinality-type notation.**  How `singletons` / `bag` (and the
  derived `exhaustive`) are written in a `Type` is the content/types
  document.  (The orthogonal total/optional axis and its `?` marker are
  settled in ADR 0010.)
- **Which `map_bags` bodies preserve completeness.**  The checker carries
  the completeness qualifier through `map_bags` (what the reducer consumes
  is the obligation, not the fact).  This is justified today because every
  expressible body emits at least one output row per present fiber, the
  non-emptying hypothesis of `fiberMap_exhaustive`, but no named lemma
  states the preservation.  A future body whose fiber action can empty a
  present fiber (a bag filter, a `top_k`, a conditional yielding an empty
  bag) would forfeit coverage, so when the body language grows such
  combinators the carry-through must either be restricted to non-emptying
  bodies and backed by a lemma, or replaced by the conservative
  alternative: drop the qualifier at `map_bags`, at the cost of a
  redundant `assume` where the fact is still live downstream (a reducer
  after a window-shaped `map_bags`, a `union` that needs both sides
  complete); a genuinely coarsening `demote` clears it anyway (ADR 0035).

  **`exhaustive` rides the same hypothesis and must be revisited in the
  same breath.**  `map_bags` carries it on exactly the non-emptying
  grounds above (`fiberMap_exhaustive`), so an emptying body forfeits
  both facts at once, not completeness alone.  The two differ only in
  their fallback: `exhaustive` has no `assume` form, so dropping it at
  `map_bags` costs a `pivot` its totality upgrade (section 6.6, ADR 0020)
  with no escape hatch, where completeness can be re-established by fiat.
  Whichever way the carry-through is resolved, resolve it for both.
- **`@complete_over` and other annotations.**  The annotation surface
  (`@audited`, `@versioned`, `@auto`, `@complete_over`) is its own document.
- **Hosting and streaming.**  `view` declarations that host pipelines are
  specified in `10-views.md`, and `registry` declarations in
  `13-registries.md`.  The remaining hosting sites (`transform`, endpoints)
  and the streaming operations (`sliding_window`, `last`, reactive `on`
  blocks) extend this grammar and get their own sections.
