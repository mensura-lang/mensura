# Typed ingestion

Through M3 the toolchain only ever read: `mensura run` creates store
tables and materializes views, and runtime tests seed rows at the SQL
level as a scaffold.  This document specifies the write path
(`ROADMAP.md` M4): how external records become typed rows in a store or
a registry.

The storage-versus-processing split is
`docs/toolkit/00-storage-backend.md`; view materialization is
`04-processing-layer.md`; the registry declaration whose intake this is
is `docs/language/13-registries.md`.  This document fixes only the
intake: how a record becomes a row.

Decided in `docs/decisions/0034-typed-ingestion.md`.

## Scope of the slice

- **No language surface.**  Ingestion is a typed API and a CLI
  subcommand.  There is no `insert` statement, no `update`, no `set`;
  the expression sublanguage is untouched
  (`docs/decisions/0007-single-expression-sublanguage.md`).
- **Append for registries, insert for stores.**  A registry's intake
  only ever adds, which is what licenses its completeness guarantee
  (`docs/decisions/0033-registry-declarations.md`).  Update and delete
  on a store are supported by the trait and not yet exposed by the CLI.
- **Batch, not stream.**  A batch of records applied in one
  transaction.  Streaming intake, backpressure, and window closedness
  are M5's.
- **Local, not wired.**  The CLI reads a local file or standard input.
  Transports (MQTT, REST, gRPC) are M7's and become callers of the same
  decoder (`docs/decisions/0006-transport-agnostic-surface.md`).
- **Views recompute as before.**  A view is still recomputed in full by
  `mensura run`, so rows ingested since the last run are picked up by
  the next one.  Incremental refresh is M5's.

## The decoder

The substantive part of the slice is a decoder from a **name-keyed
record** to a typed row, checked against the resolved `Schema`.  A
record is a map from field name to scalar value; the decoder knows
nothing about how it arrived.

The rules, all derived from the schema:

- **Names, not positions.**  Each field is matched to a column by name.
  A flattened compound component is addressed by its dotted path
  (`course.department.code`), the same name the resolved schema and the
  table use
  (`docs/decisions/0032-compound-keys-flatten-to-dotted-columns.md`).
- **Types.**  Each value is decoded per the column's `ColumnType`:
  `text`, `int`, `real`, `bool`, `date`, `datetime`, `instant`, an
  `enum`, or a dimensioned `D[real]`.  A value of the wrong shape is an error, not a
  coercion.
  A string where a number is declared is rejected, and so is a number
  with a fraction or an exponent for an `int` column.
  **An integer-spelled number reads into a `real` column**
  (`docs/decisions/0057-format-and-parse.md`, decision 8): the column
  names the type, so `300` and `300.0` are the same value, and an
  integer too large to be exact rounds to the nearest real, as `0.1`
  does.  Programs are unaffected: there the spelling decides the type,
  and ADR 0014 still forbids widening.
- **One scalar grammar.**  A value that travels as text (a `date`, a
  `datetime`, an `instant`, an enum variant, a `text`) is read by the same definition
  the lexer and command-line arguments use.  The grammar is
  `mensura_syntax::scalar`; `mensura_runtime::scalar::parse_scalar`
  dispatches it by column type, and is also what the batch loader reads
  each cell with.  A `real` sent as a string may start or end with its
  dot (`".5"`, `"5."`,
  `docs/decisions/0068-dot-edge-reals-and-scalar-parse.md`); a JSON
  number keeps JSON's own grammar.
- **Text is NFC**
  (`docs/decisions/0054-nfc-strings.md`).  Every `text` value, and
  every value naming an `enum` variant, is converted to NFC (the
  composed Unicode form) before it is typed or stored.  Normalizing is
  not an error: two payloads that differ only in normalization (a
  composed `é` against `e` plus a combining acute) decode to the same
  row and, in a key column, the same key.  Inside the language all
  text is NFC, so equality, keys, and `lookup` compare canonical
  equivalence by comparing code points.  Encoding a decoded row back
  returns the NFC text, which may differ byte for byte from the
  payload.  A store written by a toolchain older than this rule is not
  migrated; one holding non-NFC text is re-ingested.
