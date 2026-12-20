# 0058: Batch load and export, `mensura run` as a function of files

## Status

Accepted.  Amended by `0060-undefined-and-unrepresentable.md`: a dropped
output stops the run by default, and `--keep-going` completes it.
Amended by `0064-repeated-keys-rejected-at-load.md`: a repeated key is
an error unless the entry sets `collapse`.
Extended by `0070-loader-header-layout.md`: lines before the header,
headerless files, and a repeated or blank header an error only where a
field binds to it.
Amended in `docs/toolkit/08-batch-io.md`, with no ADR of its own: a
bindings file's names fall back to the working directory (a name that
finds a different file in each is an error), `--bind` names a store's
file, and a field bound by its own name reads the one header that
normalizes to it.
Implemented, except the column `template` of decision 2, which
waits for the templates of `0057-format-and-parse.md`; a binding that
carries one is rejected.  Specified in `docs/toolkit/08-batch-io.md`.
Depends on step 1 of `0057-format-and-parse.md` (the shared
scalar grammar and one-placeholder `parse`).  Touches the CLI (`run`),
`mensura-runtime` (a new `batch` module), `docs/toolkit/05-ingestion.md`,
and `docs/toolkit/04-processing-layer.md`; adds a toolkit page on batch
I/O and a book page on loading and exporting.  No language surface and
no `formal/` work.

## Context

Getting rows in and results out takes one `mensura ingest` per store, in
`domain` order, over JSON Lines, against a database the user must name
each time; `mensura run` then prints row counts only, so reading a view
means opening the database by other means.  That is the right shape for
a service and the wrong one for drafting a pipeline over local files.

Three consumers need the same thing, a run from tables to tables with
nothing else involved: a person drafting locally, an agent harness whose
tools are "write file, run, read output", and a browser playground.
This ADR defines that run once, as a pure function, and makes each
consumer a shell around it.

## Decision

### 1.  One pure function

```
batch(program, bindings, files) -> outputs | errors
```

- `program` is a resolved program; `bindings` is decision 2; `files`
  maps a file name to its bytes.
- `outputs` maps the name of each view, and of each store as loaded,
  to the bytes of its export (decision 6).  `errors` is a non-empty
  list of load or evaluation errors.
- The result depends on the three arguments only: no filesystem, no
  database, no clock, no environment, no locale.  Equal arguments give
  equal bytes.

It lives in `mensura-runtime` and is written against `StorageBackend`.
The CLI passes an in-memory `SqliteBackend`.  A backend without SQLite,
which a WASM build needs, is a later slice and changes nothing here,
because decision 4 makes the loader, not the backend's constraints, the
owner of every load error.

### 2.  Bindings name files and columns, never meaning

The program declares units, keys, `attr` versus `attr*`, and `domain`.
Bindings only say which file feeds a store and which header feeds a
field.  The file form is TOML:

```toml
[options]
delimiter = ","        # one character; the default
missing   = [""]       # cell texts read as missing; the default
trim      = true       # trim each cell; the default

[[load]]
store = "reading"
file  = "readings.csv"

[load.columns]
"machine.id" = "Machine"
taken        = { header = "Date", template = "{:%d-%b-%Y}" }
distance     = { header = "Dist", unit = "si.kilometer" }
country      = { missing = [] }
row          = { index = true }
```

- A field is addressed by its column name, dotted for a flattened key
  component (ADR 0032).
- A field absent from `columns` binds to the header of the same name.
- `template` is a one-placeholder `parse` template for the field's
  type.
- `missing` on a column replaces the file's spellings for that column,
  so a `text` column can keep `NA`, or the empty text with
  `missing = []`.
- `unit` says which unit the cells of a `D[real]` field are written in.
  It is a constant expression in the program's scope (`si.kilometer`,
  `60.0 * si.minute`, a top-level `let`), positive and of dimension `D`;
  the cell is multiplied by its base-unit magnitude.  It scales only:
  a unit with an offset, such as degrees Celsius, is converted in a
  view.  On any other field it is an error.
