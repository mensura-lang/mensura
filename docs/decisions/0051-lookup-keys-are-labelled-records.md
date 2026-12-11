# 0051: Lookup keys are labelled records

## Status

Accepted (2026-11-30).  **Implemented** (2026-11-30): the checker
(`check_join_key` and `type_key` in `crates/mensura-types/src/pipe_check.rs`),
the runtime join on every key column (`eval_join`), the migration of every
existing lookup to the record form, the corpus cases
`accept/lookup_key_records.mensura`, `reject/lookup_key_bare_value.mensura`,
and `reject/lookup_key_prefix.mensura`, and the book's lookup page.
`formal/Mensura/ReachFields.lean` keys its `join` by a labelled record over
a set of right key fields, and `Pipe.reach_sound` still holds with no
field-level hypothesis.  What the implementation found, none of it changing
a decision:

- **A renamed one-label key stays unaligned.**  `(.g = k.f)` is aligned
  only when `g = f`: the right side's gather is along its own key field, so
  it contains `f` only when the names agree.  This was already the rule for
  the bare `k.f`, and it is sound (it only withholds confinement).
- **The "refers to a `Machine`" diagnostic of decision 6 is not emitted.**
  The table type carries no nominal unit, so a reference to the wrong unit
  is reported by the field-level messages (a missing or unknown key field),
  which name the same mismatch.

Widens what `lookup` and `lookup_total` accept as a right
table and as a key, in `docs/language/07-pipelines.md` and
`docs/language/09-typing-reference.md` section 6.4.  The aligned-lookup
rule of `docs/decisions/0048-reach-and-self-derived-lookups.md` is
unchanged and is not extended to the new keys (decision 5).
`docs/decisions/0066-aligned-lookup-key-records.md` extends it, with its
proof, to the fields a key record copies from the left row.

## Context

A lookup joins each left row to the right table's row at a key computed
from the left row.  Two restrictions in the checker, neither stated in
the specification, narrow it today:

- **The right table must have a single key column**: "a join's right
  table must have a single key column".  A store of a compound unit, or
  any table keyed by `(machine, ts)`, cannot be looked into.
- **The key must be a single known value**: "a join key must be a single
  known value".  An optional value, a unit reference, and a record are
  all rejected.

The obvious repair, a positional tuple `|k, r| (k.cohort, k.id)`, is not
available and would be wrong if it were.  `( , )` is a collection of
like values, the form a `flat_map` body uses to emit several rows, so
the tuple would read as two keys rather than one composite key; and a
value tuple has no type.  More fundamentally, a key in Mensura is not a
sequence: `k` is already a record of named fields, and a compound key
flattens to named columns.  Matching by position would bring declaration
order into a place where only names carry meaning.

## Decision

### 1.  The key is a labelled record of the right table's key fields

The key lambda may return a labelled record whose labels are **exactly**
the right table's key fields, each with a value of that field's type:

```mensura
patients |> lookup visits |k, r| (.cohort = k.cohort, .id = k.id)
```

- **By name, not position.**  Each label names one key field of the right
  table; the order of the labels is free.
- **Exactly the key.**  No label may be missing and none may be extra.
- **Typed per field.**  Each value must be total and of the field's
  domain (for a dimensioned field, its dimension).  A missing value has
  no key to match, so it is discharged with `??` before the lookup, as
  today.
- **Always a record, even for one field.**  The bare form `|k, r| key`
  is withdrawn: a key into a table keyed by `code` is written
  `(.code = r.site)`, never `r.site`.  One form for every key means the
  lookup always says which right field each value matches, and a right
  table that later gains a key field breaks the lookup with a diagnostic
  naming the missing field instead of changing what it means.  The only
  exception is decision 2's reference, which is itself a record.

Renaming is visible where it happens: `(.id = k.patient_id)` states the
correspondence in the program.  When the left and right keys share their
field names, the key is the left key itself, `|k, _| k`.

### 2.  A unit reference is the record of its unit's key

A unit reference value (`r.machine`, `k.sensor`) stands for the referenced
row, and its value is the record of the referenced unit's key fields.  So
it is accepted wherever that record is:

