# 0082: Key-only rows: a key column copied into a row is the key

## Status

Proposed.  Amends decision 8 of `0043-record-spread.md` (keys stay out
of a row): a field that copies its own key column, `...k`, and the key
parameter itself are now the key, not an error.  Uses the notion of a
field that carries a key column from decision 1 of
`0066-aligned-lookup-key-records.md`.  No grammar change.

## Context

A set of keys is a common answer: the passengers who survived, the
machines that failed, the distinct values of a column.  The table that
holds it has a key and no attributes, and Mensura already has such
tables: a store with no `attr` block, and a `promote` of a table's last
attribute.  A filter over one keeps it, since `r` has no fields.

What cannot be written is the step that produces one from a table that
has attributes.  A row value is a record of attributes, and no record
says "this key, and nothing else":

```mensura
view survivors {
  passengers |> flat_map |k, r| if r.survived then k else ()
}
```

```
error: a `flat_map` row may not set the key column `id`: ...
```

`()` is the empty collection, so it drops the row, and
`map_bags |k, b| ()` is not a record either.  The only way through is
an attribute the question did not ask for, and that attribute then
appears in the answer.  In the benchmark runs this cost answers outright,
for two models, and the forms agents reach for are the two rejected
above: `then k`, and `then (.id = k.id)`.

Both already say what they mean.  Every row keeps its key, so a field
that sets a key column to that column's own value adds nothing to the
row: it is the key the row has anyway.  Rejecting it guards against a
duplicated column, which only a field with another value could cause.

## Decision

### 1.  A field that copies its own key column is the key

In a row value, the record an element of a `flat_map` return is or the
record a `map_bags` body returns, a field written `.f = k.f`, where `f`
is a key column and `k` the lambda's key parameter, is that key column,
which the row keeps anyway.  It elaborates away before the content rule
applies.  So do:

- `...k`, which is one such field per key column;
- the key parameter `k` itself as a row, which is `(...k)`.

The copy is syntactic, as in ADR 0066: `.f = k.f` exactly.  Any other
field that names a key column is still an error: a computed value
(`.id = k.id + 1`), a value from the row (`.id = r.other`), or a value
bound to a name first (`let t = k.ts; (.ts = t)`).

### 2.  A row with no attributes is a row

After elaboration a row may have no fields.  It keeps its key, so it is
a row of a key-only table:

- `flat_map |k, r| if c then k else ()` keeps the keys whose rows meet
  `c` and drops every attribute;
- `map_bags |k, b| k` returns one row per present key, the distinct
  keys.

`()` stays the empty collection and still drops the row.  The rules of
both operations are unchanged: content is the returned row's fields,
now possibly none; `map_bags` with a single-record return yields
`singletons` and demands completeness like any aggregate-shaped return.

## Consequences

- The `then k` rejection becomes the key-only filter, and the hint that
  read `then (.id = k.id)` as a filter returning the row goes: that
  form now means the key-only row.
- A collection whose rows differ in content, such as `(k, r)`, stays an
  error, as any two rows with different columns are.
- No `formal/` work: the elaboration is syntactic, and a row with no
  fields is a row of the existing model.

## Alternatives considered

1.  **An empty record literal, `(.)`.**  Rejected: new syntax that
    nobody guesses, for a value `k` already denotes.
2.  **`()` as the empty record where a record is expected.**  Rejected:
    one spelling would mean "drop the row" or "keep the key" by
    position.
3.  **Dropping attributes with `...r without x`.**  Rejected as the
    answer: it lists every attribute, and it does not reach
    `map_bags`.  It stays deferred sugar.
4.  **Keep the rejection with a better hint.**  Rejected: a common
    table would stay unwritable from one with attributes.
5.  **Recognize copies through a `let`.**  Deferred: the syntactic rule
    matches ADR 0066, and narrowing could extend both together.

## Open questions

1.  `map_bags |k, b| k` reads nothing of its fiber, so its result is
    the same on a partial bag, and its completeness demand is
    conservative.  Relaxing it for a body that reads nothing of `b`
    wants a lemma in `formal/`.
