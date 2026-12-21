# Batch load and export

`mensura run` over a database needs one `mensura ingest` per store and
prints row counts only (`05-ingestion.md`, `04-processing-layer.md`).
This document specifies the other way to run a program: as a function
from CSV files to CSV files, with no database to name.

Decided in `docs/decisions/0058-batch-load-and-export.md`.  The cell
grammar is the scalar grammar of
`docs/decisions/0057-format-and-parse.md`.

## The function

```
batch(program, bindings, files, on_drop) -> outputs | errors
```

It lives in `mensura_runtime::batch`.  `program` is a resolved program,
`bindings` says which file feeds each store and which header feeds each
field, and `files` maps a file name to its bytes.  `outputs` holds the
export of every store as loaded and of every view; `errors` is every
load error found.

`on_drop` says what to do with a view output that cannot be computed
because a result is unrepresentable (ADR 0060) or a `lookup_total` row
found no match (ADR 0065).  `Stop`, the default,
fails the run naming every dropped output: the input is files the user
can fix and run again.  `KeepGoing` completes the run without them and
lists them in `outputs`.

The function reads no filesystem, clock, environment, or locale, so
equal arguments give equal bytes.  The command line, an agent harness,
and a browser playground are shells around it: each one only gathers
the files and writes the outputs.

`batch` runs over an in-memory `SqliteBackend`; `batch_on` takes any
empty `StorageBackend`.  The loader checks the data itself and never
relies on a database constraint to reject a row, so a backend without
SQLite changes nothing here.

## Bindings

The program declares the units, the keys, `attr` versus `attr*`, and
`domain`.  Bindings never restate any of it.

With no bindings file, a store `s` reads `s.csv` and every field reads
the header of its own name, dotted for a flattened key component
(`dept.code`).  A quantity field reads the header an export writes,
`floor_area [meter]` ("The unit of a quantity" below).

A field bound by its own name, with no bindings entry or with one that
gives no `header` and no `position`, reads a header spelled otherwise
when exactly one header normalizes to its name.  A header normalizes by
lowercasing it and turning every run of characters that are not letters
or digits into one `_`, with none at either end: `Happiness Rank` and
`happiness-rank` both read as `happiness_rank`, `Floor Area [meter]` as
`floor_area [meter]`, and `Dept Code` as the key component `dept.code`,
which normalizes to `dept_code` too.

- A header spelled exactly as the name wins over one that only
  normalizes to it.
- Two headers that both normalize to the name are an error naming both;
  the bindings then name the one meant.
- An explicit `header` is matched exactly, never normalized.
- A quantity's unit is still never assumed: a normalized header that
  states no unit, such as `Floor Area`, is an error unless the binding
  gives a `unit`.

A bindings file is TOML:

```toml
[options]
delimiter = ","        # one ASCII character; the default
missing   = [""]       # cell texts read as missing; the default
trim      = true       # trim each cell; the default
skip_lines = 0         # lines discarded before the table; the default
has_header = true      # the table starts with its header; the default

[[load]]
store = "reading"
file  = "readings.csv"

[load.columns]
"machine.id" = "Machine"
distance     = { header = "Dist", unit = "si.kilometer" }
country      = { missing = [] }
row          = { index = true }

[[floor]]
store  = "reading"
column = "at"
point  = "2026-03-01T00:00:00Z"
```

- A column is bound by a header name, or by a table holding `header`,
  `missing`, and `unit`.  Without `header` it reads the header of its
  own name.
- `missing` on a column replaces the file's spellings for that column.
- `unit` is the unit a quantity's cells are written in.
- `index = true` binds an `int` key field to the record's 1-based
  position, the header and skipped lines not counted.  It takes no
  other option.
- `position = n` binds a field to the `n`-th column, counted from 1,
  for a header that cannot name it ("The header" below).
- `skip_lines` and `has_header` say where the table starts in the file
  and whether it has a header ("The header" below).
- `[load.options]` overrides `[options]` for one entry.
- Several entries may name one file; each projects its own columns, and
  headers bound by no entry are ignored.
- `collapse = true` on an entry loads a key repeated with identical
  attributes as one row, for a wide file that repeats a store's columns
  (`docs/decisions/0064-repeated-keys-rejected-at-load.md`).  It is an
  error on an `attr*` store.
- An unknown key anywhere is an error.

The bindings must fit the program before any cell is read: every store
and registry has exactly one `load` entry, every bound column exists,
and every field's header exists in the file, optional attributes
included.  A misspelled header must not load as a column of missing
values.

