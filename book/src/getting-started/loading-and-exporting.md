# Loading and exporting files

A program with stores and views is only interesting over data.  The quickest
way to give it some is `mensura run` with a directory of CSV files: every store
is loaded from its file, every view is evaluated, and the results come back as
a table on the screen or as CSV files.  No database is involved.

## A program and its files

This program declares the machines of a plant, the inspections each one
received, and a view that counts them:

```mensura
{{#include ../examples/batch-inspections.mensura}}
```

Each store and registry reads the file of its own name, and each field reads
the column whose header is the field's name.  So `machines` reads
`machines.csv`:

```csv
id,commissioned,status
m-01,2026-01-05,operational
m-02,2026-02-11,failure
```

and `inspections` reads `inspections.csv`.  Its key refers to a machine, and a
reference is one column per key field of the unit it names, written with a dot:

```csv
machine.id,visit,score
m-01,1,0.82
m-01,2,
m-02,1,0.4
```

The second inspection has no score.  `score` is declared `real?`, so the empty
cell loads as a missing value.

## Running over a directory

`--data` names the directory holding the files.  `--show` prints a view:

```console
$ mensura run inspections.mensura --data . --show coverage
loaded store machines (2 rows)
loaded registry inspections (3 rows)
evaluated view coverage (2 rows)

coverage (2 rows)
machine.id  inspections  scored
----------  -----------  ------
m-01        2            1
m-02        1            1
```

`--show` may be repeated, and it also accepts a store, which prints the rows as
they were loaded.  `--out` writes one CSV file per view into a directory:

```console
$ mensura run inspections.mensura --data . --out results
$ cat results/coverage.csv
machine.id,inspections,scored
m-01,2,1
m-02,1,1
```

A run depends only on the program and the files.  The same inputs always give
the same bytes: rows are sorted by key, and each value is written the one way
the language writes it.

## Starting from a file

`mensura scaffold` writes a store for a CSV file in two steps.  First it shows
what the file holds:

```console
$ mensura scaffold data/survey.csv
`data/survey.csv`: 3 rows
  respondent (header "Respondent")      text      no value repeats
  age (header "Age")                    int       no value repeats
  weekly_hours (header "Weekly Hours")  real      no value repeats
  commute_mode (header "Commute Mode")  text      empty on 1 row; no value repeats

A file cannot say what it means.  Declare one file by saying:
  --key <columns> | --by-position   what identifies the entity a row is about
  --rows one | several              how many rows an entity may have
  --complete | --partial            whether the file lists every entity there is
The key is the columns that identify what a row is about, all and only those.
  by position     every row is a new entity: a duplicated or conflicting row
                  is never caught
  a column short  rows that are fine are rejected
  a column extra  a column that does not identify splits a conflict into two
                  entities, so it is never caught
```