- **Unassigned code points are rejected.**  A `text` or enum value
  containing a code point unassigned in the pinned Unicode version
  (general category `Cn`, which includes the noncharacters such as
  `U+FFFE`) is an error naming the field and the code point in the
  `U+XXXX` form (`U+0378` in field `note`).  Such a code point might
  normalize differently once a later Unicode version assigns it, so the
  text would not keep its meaning across an upgrade.  Private-use code
  points are assigned (`Co`) and are accepted.
- **The Unicode version is pinned by the toolchain: Unicode 18.0.0.**
  The normalization tables (`unicode-normalization` 0.1.26) and the
  general-category table (`unicode-properties` 0.1.5) implement
  the same version, and both crates are pinned exactly in the workspace
  `Cargo.toml`.  The `unicode` module's case mapping and `White_Space`
  come from the Rust standard library, whose version a test also holds
  to the pinned one, so a compiler upgrade cannot move it silently.  No
  store records the version: Unicode's normalization
  stability policy keeps text normalized under one version normalized
  under every later one for assigned characters, so an upgrade is a
  release note, not a migration.
- **Field names are NFC.**  A record's field names are normalized
  before they are matched to columns; two names equal after it are an
  error.  Which characters an identifier may hold follows `unicode-xid`
  0.2.6, at Unicode 16.0.0.
- **Enums.**  The value must be one of the type's declared variants,
  compared after normalization (the declared spellings are NFC too, see
  `docs/language/04-grammar.md`).
- **Temporal columns decode or reject** (ADR 0036 decisions 6 and 7).  A
  `date` is exactly `YYYY-MM-DD` and a real calendar day.  An `instant`
  is RFC 3339 with an explicit UTC offset (`Z` or `+HH:MM`/`-HH:MM`),
  normalized to the fixed-width UTC form `YYYY-MM-DDTHH:MM:SS.sssZ` at
  the boundary, so lexicographic order in storage is chronological
  order.  A `datetime`
  (`docs/decisions/0073-civil-date-times-and-calendar-gaps.md`) is the
  same text with no offset, a wall clock, normalized to
  `YYYY-MM-DDTHH:MM:SS.sss`; a text with an offset names a moment and is
  rejected there, with a pointer to `instant`.  Both read `T`, `t`, or
  one space between the date and the time, seconds from `00` to `59`,
  and at most three fraction digits.  A timestamp without an offset is
  rejected for an `instant`, with a pointer to `datetime` and
  `calendar.instant_in`; sub-millisecond fractions, leap-second labels
  (`:60`), and years outside 0001-9999 are rejected for both, never
  truncated or repaired.  Epoch-encoded intake (`1722420451`) is an
  input encoding and is deferred to M7's payload contract with the
  affine-unit hook (ADR 0034 decision 6); until then an epoch-emitting
  producer converts, exactly as a Celsius-emitting one does.
- **Optionality.**  A value may be absent only where the column is
  declared optional (`?`).  A missing required field is an error.  An
  absent optional field and an explicitly null one both yield a missing
  value.
- **Closed column set.**  An unknown field name is an error.  The
  schema's columns are closed, and a typo'd field would otherwise be
  silently dropped, which is exactly the class of mistake the language
  exists to catch.
- **Dimensioned columns carry base-unit magnitudes.**  A
  `temperature[real]` column is ingested in kelvin.  Values normalize to
  the SI base unit throughout the system, and the dimension is tracked
  only at the type level
  (`docs/language/11-physical-units.md`).  Affine input units (Celsius)
  are converted by the producer; a per-column input-unit declaration
  belongs to the endpoint payload contract and lands with M7
  (`docs/decisions/0026-dimensional-physical-units.md` Decision 7).

A failure names the record and the field, so a bad batch says which row
and which column rather than which SQL statement.

Because the decoder is format-free, the same code serves a JSON Lines
file today and a GraphQL mutation, a REST body, or an MQTT payload when
M7 wires them up.

## `StorageBackend` extensions

