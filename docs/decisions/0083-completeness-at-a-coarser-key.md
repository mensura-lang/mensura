# 0083: Completeness at a coarser key survives a refine, reduce, coarsen round trip

## Status

Accepted and implemented.  Issue #206.  Amends
`0035-completeness-cleared-by-demote.md`: a genuine `demote` keeps the
fact when it was established at a key the `demote` returns to.  Adopts a
restricted form of that ADR's alternative 3 (a key-carrying fact) with
no surface change.  Discharges its open `promote` preservation row.

## Context

The table-level mode (`book/src/examples/mode-by-count.mensura`) counts
the rows of each status per machine, then keeps the row with the largest
count:

```mensura
readings |> demote taken_at
         |> promote status
         |> assume { complete }
         |> map_bags |_, b| (.n = #b)
         |> demote status
         |> assume { complete }
         |> last (n, desc status)
```

The second `assume` looks redundant: the round trip only regroups the
same rows.  The issue asked whether a reducer's output can keep the fact
its input had.

Not as asked.  The first `assume` claims completeness at
`(machine, status)`, and that fact permits a whole `(machine, status)`
group to be absent: a machine whose `fault` readings were all lost has
whole `idle` and `running` groups and no `fault` group.  `demote status`
merges that absence into the machine's bag, which is ADR 0035's fiber-gap
counterexample.  So the second `assume` states a real claim: no status
group is missing.

The claim the program means is about the machine: all of its readings
are here.  Stated at `machine`, before the `promote`, it rules the
missing group out, since a whole bag holds every one of its groups.  The
checker drops it today because a fact is held only at the current key,
and the `promote` changes the key.

## Decision

1.  **A completeness fact names the key it holds at.**  Next to the
    `Complete` qualifier, the checker keeps a set of key column sets at
    which the table is known complete: grouping its rows by such a set
    gives whole bags.  `assume { complete }`, and every other step that
    makes the table `Complete`, records the current key.
2.  **The table is `Complete` at any key that contains a recorded set.**
    A whole coarse bag holds each of its finer groups whole.  This is the
    rule that matters after a `demote`: a set the new key contains makes
    the result `Complete`, which is what removes the mode example's
    second `assume` once the first is written at `machine`.
3.  **Which stages keep the sets.**  `promote` keeps them, and records
    the key it refines when the input is `Complete`.  `demote` keeps the
    sets the new key still contains and drops the rest.  A reducing or
    windowing `map_bags` keeps them: it runs over whole groups and emits
    nothing for an absent one.  `assume` keeps them.  Every other stage
    clears them, keeping only what its own rules derive at its output
    key, as today.
4.  **No surface change.**  `assume { complete }` still claims the
    current key.  The program chooses the key by where it writes the
    claim, so the mode example writes it once, before the `promote`:

    ```mensura
    readings |> demote taken_at
             |> assume { complete }
             |> promote status
             |> map_bags |_, b| (.n = #b)
             |> demote status
             |> last (n, desc status)
    ```

    The two-`assume` form still checks.

## Formal status

In `formal/Mensura/Completeness/CompleteOver.lean`, with "complete at
`K`" for a table keyed by `K × D` read as
`FiberCompleteWrt (demote R) (demote T)`:

- Decision 2 is `fiberCompleteWrt_of_demote`.
- `promote` keeping the sets is `promote_keeps_coarse`; with decision 2
  it gives `promote_fiberCompleteWrt`, the row ADR 0035 left open.
- `map_bags` keeping them is `demote_fiberMap_fiberCompleteWrt`, for
  any strict fiber map, which both shapes of `map_bags` are.
- `demote` keeping the contained sets is not a separate lemma: the
  `demote` leaves the rows unchanged, and the fact is about grouping
  those rows by columns the `demote` does not touch.

Other stages are strict fiber maps too (`filter`, `flat_map`, `lookup`),
so the same lemma would let them keep the sets.  They clear them for
now: no program needs it yet.

## Consequences

- The mode recipe needs one `assume`, and it claims what the author
  means: every reading of a machine is here.
- A fact claimed at the finer key still does not survive the `demote`
  back.  Writing the `assume` after the `promote` keeps the two-claim
  form, which is correct and says more.
- The fact crosses view boundaries with the other qualifiers, so a view
  that reduces at a finer key and a view that coarsens it back compose.

## Alternatives considered

- **Keep the reducer's input fact at the coarser key (the issue's
  proposal).**  Unsound: a fact at `(machine, status)` permits an absent
  status group, which the `demote` turns into a gap.
- **ADR 0035's full alternative 3**: `assume { complete over k }` with an
  explicit key.  Not needed: placement already names the key, and the
  explicit form can claim a key the table does not have yet.