- A column takes no other option.
- `index = true` binds an `int` key field to the record's 1-based
  position in the file.  It states that a row is an entity.
- Several `[[load]]` entries may name one file; each projects its own
  columns.  Headers bound by no entry are ignored.
- `[options]` may be repeated inside a `[[load]]` entry to override it
  for that file.
- Every store and registry of the program has exactly one entry, and
  every field of it is bound to a header that exists, optional
  attributes included: a misspelled header must not load as a column of
  missing values.  Anything else is an error before any cell is read.

**The unit of a quantity is never assumed.**  It is stated by the
binding's `unit` or by the header, which then reads as decision 6
writes it: the name and the base unit in brackets, matched as text and
never evaluated.  For a field `floor_area: length[real]`:

| Binding | Header | Result |
|---|---|---|
| no `unit` | `floor_area [meter]` | read as meters |
| no `unit` | `floor_area` | error: the unit is not stated |
| `unit = "si.kilometer"` | `floor_area` | read as kilometers |
| `unit = "meter"` | `floor_area [meter]` | read as meters: they agree |
| `unit = "si.kilometer"` | `floor_area [meter]` | error: they conflict |
| any | `floor_area [kilometer]` | error: no such header |

A file whose own header says `[kilometer]` is bound by naming that
header and giving the `unit`, so the unit that scales a number is
always written in the bindings or is the base unit.

**Default bindings.**  With no bindings file, a store `s` binds to
`s.csv`, every field to the header of its name, under the default
options.  A quantity field therefore needs the bracketed header.

### 3.  Reading a cell

- The file is UTF-8; a leading byte order mark is ignored.  Records and
  quoting follow RFC 4180, with `\r\n`, `\n`, or a lone `\r` ending a
  record.  The first record is the header; a repeated header name is an
  error.
- A cell is trimmed at both ends of every character with the Unicode
  `White_Space` property, before anything else reads it, as the `trim`
  of issue #112 does; `trim = false` in `[options]` turns this off.
- A cell whose text is one of its column's `missing` spellings is
  missing.  Quoting does not change this.
- Any other cell is read by `parse[T!]` with the field's template,
  `"{}"` by default.  A cell outside the template's language is a load
  error.  Text and enum cells are NFC-normalized first (ADR 0054).
- A `D[real]` cell is a `real` in the unit decision 2 fixes for its
  column, stored as the base-unit magnitude, as in ADR 0034 decision 6.
  A cell whose base-unit magnitude is not finite is a load error.

### 4.  The loader checks the data against the declarations

Stores load in `domain` order.  The loader, not the database, detects
and reports:

| Condition | Result |
|---|---|
| a key field is missing | error |
| a non-optional attribute is missing | error |
| `attr` store, a key repeats with identical attributes | one row |
| `attr` store, a key repeats with different attributes | error naming the key |
| `attr*` store, a key repeats | every row is kept |
| a unit reference has no row in its `domain` target | error naming the key |

Each error names the file, the record number, the header, and the cell
text where one applies.  `batch` returns every error; how many are
printed is the shell's choice (decision 7).  Any error fails the whole
run: no view is evaluated.

A load into a registry is its entire intake, so its completeness by
mechanism (ADR 0033) is a claim about the file.

### 5.  Lateness and floors

The load of a store is one append into an empty table.  A `lateness`
contract compares each row against the watermark as of intake
(ADR 0041), which is unset, so every row is admitted in any order.

Bindings may declare floors, applied after the load:

```toml
[[floor]]
store  = "reading"
column = "at"
point  = "2026-03-01T00:00:00Z"
```

`point` is read by the scalar grammar.  No floor is inferred from the
data: the end of a file does not say that a quiet entity has stopped
(ADR 0041 decision 4).  Without a floor, the last windows of each grain
stay open, exactly as in a served program.

### 6.  Export

Each table is written as CSV:

- **Columns.**  Key columns first, dotted, in key order; then
  attributes in the view's column order.