### The unit of a quantity

A quantity is stored as its base-unit magnitude, and the loader never
assumes that a file is written that way.  The unit is stated by the
binding or by the header:

| Binding | Header | Result |
|---|---|---|
| no `unit` | `floor_area [meter]` | read as meters |
| no `unit` | `floor_area` | error: the unit is not stated |
| `unit = "si.kilometer"` | `floor_area` | read as kilometers |
| `unit = "meter"` | `floor_area [meter]` | read as meters: they agree |
| `unit = "si.kilometer"` | `floor_area [meter]` | error: they conflict |
| any | `floor_area [kilometer]` | error: no such header |

- `unit` is a constant expression evaluated in the program's scope, by
  `ResolvedProgram::scope`: an intrinsic base unit, a member of an
  imported module, a top-level `let`, or arithmetic over them.  It must
  be a positive quantity of the field's dimension.  The cell is
  multiplied by its base-unit magnitude, and a product that is not
  finite is a load error.
- A unit only scales.  A unit with an offset, such as degrees Celsius,
  is loaded as a plain `real` and converted in a view.
- The bracketed header is matched as text against the base unit and is
  never evaluated, so a data file cannot choose how its numbers are
  read.  A file whose header says `[kilometer]` is bound by naming that
  header and giving the `unit`.
- `unit` on a field that is not a quantity is an error.

**Not yet implemented.**  A column `template`, which is a
one-placeholder `parse` template
(`docs/decisions/0057-format-and-parse.md`).  A binding that carries
one is rejected.  Until a second use asks for it
(`docs/decisions/0068-dot-edge-reals-and-scalar-parse.md`, decision 4),
a column whose cells need a spec, such as grouped digits (`5,350,380`)
or a day-first date, is declared `text` and read in a view:
`.amount = parse[int!] "{:,}" r.amount`, discharging the failed value
with `!!` or testing it with `is invalid`.  A timestamp with no offset
(`2026-03-14 09:26:53`) needs no template: it loads into a `datetime`
column, and the view gives its zone with `calendar.instant_in`
(`docs/decisions/0073-civil-date-times-and-calendar-gaps.md`).

### The header

Decided in `docs/decisions/0070-loader-header-layout.md`.

- `skip_lines = n` discards the first `n` lines before any CSV is
  read.  A line ends as a record does, blank lines count, and the byte
  order mark is removed first, so `n` is what an editor shows above the
  table.  Discarded lines are never parsed.  A file with fewer lines is
  an error.
- After them the first record is the header.  With `has_header = false`
  there is none, and every record is as wide as the first.
- A header that appears more than once, blank or not, names no
  column.  It is ignored unless a field binds to it, through its own
  name or a `header`, which is an error naming every column the header
  heads and saying it is not unique.  A blank header that appears once
  is bound by name like any other, with `header = ""`, so it is found
  wherever its column sits.
- A column under a header that is not unique is bound with
  `position`.  Under a header the column at that position must carry
  the header the binding expects: its `header`, or the field's name,
  with the quantity rules below.  Any other header there is an error,
  since the columns may have moved.
  `position` on a header that appears once, and is not blank, is an
  error: it is bound by name.
- Without a header every field of the entry has a `position` and no
  `header`.  Only the cells' grammar checks such a column.
- A `position` beyond the header, or beyond the first record of a
  headerless file, is an error.
- Line numbers in errors count from the top of the file, skipped lines
  included.  A cell's column is named by its header when that header
  names one column, and by its position otherwise.

```toml
[[load]]
store = "reading"
file  = "line_export.csv"

[load.options]
skip_lines = 3

[load.columns]
row     = { header = "", position = 1 }
machine = "Machine"
count   = { header = "Output", position = 3 }
rate    = { header = "Output", position = 5 }
```

## Reading a file

- UTF-8, with a leading byte order mark ignored.  After `skip_lines`
  lines, the first record is the header, unless `has_header = false`.
- Records end at `\r\n`, `\n`, or a lone `\r`.  A quoted field may hold
  the delimiter, a record end, and a doubled quote.  Empty lines are
  skipped.
- Every record has as many fields as the header, or as the first
  record of a headerless file.
- A cell, and a header, is trimmed at both ends of every character with
  the Unicode `White_Space` property, unless `trim = false`.
- A cell whose text is one of its column's `missing` spellings is
  missing, quoted or not.