- **As the whole key**, when the right table's key fields are the
  referenced unit's key fields: `readings |> lookup machines |k, _|
  k.machine` looks up the machine a reading refers to.
- **As one field's value**, when that key field of the right table is
  itself a reference to the same unit: `(.sensor = k.sensor, .taken_at =
  t)` into a table keyed by `(sensor, taken_at)`.

The table type carries no nominal unit, so "the referenced unit's key"
is checked structurally, by name: the reference's flattened columns are
`f.c` for each key field `c` of the unit, and the right table's key must
be exactly those `c`, in the same domains.  Unlike `dense` through a
reference (`docs/decisions/0049-the-bridged-demonstration.md` decision 4),
which pairs columns by position, the match is by name, which the labels
make available here.

### 3.  The record covers the full key: no prefix match

A record that names only some of the right table's key fields is
rejected, even though, with a `bag` right side now admitted, it would
have a meaning (every right row sharing the named fields).  That meaning
changes the result's cardinality behind a missing field.  The explicit
form already exists: `demote` the unnamed fields on the right table
first, then look up into the resulting bag.  The diagnostic says so.

### 4.  Everything else is unchanged

Cardinality, totality, completeness, `exhaustive`, and lineage follow
the rules of section 6.4 as they stand, which depend on the right table's
cardinality and not on the shape of the key.  The added columns are the
right table's non-key columns, as now; a multi-field key adds none of its
key fields.  The runtime joins on every key column.

### 5.  Reach: conservative until proved

ADR 0048's aligned lookup, the one that keeps a split side confined when
the statistic is grouped along the split's field, recognizes a key that
is a **single projection** `k.f`.  Under decision 1 that key is written
`(.g = k.f)`, a one-label record whose value is a single projection, and
it keeps exactly today's treatment: nothing that is aligned now stops
being aligned.  This ADR does not widen the rule beyond that.  A record
with more than one label, or a reference key, is treated as unaligned:
the right side's
dependence merges into the left's, so a lookup of a composite statistic
into one side of a split aligned with it is reported as touching both
sides.  That is sound (it only withholds confinement) and loses precision
in exactly the case below.

The intended generalization, recorded so it is not lost: a record key
whose labels project a set `F` of intact left fields, into a right side
gathered along exactly `F`, is aligned for a split whose predicate reads
a subset of `F`.  It lands only with its proof (see "Formal status").

### 6.  Diagnostics

Messages name the field, not a position:

- "the key record is missing `id`, a key field of `visits`"
- "`visits` has no key field `name`; its key fields are `cohort`, `id`"
- "`cohort` is a `string` key field of `visits`, but the record gives an
  `int`"
- "`ts` is part of `readings`' key: name it in the key record, or `demote
  ts` on `readings` first to look up every row of a machine"
- "`k.machine` refers to a `Machine`, but `sites` is keyed by `code`"
- "a lookup key is a record naming the key fields of `sites`: write
  `(.code = r.site)`", for a bare value, with the suggested record
  spelled out from the right table's single key field

The last two replace "a join key must be a single known value".
Messages carry no decision numbers.

## Worked examples

**A single key field.**  Machines looking up their site, keyed by `code`:

```mensura
machines |> lookup sites |_, r| (.code = r.site)
```

The bare `|_, r| r.site` is rejected, with this record as the
suggestion.

**A composite key.**  Visits keyed by `(cohort, id)`:

```mensura
patients |> lookup visits |k, _| (.cohort = k.cohort, .id = k.id)
```

**Renaming.**  The left calls the patient `patient_id`:

```mensura
admissions |> lookup patients |k, _| (.cohort = k.cohort, .id = k.patient_id)
```

**The identity key.**  Two tables keyed by the same fields:

```mensura
patients |> lookup risk_scores |k, _| k
```

**Through a reference.**  Readings keyed by `(machine, taken_at)` with
`machine: Machine`, looking up the machine's site:

```mensura
readings |> lookup machines |k, _| k.machine
```

**A prefix (rejected).**  Every reading of a machine, by machine alone:

```mensura
machines |> lookup readings |k, _| (.machine = k)   // missing `taken_at`
```

Here `k` is `machines`' key, the same record a `Machine` reference
stands for, so it is a valid value for the reference field `machine`;
what is wrong is the missing `taken_at`.  Rejected with the `demote`
hint.  The explicit form demotes first:

```mensura
let per_machine = readings |> demote taken_at;
machines |> lookup per_machine |k, _| (.machine = k)
```

## Formal status

The unaligned rule the new keys use is the two-input merge, which
`formal/Mensura/ReachSound.lean` proves for an arbitrary key function
(`lookup_rows_congr`, `readsWithin₂_of_reads`), so a record-valued key
is covered there.  `formal/Mensura/ReachFields.lean` models a lookup
keyed by one right field (`join` with a single `g`); its `join` is to be
generalized to a set of right key fields with a record-valued key
function, for the unaligned case, as part of the implementation, so that
`Pipe.reach_sound` keeps holding with no field-level hypothesis.  The
aligned generalization of decision 5 needs `join_side` restated over a
set of fields first.

The Lean `lookup` and `lookupTotal` in `formal/Mensura/Core/Ops.lean`
already take any key function into the right table's key type, so the
split-safety, exhaustiveness, and disjointness lemmas of section 6.4 hold
for composite keys unchanged.

## Consequences

- **Every existing lookup changes spelling.**  About fifty lookups across
  the book and its examples, the corpus, the checker and runtime tests,
  and the language documents use the bare form.  The implementation
  migrates all of them in the same change, so the book never documents
  a withdrawn form, and the bare-value diagnostic spells out each
  replacement.  Nothing outside the repository is known to depend on the
  bare form.
- Compound-unit stores, and any table keyed by more than one field, can
  be looked into.
- Unit references become usable as lookup keys, which removes the most
  common reason to flatten a reference by hand.
- The book's lookup page gains a section on composite and reference keys
  when this is implemented.
- `dense` through a reference keeps its positional pairing; moving it to
  the by-name match of decision 2 is a natural follow-up, not part of
  this decision.

## Alternatives considered

- **Positional tuples.**  `( , )` already means a collection of rows,
  value tuples have no type, and position is not how keys are identified.
- **Implicit matching on shared names** (a natural join).  The key the
  lookup uses would depend on which field names the two tables happen to
  share, and a later added field could silently change it.
- **Prefix matching into a bag.**  Rejected by decision 3: the `demote`
  makes the change of cardinality visible.
- **Structural matching by order**, as `dense` does.  Fragile to
  declaration order, and unnecessary when labels are available.
- **Keeping the bare form for one-field keys.**  Shorter, and
  unambiguous today, but two spellings for one thing, and the bare one
  hides which right field the value matches and silently means
  something else if the right table's key ever grows.
