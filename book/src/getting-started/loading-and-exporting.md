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

## How a cell is read

A cell holds a value the way a program writes it, without the quotes:

| Type | A cell |
|---|---|
| `text`, an enum | `operational` |
| `int` | `42`, `-7` |
| `real` | `0.82`, `.82`, `3`, `3.`, `1.5e-3` |
| `bool` | `true`, `false` |
| `date` | `2026-01-05` |
| `instant` | `2026-01-05T08:30:00Z` |

Spaces around a cell are ignored, and an empty cell is a missing value.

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

## When the files do not match the names

Real files rarely use the program's names.  A bindings file says which file
feeds each store and which header feeds each field.  Here one export of a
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

Pass it with `--load` in place of `--data`; the file names in it are relative
to the bindings file itself.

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
| a column | `header` | the header to read, the field's name by default |
| a column | `missing` | the missing texts of this column only |
| a column | `unit` | the unit a quantity's cells are written in |
| a column | `index` | number the rows instead of reading a column |
| a `[[load]]` entry | `collapse` | rows that repeat a key identically count once |

`[load.options]` sets the same three options for one file.  A bindings file
lists every store and registry of the program, and every field must find its
header: a misspelled header is an error, never a column of missing values.

A column whose cells may be malformed is better declared `text`.  Listing its
stray spellings under `missing` would make a malformed cell look like an absent
one.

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