- Any other cell is read by the scalar grammar for the field's type,
  the grammar a literal, a JSON string, and a `mensura floor` argument
  share, so a `real` may start or end with its dot (`.5`, `5.`).  A
  quantity is a `real` in its column's unit.

## What the loader checks

Stores load in `domain` order, a referenced store first.

| Condition | Result |
|---|---|
| a key field is missing | error |
| a non-optional attribute is missing | error |
| `attr` store, a key repeats | error |
| `attr` store with `collapse`, a key repeats with identical attributes | one row |
| `attr` store with `collapse`, a key repeats with different attributes | error |
| `attr*` store, a key repeats | every row is kept |
| `attr` store of a unit with no fields, a second row | error |
| a unit reference has no row in its `domain` target | error |

`collapse` is what lets one wide file feed several stores: the
department columns of a file with one row per employee repeat, and load
as one row per department.  Without it a repeated line is a fault in the
file, and the service's rule that an identical re-sent row is a no-op
(`06-serving.md`) does not apply: that rule is about retried delivery,
not about a file's content.

A store of a unit with no fields
(`docs/decisions/0067-keyless-tables.md`) has the empty key, so its
file holds its value columns and at most one record: a second is a
repeated key.

Every error is collected, each naming the file, the record number and
line, and the header.  A reference into a store that itself failed to
load is not checked, since its errors would repeat the cause.  Any
error fails the run: nothing is evaluated.

The load of a store is one append into an empty table, so a `lateness`
contract admits every row in any order.  A floor is applied after the
load and only when the bindings declare it; none is inferred from the
data.

## Export

Every table exports the same way:

- **Columns.**  Key columns first, dotted, then the attributes: a
  store's as declared, a view's each by name.  A keyless table has no
  key column and is written with its value columns only: one row or
  none for a `singletons` table.
- **Header.**  The column name; for a quantity, the name and its base
  unit in brackets, `power [meter^2 * kilogram / second^3]`.
- **Rows.**  Sorted by each column in turn.  Numbers, dates, wall
  clocks, and instants sort by value, `false` before `true`, an ordered enum by
  position, text and a plain enum by code point, missing first.
- **Cells.**  The canonical text of the value, which the scalar grammar
  reads back; missing is an empty cell.  A `real` is written with the
  fewest digits that read back to the same value.
- **Bytes.**  UTF-8, no byte order mark, `\n` after every record,
  quotes only where a field needs them.

A present empty text and a missing text both export as an empty cell.

## Scaffolding a program

`mensura scaffold` turns a file into a store in two steps.  The first
shows what the file holds; the second, given what the file means,
writes the store:

```
mensura scaffold <csv>... [--delimiter <char>]
mensura scaffold <csv> (--key <column>,... | --by-position)
    --rows one|several (--complete | --partial)
    [--unit <name>] [--bindings <toml>] [--delimiter <char>]
```

Both read the files under the default options, except `--delimiter`
(one ASCII character, or `\t` for a tab).  Both live in
`mensura_runtime::batch::scaffold`, functions of the files' names and
bytes like `batch`.