A store declares three things no file can say: which columns identify the
entity a row is about, how many rows an entity may have, and whether the file
lists every entity there is.  The profile proposes no key, since a column
whose values do not repeat may be unique by accident; [What the key gives
up](../modelling/stores.md#what-the-key-gives-up) says what each choice
costs.  So you say them, and scaffolding writes the store:

```console
$ mensura scaffold data/survey.csv --key respondent --rows one --partial --bindings load.toml
// From `data/survey.csv`: 3 rows, keyed by `respondent`, one row per key.
// `commute_mode` is optional: it is empty on 1 row.
unit Respondent {
  respondent: text  // header "Respondent"
}

store survey {
  unit { Respondent }
  attr {
    age: int             // header "Age"
    weekly_hours: real   // header "Weekly Hours"
    commute_mode: text?  // header "Commute Mode"
  }
}
note: wrote load.toml; save the declarations and run them with `mensura run <file> --load load.toml`
```

Each field takes its header's name in lowercase, with `_` for spaces and
punctuation, and a field named so finds its column with no bindings
([When the files do not match the names](#when-the-files-do-not-match-the-names)).
Where the two are spelled apart, both the profile and the declaration show
the header as the file writes it, so the field `weekly_hours` is still the
column `Weekly Hours`.  A column with an empty cell is optional.

- **`--key`** names the columns that identify the entity, by field name or
  header, separated by commas.  For a file whose rows are themselves the
  entities, such as a log, `--by-position` keys each row by its place in the
  file instead, which the bindings declare.
- **`--rows several`** declares `attr*`, a bag of rows per key, and
  `--rows one` declares `attr`.
- **`--complete`** declares a [registry](../modelling/registries.md), for a
  file that lists every entity there is; `--partial` declares a store.

Scaffolding checks what the data can refute.  It refuses a key column with an
empty cell, and `--rows one` when a key repeats, naming the value and the
records it is on.  Whether a file is complete it cannot check: that claim is
yours, and the declaration's comment says so.  It never declares an enum, a
quantity, or a reference to another store, which only you can know.

It declares one file at a time.  With `--bindings`, each call adds the file's
entry to the same bindings file, so a program with several files has one.

A file separated by something other than commas says so with `--delimiter`,
such as `--delimiter ';'`, or `--delimiter '\t'` for tabs.  The bindings then
record it, so the run reads the file the same way.

## How a cell is read

A cell holds a value the way a program writes it, without the quotes:

| Type | A cell |
|---|---|
| `text`, an enum | `operational` |
| `int` | `42`, `-7` |
| `real` | `0.82`, `.82`, `3`, `3.`, `1.5e-3` |
| `bool` | `true`, `false` |
| `date` | `2026-01-05` |
| `instant` | `2026-01-05T08:30:00Z`, `2026-01-05 09:30:00+01:00` |
| `datetime` | `2026-01-05T08:30:00`, `2026-01-05 08:30:00.250` |

Spaces around a cell are ignored, and an empty cell is a missing value.
A timestamp with no offset is a `datetime`, a clock reading: it does not
load into an `instant` column, and the view says which zone the clock
was in with `calendar.instant_in` (see
[Dates and times](../transforming/calendar.md)).

A cell written another way, such as `12,500` with a thousands separator or
`05/01/2026` with the day first, does not load into an `int` or a `date`.
Declare that field `text` and read it in a view with
[`parse`](../transforming/parse.md), which says exactly which spelling it
expects and marks every cell that does not match.

## Quantities and their units

A quantity such as `distance: length[real]` is a number in some unit, and a
load never guesses which.  The file says so in its header, or the bindings
file of the next sections does.

Without bindings, the header names the base unit in brackets, which is also
what an export writes:

```csv
id,distance [meter]
t-01,1250
```

A plain `distance` header is an error, because nothing states the unit.  So is
`distance [kilometer]`: the bracket is only ever the base unit.  A file in
another unit keeps its plain header and gets a `unit` in the bindings:

```toml
[load.columns]
distance = { unit = "si.kilometer" }
```

Each cell is then read in kilometers and stored in meters.  The unit is an
expression in the program's own scope, so it can be a unit the program imports
(`si.kilometer`), one it defines with `let`, or arithmetic over them
(`60.0 * si.minute`).  It must have the field's dimension: `si.minute` on a
length is an error before any cell is read.

A unit only scales.  A temperature in degrees Celsius is not a multiple of a
kelvin, so it is loaded as a plain `real` and converted in a view.

## What a load rejects

The program says what the data must look like, and the load holds every file to
it.  Suppose `inspections.csv` has a visit number that is not a number and an
inspection of a machine that `machines.csv` does not list:

```console
$ mensura run inspections.mensura --data .
error: inspections.csv, record 2 (line 3), column `visit`: `one` is not an integer
error: inspections.csv, record 3 (line 4): `machine` refers to a Machine that `machines` does not hold (`machine.id` = m-03)
2 errors; no output was written
```

Every problem is reported, not only the first, and no view is evaluated over a
file that has any.  A load rejects:

- a cell that does not read as its field's type;
- a missing key field, or a missing attribute that is not declared with `?`;
- two rows with the same key, in a store declared with `attr`, even when
  they agree in every column;
- a second row of a [single-row store](../modelling/stores.md#a-single-row-store),
  whose file holds its value columns and one record;
- a reference to a row its `domain` store does not hold;
- a file without a column for one of the store's fields;
- a field whose header, blank or not, appears more than once, so that it
  names no one column
  (see [When the header is not clean](#when-the-header-is-not-clean));
- a quantity whose unit nothing states.

A store declared with `attr*` keeps every row.  A file that repeats a
store's rows on purpose says so in its bindings, as the next section
shows.

At most 20 errors are printed per store; `--max-errors` changes that.

## When a result is too large

Files that load can still make a view compute a value its type cannot
hold, such as a product of two `int`s past the `int` range.  The run stops
at the view and names the key:

```console
$ mensura run meters.mensura --data .
error: view `energy`: dropped (id = m-07): `total`: integer overflow in `*`
1 error; no output was written
```

`--keep-going` finishes the run without that key, and without what other
views compute from it, prints each as a warning, and exits with status 3
so that a script can tell a partial run from a clean one.  To handle large
values in the program instead, see
[`try`](../transforming/missing-and-invalid.md#catching-a-result-too-large-try).

A `lookup_total` whose row finds no match stops the run the same way,
naming the key it could not find, and `--keep-going` finishes without the
view (see [Looking up another table](../splitting/lookup.md#lookup-or-lookup_total)).

## A file read as one population

Some files are one population with nothing that tells their rows apart,
such as a log of temperature readings:

```csv
temperature
20.5
21.0
19.5
24.0
21.0
```

Declare it as a registry of a unit with no fields, keeping every row with
`attr*`:

```mensura
{{#include ../examples/batch-population.mensura}}
```

The registry has no key, so all its rows form one bag, and a
[registry](../modelling/registries.md) is complete at its own key.  A
statistic over the whole file therefore needs no `demote` and no
`assume { complete }`, and the default bindings load it, since there is no
key column to read.  The sample standard deviation fails on fewer than two
rows, and the division fails when it is zero, so each is marked missing with
`!! missing`:

```console
$ mensura run readings.mensura --data . --show temperature_stats --show scored
loaded registry readings (5 rows)
evaluated view temperature_stats (1 row)
evaluated view scored (5 rows)

temperature_stats (1 row)
mean  sd
----  -----------------
21.2  1.680773631397161

scored (5 rows)
temperature  z
-----------  -------------------
19.5         -1.0114389994248398
20.5         -0.4164748821161103
21           -0.1189928234617455
21           -0.1189928234617455
24           1.6658995284644433
```

Declared as a `store`, the same file would need `assume { complete }`
before the `map_bags`: the claim that the file holds the whole population
is the program's to make, and `registry` makes it.  A keyless table cannot
be split, partitioned, or looked up row by row; when the rows must be told
apart, give the unit an `int` field and number the rows with
`index = true`, as the next section shows.

## When the files do not match the names

Real files rarely use the program's names.  A field still finds a header that
is spelled differently, as long as exactly one header reads as its name once
lowercased, with each run of spaces and punctuation as one `_`: `weekly_hours`
reads the column headed `Weekly Hours`, and `machine.id` the one headed
`Machine ID`.  A header spelled exactly as the field wins, and two headers that
both read as it are an error that names them.  When the names differ more than
that, or you would rather keep your own, a bindings file says which file feeds
each store and which header feeds each field.  Here one export of a
maintenance log, `log.csv`, feeds both tables:

```csv
Machine;Commissioned;State;Score
m-01;2026-01-05;operational;0.82
m-01;2026-01-05;operational;n/a
m-02;2026-02-11;failure;0.4
```

```toml
[options]
delimiter = ";"

[[load]]
store    = "machines"
file     = "log.csv"
collapse = true

[load.columns]
id           = "Machine"
commissioned = "Commissioned"
status       = "State"

[[load]]
store = "inspections"
file  = "log.csv"

[load.columns]
"machine.id" = "Machine"
visit        = { index = true }
score        = { header = "Score", missing = ["n/a"] }
```

Pass it with `--load` in place of `--data`.  A file name in it is looked up
beside the bindings file first and then in the directory you run from; a name
that finds a different file in each is an error, rather than a guess.
`--bind` names a store's file on the command line instead, from the directory
you run from, and may be repeated:

```console
$ mensura run inspections.mensura --load load.toml --bind inspections=exports/march.csv
```

```console
$ mensura run inspections.mensura --load load.toml --show inspections
loaded store machines (2 rows)
loaded registry inspections (3 rows)
evaluated view coverage (2 rows)

inspections (3 rows)
machine.id  visit  score
----------  -----  -----
m-01        1      0.82
m-01        2
m-02        3      0.4
```

Three things happened here:

- `machines` took one row per machine.  The log repeats `m-01` on every
  inspection, and `collapse = true` lets the repeats count once, because
  they agree in every column `machines` reads.  A repeat that disagrees is
  still an error.
- `visit = { index = true }` numbered the inspections by their position in the
  file, since the log has no column that identifies one.
- `missing = ["n/a"]` made `n/a` a missing score.

The options are:

| Where | Option | Meaning |
|---|---|---|
| `[options]` | `delimiter` | the character between cells, `,` by default |
| `[options]` | `missing` | the cell texts that mean missing, `[""]` by default |
| `[options]` | `trim` | whether spaces around a cell are ignored, `true` by default |
| `[options]` | `skip_lines` | the lines before the table, `0` by default |
| `[options]` | `has_header` | whether the table starts with a header, `true` by default |
| a column | `header` | the header to read, the field's name by default |
| a column | `position` | the column's place, counted from 1, when its header cannot name it |
| a column | `missing` | the missing texts of this column only |
| a column | `unit` | the unit a quantity's cells are written in |
| a column | `index` | number the rows instead of reading a column |
| a `[[load]]` entry | `collapse` | rows that repeat a key identically count once |

`[load.options]` sets the same five options for one file.  A bindings file
lists every store and registry of the program, and every field must find its
header: a misspelled header is an error, never a column of missing values.

A column whose cells may be malformed is better declared `text`.  Listing its
stray spellings under `missing` would make a malformed cell look like an absent
one.

## When the header is not clean

Exported files often start with a title, put a blank header over a column of
labels, repeat a header, or end every line with empty cells.  This register of
machines has all four:

```csv
Fleet register, plant 2
Exported 2026-03-01 06:00

,Commissioned,State,Notes,Notes,,
m-01,2026-01-05,operational,,,,
m-02,2026-02-11,failure,belt,replaced,,
```

and the inspections come from a device that writes no header at all:

```csv
m-01,1,0.82
m-01,2,
m-02,1,0.4
```

```toml
[[load]]
store = "machines"
file  = "register.csv"

[load.options]
skip_lines = 3

[load.columns]
id           = { header = "", position = 1 }
commissioned = "Commissioned"
status       = "State"

[[load]]
store = "inspections"
file  = "visits.csv"

[load.options]
has_header = false

[load.columns]
"machine.id" = { position = 1 }
visit        = { position = 2 }
score        = { position = 3 }
```

- `skip_lines = 3` drops the title, the note, and the blank line.  They are
  dropped as lines, without being read as CSV, and line numbers in errors
  still count them.
- A header that appears more than once names no column.  Nothing here reads
  `Notes` or the blank trailing columns, so they are ignored like any header
  nobody binds.
- The machine ids sit under a blank header, and this file has three, so `id`
  is bound by its `position` and the header it expects there.  Without the
  `position`, the load refuses to guess which blank column was meant:

```console
$ mensura run inspections.mensura --load load.toml
error: `register.csv` has a blank header at columns 1, 6, 7, which is not unique, so it cannot name the column of `machines.id`; bind it with a `position`
1 error; no output was written
```

A `position` is checked against the header it expects, so a file whose
columns moved is an error, not a different column:

```console
error: column 1 of `moved.csv` has the header `Commissioned`, but `machines.id` expects a blank header; the columns may have moved
```

A `position` is only for a header that cannot name its column.  On a header
that appears once, other than a blank one, it is an error: bind that column by
name, so that it keeps loading when columns are added or reordered.

A blank header that appears once names its column too.  Without the trailing
empty cells, the register's header would be `,Commissioned,State,Notes,Notes`,
and the ids could be bound by name:

```toml
[load.columns]
id           = { header = "" }
commissioned = "Commissioned"
status       = "State"
```

That binding finds the blank header wherever it is, so it keeps loading if a
later export moves the id column to the end, where a `position` would fail.

`has_header = false` reads every record as data.  Each field is then bound by
its `position` alone, and nothing but the cells' types can notice a file whose
columns moved, so prefer a header whenever the file has one.

## Closing windows

A registry with a `lateness` contract keeps its last windows open until
something says the data is complete through a point
([Finality and the grid](../windows/finality.md)).  A file does not say that by
ending, so a bindings file declares it:

```toml
[[floor]]
store  = "readings"
column = "taken_at"
point  = "2026-03-01T00:00:00Z"
```

With the files loaded and the views on the screen, the rest of the book looks
more closely at the pieces you have been using.  We start with [units and
keys](../modelling/units.md).