The trait gains the write path sketched in `00-storage-backend.md`:

```rust
pub trait StorageBackend {
    // ... ensure_store, scan, materialize_view as before ...

    /// Apply a batch of row changes to a table in one transaction.
    fn apply(&mut self, table: &TableShape, delta: &Delta)
        -> Result<Applied, StorageError>;
}

/// A batch of row changes.  An update is a delete plus an insert.
pub struct Delta {
    pub inserts: Vec<Row>,
    pub deletes: Vec<Row>,
}

pub struct Applied {
    pub inserted: usize,
    pub deleted: usize,
}
```

`apply` keys off `TableShape`, the same boundary-IR projection `scan`
and `materialize_view` take, so the write path names tables the way the
read path already does.

Insert and delete lists rather than DBSP's `(row, weight)` Z-set
encoding: weights earn their keep inside a circuit, and no circuit
exists until M5.  The two convert in a few lines (an insert is weight
`+1`, a delete `-1`), so adopting DBSP widens this representation
instead of replacing the interface, which is the discipline
`04-processing-layer.md` already committed to.

## A single-row store holds one row

A `singletons` store or registry of a unit with no fields
(`docs/decisions/0067-keyless-tables.md` decision 9) has the empty key,
so it holds at most one row, and every write follows the rule a keyed
`singletons` table follows at a repeated key: a row equal to the stored
one is a no-op, counted as skipped; a different one rejects the batch
whole; and a batch of two rows is rejected whole.  The hidden one-value
primary key of `00-storage-backend.md` is what makes the bound hold in
the schema; the backend reports its violation as the table having no
key and so holding one row.  `mensura ingest` and the service's
`append` share this path.

## Foreign keys are enforced

`PRAGMA foreign_keys = ON` is set per connection when the backend opens
a database.  The `FOREIGN KEY` clauses that `CREATE TABLE` already emits
for each resolved `domain` entry
(`docs/decisions/0032-compound-keys-flatten-to-dotted-columns.md`)
therefore mean something once there is a write path to check.

A violated reference is reported as a typed error naming the `domain`
entry, the offending child values, and the target table, not as a raw
SQLite constraint code.

Two notes.  SQLite requires the pragma per connection rather than per
database, so it is set at open and both the read and write paths see the
same setting.  And turning it on enforces constraints on databases
created before this slice, which is intended but is a behaviour change
for an existing file.

## The `lateness` contract is enforced

A registry's `lateness` entries (`13-registries.md`,
`docs/decisions/0037-streaming-windows-and-closedness.md` decision 4,
grained by `docs/decisions/0041-watermark-grain-and-the-closure-floor.md`)
ride the same `apply` transaction.

**The grain.**  A watermark serves one **grain**: the declared key minus
the contracted column.  For a reading keyed `(machine_id, taken_at)`
contracted on `taken_at` that is `{machine_id}`, one watermark per
machine, and for the same observation modelled as an `attr*` registry
keyed by `{machine_id}` with `sampled_at` an attribute it is
`{machine_id}` again, so the attribute-versus-key choice does not reach
the intake.  A registry whose key *is* the contracted column has an
empty grain, which is the single-watermark case.

**The effective watermark** of a grain is `max(observed, floor)`:

- **observed** is the maximum point already accepted in that grain, and
  it is **derived, never stored**.  Under an append-only intake it is
  exactly `MAX(point)` filtered to the grain, so a stored copy could
  only drift from it, and its key would be a heterogeneous per-registry
  tuple needing an encoding.  Derived, it travels with a backup, needs
  no migration, and costs a keyed maximum that the primary key already
  indexes for a key-borne point.
- **floor** is the point through which the deployment asserts the world
  is closed.  It is the irreducible half, stored in the reserved table
  `mensura_lateness_floors` (per store and column, in the column's
  storage grain), and it carries no grain, so the state that must be
  stored is exactly the state with no encoding problem.  `mensura floor`
  advances it, and only ever forward: lowering one reopens windows
  already reported final.

