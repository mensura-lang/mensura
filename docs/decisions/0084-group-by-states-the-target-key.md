# 0084: `rekey` states the target key; the checker derives the move

## Status

Accepted and implemented.  Issue #205.  Extends
`0067-keyless-tables.md`: `rekey ()` is the empty key, the case
`demote` reaches only by naming every key column.  No new grammar and no
new formal obligation.  Amended: a target that both drops key columns
and adds attributes is accepted (see "Amendment: a mixed target");
decisions 2 and 4 read as amended.  Amended: the stage is named
`rekey`, first proposed as `group_by` (see "Amendment: the name").

## Context

`demote` and `promote` name the columns that move, so a stage encodes
the key it receives.  Reducing to the empty key means listing every key
column, and adding a `window` upstream silently changes what a `demote`
leaves.  The issue first asked for `demote *`.  In `attr*` the `*` is a
Kleene star (zero or more rows per key); in `demote *` it would be a
wildcard, two meanings for one glyph in places an agent reads as part of
the type.  `demote ...` was rejected too: `...` is spread, and the
syntax reference uses it for "more of the same".

A list of moved columns encodes the input's key; a target encodes the
intent.  A target survives an upstream key change, suits an agent that
knows the grain it wants before it knows every key column, and is the
form a function over tables with a variable key would need.

## Decision

1.  **`rekey c1 c2 ...` states the table's target key**: the key
    becomes exactly the named columns.  `rekey ()` is the empty key,
    using the empty record of `0082-filter-and-the-empty-record.md`.
2.  **It is a derived form.**  Every key is known at check time, so the
    checker computes the move from the input's key: `demote (key minus
    target)` of the key columns the target leaves out, then `promote
    (target minus key)` of the attributes it names; when one of the two
    is empty, the stage is the other alone.  Every rule and proved fact
    of `demote` and `promote` applies unchanged, as do their
    diagnostics (a promoted column must be total and key-eligible, for
    example).
3.  **Key order is the derived move's.**  The kept key columns stay in
    their order, and promoted columns follow in the order written.  The
    order of the target's names among the kept columns carries no
    meaning, as column order carries none, and the presented order of a
    view's key stays its source order.
4.  **Minimal scope.**  Each of these is an error:
    - a target equal to the current key: nothing moves;
    - a name that is not a column, or a name written twice;
    - a computed key, `rekey (expr)`: the diagnostic points to a
      `flat_map` that computes the column, then `rekey` or `promote`;
    - whatever `demote` and `promote` reject, such as a move of a
      flattened compound component.
5.  **`promote a b` and `demote a b` stay**, as the delta forms.

## Why this spelling

Pipeline operations add no grammar: arguments are ordinary expressions,
and prose words in argument position were declined before
(`0038-rectangularization-over-the-window-grid.md`), so `demote to (...)` is out.  One
stage naming a target has no direction, so it covers both moves.
The name is `rekey`, the language's word for a key move
(`0025-nomenclature-consistency-sweep.md`); see "Amendment: the name".

## Consequences

- `rekey ()` replaces listing every key column before a whole-table
  statistic.
- A new upstream key column is absorbed into the bag rather than
  surfacing in the output key.  The guard is that completeness,
  finality, and tie facts are re-derived after the move, so a changed
  meaning that breaks them is rejected downstream.

## Amendment: a mixed target

A target that leaves out key columns and names attributes is accepted:
`rekey category` on a table keyed by `id` is `demote id`, then
`promote category`.  One order is fixed so that the stages the facts and
diagnostics name are predictable, and demote first is the reading of a
grouping: the rows leave the old key, then gather under the new one.

The first version rejected a mixed target, to keep each `rekey` one
of the two moves.  The rejection did not survive use.  Agents read the
stage as the grouping they know and wrote mixed targets, a category
over a table keyed by a row id; the diagnostic sent them to two stages
that meant exactly what they had written, adding turns and nothing
else.  Accepting it changes no fact: the two derived stages are checked
as written, so completeness, finality, and tie facts are the same as
for the two explicit stages, and the reducer after a coarsening still
asks for its claim.

## Amendment: the name

The stage was first named `group_by`, the name agents know from dplyr
and pandas.  It is a false friend: there it marks a grouping that the
next aggregation consumes and leaves the table as it is, while here it
changes the table's key at once, and with a mixed target accepted the
stage is exactly a key change, whatever follows it.  `rekey` says that,
and is the word the language already uses for a key move.  The familiar
name still finds the stage: `group_by` after `|>` is not a stage, and
its diagnostic names `rekey`.

## Alternatives considered

1.  **`demote *` and `demote ...`.**  Rejected: see Context.
2.  **A key lambda returning the target record**, `demote |k|
    (.machine = k.machine)`.  Existing forms only, but verbose, and a
    lambda invites computation the checker must forbid.
3.  **A marker in the argument**, `demote (to machine)`.  Awkward for
    `()` and for promotion.
4.  **A unit as the target**, `demote Sensor`.  Works only where the key
    is a declared unit; a possible later refinement.
5.  **The name `group_by`.**  Familiar, and the first name chosen;
    replaced by `rekey` (see "Amendment: the name").