A file cannot say what identifies a row, how many rows an entity may
have, or whether it lists every entity there is, and a store declares
all three.  A draft that answers them for the user answers them with
the weakest claims (a row's position, one row per key, not complete),
and an agent keeps the draft: in a pilot of the MCP server on ten
DABench questions, 39 of 50 programs kept a scaffold's position key,
none declared `attr*` or a `registry`, and the variants that repeat a
key or a record changed their output silently in 17 of them.  So
scaffolding asks, and checks the answers the data can refute.

### The profile

Without the decisions, `scaffold` prints, for each file, its rows and,
for each column: its field name, its inferred type, the rows where it
is empty, and whether its values repeat (how many values, and the most
rows one of them is on).  A field whose name is not its header spelled
exactly shows the header beside it, quoted as in a bindings file
(`urltoimage (header "urlToImage")`), so the file's own spelling stays
in view of whoever reports or binds the column.  It lists the pairs of
columns whose values together never repeat, when neither does alone, at
most three.  Then it states the decisions the second step takes, and
what each wrong key loses (below).  It writes nothing.

### The decisions

- **The key**: the columns that identify the entity a row is about
  (`--key`, by field name or header), or the record's position
  (`--by-position`), for a file whose rows are the entities, such as a
  log.  A key column must have a value on every row, and must not be
  `real`.  The key is a claim about meaning, all the columns that
  identify and only those, and each way of getting it wrong loses a
  check: a position key makes every row a new entity, so a duplicated
  or conflicting row is never caught; a key missing a column rejects
  rows that are fine; and a key with a column that does not identify
  (an attribute) splits a conflict into two entities, so it is not
  caught either.  The help and the profile say so, as consequences,
  not as advice.  The profile says which columns repeat but proposes
  no key: a column whose values do not repeat may be unique by
  accident.
- **Rows per key**: `one` (`attr`) or `several` (`attr*`).  `one` is
  refused when a key value repeats in the file, naming it and the
  records it is on.  `several` is refused with `--by-position`, under
  which each key is one record.
- **Completeness**: `--complete` when the file lists every entity there
  is, which declares a `registry`; `--partial` otherwise, a `store`.
  The data cannot confirm either, and the declaration's comment says
  the claim was the user's.

Every refusal names the file and the evidence, and the second step
prints nothing until every decision holds.

### The declaration

- **The store** is named by the file's name without its directories and
  extension, normalized as a header is (`World Happiness.csv` is
  `world_happiness`).
- **The unit** is named by `--unit`, or else, for one key column, by
  that column in `PascalCase` without a trailing `_id`
  (`machine_id` is `Machine`), and for several, by the store with
  `Key` after it.  The key columns are its fields.  Under
  `--by-position` it has one `int` field, `row`, bound with
  `index = true`, and is named by the store with `Row` after it.
- **A field** per other column, named by the header's normalized form,
  so that it binds with no entry.  A name that is not an identifier,
  such as `2019`, gets the prefix `column_`, and a blank header the name
  `column_<n>` by position; both are then bound by `header`.  A header
  that repeats is bound by `header` and `position`, and two headers that
  normalize alike are each bound by `header`.  A field, key fields
  included, whose name is not its header spelled exactly carries the
  header in a comment on its line (`urltoimage: text?  // header
  "urlToImage"`).  The comment is for the reader; binding does not read
  it.
- **The type** of a field is the first of `bool`, `int`, `real`,
  `date`, `datetime`, and `instant` whose grammar reads every present
  cell, and `text` otherwise.  An integer written with a leading zero
  (`007`) makes the column `text`, since the zero belongs to an
  identifier an `int` would drop.  A column with an empty cell is
  optional, and a comment says on how many rows it is empty.
- Nothing else is inferred: no enum, no quantity, no `domain`.  Those
  are claims about the data that the file cannot make.

With `--bindings`, the second step writes the file's `load` entry, with
its delimiter under the entry's own `options` when it is not a comma.
A bindings file that exists gets the entry appended, unless it already
loads that store, so a program's files are scaffolded one call each
into one bindings file.  A file is named relative to the bindings
file's directory when it lies under it, and as given otherwise.

## The command line

```
mensura run <file> --data <dir>   [--bind <store>=<file>]... [--out <dir>] [--show <name>]... [--max-errors <n>] [--keep-going]
mensura run <file> --load <toml>  [--bind <store>=<file>]... [--out <dir>] [--show <name>]... [--max-errors <n>] [--keep-going]
mensura run <file> --bind <store>=<file>... [--out <dir>] [--show <name>]... [--max-errors <n>] [--keep-going]
```

- `--data` uses the default bindings over a directory.  `--load` reads
  a bindings file, whose file names are relative to its own directory,
  or, when no file of that name is there, to the working directory.  A
  name that finds a file in both, and not the same one, is an error.
- `--bind <store>=<file>` reads a store from a file relative to the
  working directory, in place of the file `--data` or `--load` names
  for it, or as a new `load` entry with default options under `--load`.
  Alone, it runs under the default bindings with every other store read
  from the working directory.
- `--out` writes `<view>.csv` for every view.
- `--show` prints a view, or a store as loaded, as an aligned table
  built from the export's own cells.  The layout is not a stable
  format.
- `--max-errors` caps the load errors printed per store, 20 by default.
  The total is always printed.
- `--keep-going` completes a run whose views drop outputs, prints a
  warning naming each, and exits with status 3.  Without it the run
  stops with an error, exit status 1.  It applies to `--db` runs too.
- Either flag with `--db` is rejected.

## Validation

`crates/mensura-runtime/src/batch.rs` pins the three laws of the ADR
(determinism, agreement with `decode_jsonl` and `apply`, and the round
trip of an export under the default bindings) and holds the rejection
table.  It also pins that a dropped output stops the run by default and
is left out and reported under `KeepGoing`.  `batch/scaffold.rs` holds
that every scaffold resolves and loads its own files with the bindings
it wrote.