On each batch, every inserted row's point is checked against its grain's
effective watermark **as of intake**: a row older than
`effective - bound` rejects the batch whole, in the same transaction, so
nothing lands.  The boundary point is still admissible ("older than" is
strict), and the strict upper bound of the window interval test is what
keeps that safe for `closed` (`Mensura.closedWindow_stable`).  A grain
with no rows and no floor is unconstrained, which is what lets a new
device be onboarded with its history; rows within one batch are never
checked against each other, because the watermark is the contract's
clock and a batch is the unit the producer delivered.  Nothing is
written by an append: the observed maximum advances by the rows landing.

Because the check runs in `apply`, any future transport that calls the
same decoder and write path (`ADR 0034`'s design) inherits the contract
with no work.  A plain store has no contracts to enforce, and none can
be declared on one; its intake accepts arbitrarily late rows.

One caveat the derivation carries: a derived maximum is monotone in what
is *present* rather than in what was *accepted*.  Retention deleting the
oldest rows does not move it, and deleting the newest is a rollback the
append-only declaration already forbids; erasing a whole grain drops it
to absent, which reopens admission for that grain but not closure,
because closure reads the floor.

## CLI behavior

```
mensura ingest <file.mensura> <target> --data <rows.jsonl> [--db <path>]
```

The program is typechecked first, exactly as `check` and `run` do, so
ingestion never writes against an unresolved schema.  `<target>` names a
store or a registry in the program; naming a view is an error.  `--data
-` reads standard input.  `--db` defaults to an in-memory database, as
elsewhere, which makes a dry run cheap.

Output is one line:

```
appended 1440 rows to registry readings
```

The batch is **one transaction**: every record decodes and applies, or
none does.  A single malformed record rejects the file and reports its
position.  Best-effort loading (`--continue-on-error`) is deferred.

`mensura run` and `mensura check` are unchanged.

## The interchange format

`mensura ingest` reads **JSON Lines**: one JSON object per line, each a
name-keyed record.

```jsonl
{"machine_id": "m-01", "taken_at": "2026-07-31", "temperature": 312.5}
{"machine_id": "m-02", "taken_at": "2026-07-31", "temperature": 297.0}
```

Line-oriented because a large batch then streams and a malformed record
is localized to its line; no schema negotiation because the resolved
schema is already the contract.  This is an encoding for a local file,
in the same sense that `--db path.db` names a local database, and by the
decoder's format-independence it is not a load-bearing choice.

## Validation

- Round trip: ingest a batch into the fleet registry over an in-memory
  database, then `mensura run`, and assert the materialized view
  reflects the ingested rows.
- Decoder coverage: one case per `ColumnType`, plus a missing required
  field, an unknown field, a bad enum variant, a dotted compound
  column, and an optional column absent versus explicitly null.
- Constraint coverage: a duplicate key against a `singletons` target, a
  repeated key accepted by a `bag` target, and a violated `domain`
  reference producing the typed foreign-key error.
- Lateness coverage: an unconstrained first batch, a late batch rejected
  whole with the watermark unmoved, the boundary point accepted, an
  `int`-grain contract, and the same late rows accepted by a plain
  store.
- Grain coverage: a fast machine that cannot refuse a slow one's flush,
  a new machine's backfill admitted, a machine late against *itself*
  rejected with the grain named in the diagnostic, a floor that governs
  a never-observed grain, and a floor that refuses to move backwards.

## Forward references

- The floor's operational story: who advances it, on what schedule, and
  how a deliberate override backfills below it
  (`docs/decisions/0041-watermark-grain-and-the-closure-floor.md`, open
  questions).
- Update and delete on a store through the CLI, once the change-control
  family (`@audited`, `@versioned`) is designed.
- Best-effort batches and their report (`--continue-on-error`).
- A run over CSV files with no database, which loads every store in one
  call and agrees with this write path row for row (`08-batch-io.md`).
- Streaming intake and incremental refresh: the delta stream this write
  path produces is what M5's engine consumes
  (`04-processing-layer.md`).
- The wire: transports as callers of the decoder, and the payload
  contract that would carry a per-column input unit
  (`docs/decisions/0006-transport-agnostic-surface.md`, M7).