- **Header.**  The column name; for a quantity, the name followed by
  its base unit in brackets, `power [meter^2 * kilogram / second^3]`,
  spelled as diagnostics spell a dimension with each base dimension
  replaced by its unit.
- **Rows.**  Sorted by key, then by the remaining columns.  `int`,
  `real`, `date`, and `instant` sort by value, `bool` with `false`
  first, an ordered enum by position
  (ADR 0055), `text` and a plain enum by code point; missing sorts
  first.
- **Cells.**  `format "{}"` of the value; a quantity as its base-unit
  magnitude; missing as an empty cell.
- **Bytes.**  UTF-8, no byte order mark, `\n` after every record,
  quotes only where RFC 4180 requires them.

A present empty text and a missing text both export as an empty cell.
CSV cannot tell them apart; this is the one loss.

### 7.  The CLI shell

```
mensura run <file> --data <dir>   [--out <dir>] [--show <name>]... [--max-errors <n>]
mensura run <file> --load <toml>  [--out <dir>] [--show <name>]... [--max-errors <n>]
```

- `--data` uses the default bindings over `<dir>`.  `--load` reads a
  bindings file; its file names are relative to its own directory.  The
  two are exclusive.
- `--out` writes `<view>.csv` for every view.  Stores are not written.
- `--show` prints a view, or a store as loaded, to standard output as
  an aligned table, from the same rows and cell texts as the export.
  Its layout is for people and is not a stable format.
- `--max-errors` is how many load errors are printed per store, 20 by
  default; the total is always printed.
- Either flag with `--db` is rejected: a batch run is a function of its
  files, and a registry load claims the whole population.
- With neither flag, `run` behaves as it does today.

## Laws

Tests pin three:

1. **Determinism.**  `batch` over equal arguments returns equal bytes.
2. **Agreement with ingestion.**  Loading a file equals ingesting the
   same rows as JSON Lines into an empty database and running the
   program.
3. **Round trip.**  For a table with a store's schema and no present
   empty text, loading its export under the default bindings returns
   the same rows.

## Consequences

- The agent harness and a local user run the same command; the
  bindings file is what the harness generates per task.
- A playground is `batch` compiled to WASM with editor panes as
  `files`.  It needs the SQLite-free backend and nothing else from this
  ADR.
- A column whose cells may be malformed is declared `text` and parsed
  in a view, where a bad cell is a `!` the program must handle
  (ADR 0056).  Listing its stray spellings as `missing` would merge
  malformed with absent.  The book page gives this advice.
- `mensura ingest`, `serve`, and `deploy` are unchanged.
- Load errors join the stable diagnostic codes when machine-readable
  diagnostics land.

## Alternatives considered

1. **A separate loader option language** (date formats, decimal marks).
   Rejected by `0057-format-and-parse.md`: a column option is a
   template.
2. **A `load` statement in the language.**  Rejected for the reason of
   ADR 0034 decision 1: intake is not program text.
3. **A floor at the end of the data, by default.**  Rejected: it
   guesses the one fact ADR 0041 requires to be declared.
4. **Loading into a persistent database.**  Deferred.  It needs a rule
   for a second load into a registry, which a one-shot run never meets.
5. **Trimming inside `parse`.**  Rejected: padded output would not read
   back, a text would lose its outer whitespace, and the JSON decoder
   would inherit both.  `parse` stays strict; the loader trims, and an
   expression trims with the text module of issue #112.
6. **Reading a bare quantity header as the base unit.**  Rejected: a
   file in kilometers would load as meters with no error, the kind of
   mistake the language exists to catch.
7. **Evaluating the unit in a header's brackets.**  Rejected: the data
   file would decide how its own numbers are read, and a wrong unit
   there would be silent again.

## Open questions

- Inferring a store declaration from a wide CSV header.
- A `unique` option that turns an identical repeated key into an error.
- Parquet, for input and for export.
- Selecting which views `--out` writes.
