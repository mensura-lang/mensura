# Checking and running

The toolchain has two subcommands for working with a program: `check` proves it
is well typed, and `run` does that and then creates its stores.

## `mensura check`

`check` runs the whole front end (lex, parse, name resolution) and reports any
errors, but touches no database.  It is the fast feedback loop and what you
wire into CI.

```console
$ mensura check machines.mensura
```

A well-typed program prints nothing and exits zero.  When something is wrong,
`check` reports every problem it found rather than stopping at the first.
Suppose the store names a unit that was never declared:

```mensura,ignore
store machines {
  unit { Machne }   // typo: there is no unit by this name
  attr { commissioned: date }
}
```

`check` rejects it, pointing at the unresolved name.  Because resolution
collects all diagnostics in one pass, fixing the first error does not hide the
others behind it.

### Errors in a pipeline

A view is a pipeline of stages, and each stage changes the table's type: its
key, its columns, how many rows it has per key, and the facts the checker
tracks, such as whether each key's rows are all there.  When a stage is
rejected, the error comes with a note showing the table that stage received,
pointing at the stage that produced it.  Counting readings per machine
without saying the counts are whole:

```mensura,ignore
view counts {
  readings |> demote taken_at
           |> map_bags |_, b| (.n = #b)
}
```

```console
$ mensura check counts.mensura
error: a reducing `map_bags` needs completeness over the current key (a fold over a partial bag is silently wrong); establish it with `assume { complete }` first, after any `demote` or `group_by` that moves key columns out (a claim does not survive a coarsening below the key it was made at)
  --> counts.mensura:13:15
   |
13 |            |> map_bags |_, b| (.n = #b)
   |               ^^^^^^^^
note: `map_bags` receives this table: key (machine_id: text), columns (temperature: real, taken_at: instant), a bag per key, not complete; it stopped being complete at this stage: `demote` moved `taken_at` out of the key, and being complete at the old key says nothing of whether each bag at the new one holds every row
  --> counts.mensura:12:15
   |
12 |   readings |> demote taken_at
   |               ^^^^^^^^^^^^^^^
```

The note says what the `map_bags` saw, a bag of readings per machine, and
where that bag stopped being complete and why: the `demote` took `taken_at`
out of the key.  When the stage that lost a fact is further back, a second
note points at it.

A stage rejected only for a missing fact like this one still has a known
result, the table it would produce with the fact, so `check` goes on to the
stages after it and reports their errors too.  A stage whose result is
unknown, such as one that reads a column the table does not have, ends its
pipeline.

## `mensura describe`

`describe` prints what the checker knows about each table: its key, its
columns, how many rows it has per key, and whether each key's rows are all
there, with the reason: a registry, `closed`, `dense`, or an `assume`, at the
stage and view where it came from.  For a view it also says whether its rows
are [final](../windows/finality.md), and lists every `assume` it relies on,
in its own stages or in the views it reads, so a report can say what it
assumed.  Name tables to describe only those.  Here is the `counts` view once
`|> assume { complete }` follows its `demote`:

```console
$ mensura describe counts.mensura counts --stages
view counts
  key       machine_id: text
  columns   n: int
  rows      one row per key
  complete  yes, assumed by `assume { complete }` at 13:15
  final     no
  assumes   `assume { complete }` at 13:15
  reads     readings
  stages
    12:3    readings
      key (machine_id: text, taken_at: instant), columns (temperature: real), one row per key
    12:15   demote taken_at
      key (machine_id: text), a bag per key, not complete
    13:15   assume { complete }
      a bag per key, complete
    14:15   map_bags |_, b| (.n = #b)
      +n: int, -taken_at, -temperature, one row per key
```

`--stages` adds the table after each stage, as what changed from the stage
before.  A program that does not check is described as far as the checker got:
a failing view shows its stages up to the one that failed.  `--json` prints
the same facts as JSON, and `mensura check --json` prints the errors as JSON,
for tools that read them.

## `mensura run`

`run` first checks the program, then creates each store in a database.  A store
becomes a table whose primary key is its unit's key fields.

```console
$ mensura run machines.mensura --db machines.db
```

The `--db` flag chooses the SQLite file to create the stores in.  Omit it and
the database is held in memory, which is handy for a quick check that a program
not only types but also maps cleanly to storage:

```console
$ mensura run machines.mensura
```

Running never reaches the database if checking fails, so `run` is always safe
to use: a program that would not pass `check` creates nothing.

The stores it creates are empty.  The quickest way to run a program over data
is to hand `run` a directory of CSV files, which is the subject of [loading and
exporting files](loading-and-exporting.md).
