# 0066: A lookup is aligned along the fields its key record copies

## Status

Accepted and implemented.  Issue #163.  Amends decision 3 of
`0048-reach-and-self-derived-lookups.md` (the aligned lookup) and
realizes the generalization that decision 5 of
`0051-lookup-keys-are-labelled-records.md` deferred until it was
proved.  Backed by
`formal/Mensura/ReachFields.lean` (`join_side`, `Reach.gatheredAlong`,
and `Pipe.reach_sound`).  Touches `crates/mensura-types/src/reach.rs`,
`pipe_check/propagate.rs`, the confinement diagnostic in
`pipe_check/partition.rs`, `docs/language/08-lineage.md`,
`docs/language/09-typing-reference.md` section 6.4, and the book's
partitions page.

## Context

Under a split by time, a statistic grouped by the split's own field is
computed, group by group, from one part:

```mensura
partition by_time {
  source { gapminder }
  parts {
    train { |k| k.year < 1990 }
    test { otherwise }
  }
  flow { train -> test }
}

view continent_year {
  gapminder
    |> flat_map |_, r| (.continent = r.continent, .gdp = r.gdppercap ?? 0.0)
    |> promote continent
    |> demote country_id
    |> assume { complete }
    |> map_bags |_, b| (.continent_gdp = stats.mean b.gdp)
}

view train_features in by_time.train {
  by_time.train
    |> lookup_total continent_year |k, r| (.continent = r.continent, .year = k.year)
}
```

Each training row reads the statistic of its own year, and every year
lies in one part, so the view is leak-free.  The checker rejected it.
ADR 0048 keeps a side's confinement across a lookup of a statistic
computed upstream of the split only when the key is a single projection
`k.f`, and ADR 0051 kept exactly that case, a one-label record
`(.g = k.f)` with `g = f`; a record of several labels was unaligned.  A
benchmark task built on this program hit the error in every run, and
never on a real leak.

The error's suggested fix, computing the statistic from part `train`,
made it worse: the statistic then has no test year, and a `lookup_total`
from the test view drops every row (#164).

## Decision

### 1.  The fields a key record carries

A label of a lookup's key record **carries** a field when it is written
`.f = k.f`: its value is the left key field of the same name, unchanged.
A label computed from the key (`.year = k.year + 1`), renamed
(`.g = k.f`), or read from the row (`.continent = r.continent`) carries
nothing.  A record with a spread carries nothing, and neither does a key
that is not a record (a unit reference, the identity key `k`).

### 2.  The aligned lookup, over a set of fields

The fields a lookup is **gathered along** are the fields it carries that
are intact on the left and in the right table's gather grade (ADR 0048
decision 3).  When that set is not empty:

- a split at which the left is confined and supported, which the right
  table does not mention although it shares a root with the split's
  input, keeps the left's confinement when the split's predicate reads
  only fields of that set;
- the cross-row group the lookup adds, when the right shares a root with
  the left, is that set of fields rather than opaque.

When it is empty the lookup is unaligned, as before.  The labels that
carry nothing do not matter: the matched right row agrees with the left
row on the carried fields whatever the others are, and the left row's
own values, from which the other labels are computed, are confined
already.

A one-label record `(.f = k.f)` gives the set `{f}`, so every lookup
aligned before is aligned now, with the same group.

### 3.  The diagnostic offers the aligned statistic

(The second fix is offered only when it groups; see
`0067-keyless-tables.md`, decision 5.)

The confinement error of a view in a part (ADR 0050) no longer tells the
reader to look a part's statistic up "where it is needed", which led a
test view to a statistic with none of its keys.  It names both fixes:
compute the statistic from the part, or key it by the fields the
partition's predicate reads and carry them in the lookup key, spelled
out (`.year = k.year`).  The second serves every part with one view.

## Soundness

The rule is proved in `formal/Mensura/ReachFields.lean`, whose `Pipe`
now records, for a lookup, the set of labels that copy the left field of
the same name (`proj`), with the typing fact that each such label's value
is that field (`WF`).  `Reach.gatheredAlong` and `Reach.alignedAt`
mirror the checker.

- `join_side`: if every left row lies on a side whose predicate reads
  only right key fields `F`, and the key record copies each field of `F`
  from the left row, the join reads only the right rows on that side.
  A matched right row's key equals the record on every key field, so it
  agrees with its left row on `F`.
- `Pipe.along` (rootedness) and `Pipe.sound` use it for a group and for
  the upstream rule, with the right table's gather giving that its rows
  on the side agree across the two worlds.
- `Pipe.reach_sound`, the field-level soundness of reach, holds as
  before for every pipeline, with no `sorry` and only the standard
  axioms.

The argument needs every field the predicate reads to be carried, and
needs each carried field to be intact on both sides.  Intact on the
right means the statistic's field holds the store's values, so its value
at `y` is computed from rows of year `y` only; intact on the left means
the reading row's `year` is the store's.  This is what the cases below
rest on.

- **A predicate over several fields** is aligned only when the lookup
  carries all of them into a statistic gathered along all of them.  A
  statistic keyed by `year` alone, under a predicate on `year` and
  `country_id`, mixes countries of both parts in one year.
- **A computed key**, `.year = k.year + 1`, carries nothing: the training
  row of 1989 would read 1990.  So does a key field rewritten by a
  `flat_map` and promoted back, which is not intact.
- **`demote` of the predicate's field** leaves it out of the gather, so a
  continent's statistic over every year stays unaligned: that is the
  leak, and it is still rejected.
- **`otherwise`** is the complement of the first part's predicate and
  reads the same fields, so the rule is the same for both parts.

## Consequences

- The program of the Context checks, and one `continent_year` serves
  both parts.  A statistic of every year, looked up by continent alone,
  is still rejected.
- `reach::single_projection` gives way to `carried_fields`, and
  `Reach::lookup` takes the set of carried fields.
- A statistic at a table's full key, read back by the identity key `k`
  or a spread, stays unaligned.  Both copy every field, and admitting
  them needs only `carried_fields` to see it; nothing has asked for it.

## Alternatives considered

- **Align on any record whose labels name the predicate's fields**,
  however their values are computed.  Unsound: `.year = k.year + 1`
  reads the other part.
- **Keep the rule and change only the message.**  The rejected program is
  leak-free and common under time splits, and its only accepted rewrite
  duplicates the statistic per part.
