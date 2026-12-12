# 0070: Where the header is, and binding the columns it cannot name

## Status

Accepted and implemented.  Extends decisions 2 and 3 of
`0058-batch-load-and-export.md` (two file options, one column option,
and a narrower rule for repeated headers).  Touches the bindings
reader and the loader in `mensura-runtime` (`batch/file.rs`,
`batch/load.rs`), `docs/toolkit/08-batch-io.md`, and the book page on
loading.  No language surface, no change to ingestion, export, or
`formal/`.

Amended 2026-12-12 (PR #PRNUM): a blank header that appears once is
bound by name, as any unique header is, instead of only by `position`.
A binding by name survives the columns being reordered, where a
`position` fails the expected-header check.  Decision 2 and the table
of decision 4 say so; only a blank header that is not unique still
needs a `position`.

## Context

The loader of ADR 0058 reads the first record of a file as its header
and refuses a header that names a column twice.  Exported files often
break both assumptions:

- lines before the header: a title, a note on how the file was made, a
  blank line;
- blank header names, often several (a header ending in `,,,` from
  trailing delimiters, or a first column of row labels left unnamed),
  and the same name written twice;
- no header at all, in raw dumps from devices and older tools.

Such a file fails before a view runs ("has the header `` twice").  The
only workaround inside a program is to bind each whole line as one
`text` field and split it by position in a view.  That throws away
the property bindings exist to keep: a field is found by its header's
name, so a file whose columns are reordered, or gain a column, still
loads correctly, and a file that lost one fails.

ADR 0068 decision 4 deferred per-column templates until a second use.
That deferral was cheap because the composition exists: a column read
as `text` and parsed in a view means the same thing.  The needs here
are of another kind.  They are about where the table sits in the file
and how its columns are found, and nothing in a program can express
them, since the load fails first.  They need file-level options.

## Decision

### 1.  `skip_lines` and `has_header`, two file options

`[options]`, and `[load.options]` for one entry, gain two keys:

```toml
[options]
skip_lines = 0       # lines discarded before the table; the default
has_header = true    # the table's first record is its header; the default
```

- **`skip_lines = n`** discards the first `n` lines of the file before
  any CSV is read.  A line ends at `\r\n`, `\n`, or a lone `\r`, as a
  record does; a leading byte order mark is removed first, and blank
  lines count, so `n` is the number of lines an editor shows above the
  table.  Discarded lines are never parsed: a quote or a delimiter in a
  title line means nothing.  A file with fewer than `n` lines is an
  error.
- After the skip, empty lines are skipped and the first record is the
  header, as today.  With **`has_header = false`** there is none: every
  record is data, and every record has as many fields as the first.
- The defaults read every file as ADR 0058 does.

The loader never looks for the header: it does not guess which line
holds it from widths or types.  The bindings state the layout, so two
runs over one file read the same table.  Like `delimiter`, both keys
may be set for every file in `[options]` and overridden per entry;
entries that name one file read it under their own options.

Diagnostics keep counting lines from the top of the file, skipped lines
included, so a line number in an error is the line an editor shows.
Record numbers, and `index = true`, count data records only: the
header and the skipped lines are not records.

### 2.  A blank or repeated header is an error only where it is bound

A header name that is blank, or that appears more than once, cannot
identify a column.  The file still loads as long as no field binds to
that name: such columns are ignored, as unbound headers already are.
A header ending in `,,,` and a row-label column nobody reads are no
longer errors.

A field that binds to such a name, through its own name or a `header`,
is an error, because the name does not say which column it means.
Taking the first match, or the only non-empty one, would pick a column
by position with nothing in the bindings saying so.

A blank header that appears once does say which column it means, so
`header = ""` binds it by name, like any unique header: it is found
wherever it sits, and the file still loads when its columns are
reordered.  Only a blank header that is not unique is an error when
bound, the same error as a repeated name.  `position` on a unique
blank header stays allowed and checked as decision 3 says.

### 3.  `position` binds a column the header cannot name

A column binding gains `position`, the column's 1-based place in the
record:

```toml
[options]
skip_lines = 3

[[load]]
store = "reading"
file  = "line_export.csv"

[load.columns]
row     = { header = "", position = 1 }
machine = "Machine"
count   = { header = "Output", position = 3 }
rate    = { header = "Output", position = 5 }
```

over a file such as

```
Line export, plant 2
Generated 2026-03-01 06:00

,Machine,Output,Shift,Output,,
1,M-01,412,A,0.98,,
2,M-02,388,A,0.95,,
```

where `Output` names both a count and a rate, and `Shift` and the
two trailing blank columns are not bound.

Under a header, `position` always comes with the header it expects:
the binding's `header`, or the field's own name without one, with the
quantity header rules of ADR 0058 decision 2 unchanged.  The loader
checks that the header at that position is that text, and refuses the
file otherwise.  So position binding is stated in the bindings, it is
checked against the file, and it is only allowed where a name cannot
do the job:

- `position` on a header that appears once, and is not blank, is an
  error: bind it by name.  A program cannot become position-dependent
  where it need not be.
- `position` beyond the header's width is an error.
- `position` with `index = true` is an error.

What position binding cannot catch is two columns with the same
header, or two blank ones, trading places.  That is the residual risk
of such a file, and the bindings make it visible: every positional
field is written with its position.

**Without a header** (`has_header = false`), `position` is the only
way to bind: every field of the entry needs one, `header` on a column
is an error, and a field with no binding is an error, since there is
no name to default to.  Nothing checks a headerless column but its
cells' grammar, so a reordered headerless file whose types agree loads
wrongly.  That is the format's limit; it is admitted because such files
exist and the alternative is the whole-line workaround, which checks
less.

### 4.  What the loader still refuses

Everything ADR 0058 and ADR 0064 refuse, plus the errors above.  Each
names the file and the field; the direction of the messages:

| Condition | A message says |
|---|---|
| fewer lines than `skip_lines` | how many lines the file has, and `skip_lines` |
| a bound header, blank or not, is not unique | the field, the header, every column it appears at, that it is not unique, and to bind it with a `position` |
| the header at a `position` differs | the field, the position, the header expected and the header found, and that the columns may have moved |
| `position` on a unique header that is not blank | that the header is unique and to bind it by name |
| `position` beyond the header | the position and the header's width |
| no header, a field without `position` | that the file has no header, and to give the field a `position` |
| no header, a column with `header` | that the file has no header to match |
| a record of another width | the record, its width, and the header's (or the first record's) |

Messages speak of lines, columns, and headers as the file shows them:
positions and line numbers are 1-based, and a blank header is shown as
blank, not as an empty pair of backticks with nothing to read.  As
everywhere, no message carries an ADR number.

### 5.  Interactions

- **Ingestion.**  `mensura ingest` and `decode_jsonl` read name-keyed
  records, which have neither header lines nor positions; nothing in
  `docs/toolkit/05-ingestion.md` changes.  The options only decide
  which cell feeds which field, so ADR 0058's agreement law still
  holds: the rows a file loads equal the same rows ingested.
- **Keys.**  A field bound by position may be a key field, read and
  checked as any other.  Skipped lines and the header are not records,
  so they never count toward the repeated-key rule of ADR 0064 or the
  single row of a keyless store (ADR 0067).
- **`parse`.**  A column found by position is read by the same scalar
  grammar and `missing` spellings.  A column whose cells need a spec is
  still declared `text` and parsed in a view (ADR 0068 decision 4), and
  a whole-line `text` field split in a view is no longer needed to get
  past the header.
- **Templates.**  `position` is a column option, not a template, and
  the two compose when column templates arrive.  This ADR does not
  revisit their deferral.
- **Export and the round trip.**  Unchanged: an export has its header
  on its first line, no blank name, and no repeated one, so the default
  options read it back.

## Consequences

- Exported files with a preamble, trailing delimiters, or an unnamed
  label column load without editing the file and without
  position-dependent programs.
- Position dependence exists only where a header cannot name a column,
  and only when the bindings write it, so a reader of the bindings sees
  every column that would break on a reorder.
- A file with a repeated header that no field reads now loads, where it
  failed before.  Nothing is read from such a column, so no value
  changes.
- The bindings reader gains three keys; the loader gains a line skip in
  front of the CSV reader and a check per positional field.

## Alternatives considered

1. **Generated names for blank and repeated headers** (`column_6`,
   `Output_2`, as data frame libraries do).  Rejected: the name is a
   position in disguise.  A binding to `column_6` reads like a name,
   and a file that gains a column before it loads the wrong column
   with no error.
2. **Taking the first match of a repeated header.**  Rejected for the
   same reason, with the position not even written down.
3. **Detecting the header line** (the first line as wide as the rows
   below it, or the first all-text line).  Rejected: a guess, and one
   that changes with the data, against the determinism ADR 0058
   requires of `batch`.
4. **`header_line = n` instead of `skip_lines`.**  Equivalent with a
   header, but a headerless file with a preamble would need a second
   key for where data starts.  `skip_lines` and `has_header` are
   orthogonal.
5. **Skipping by records, not lines.**  Rejected: a preamble is not
   CSV, and a stray quote in a title would swallow the header.
6. **`position` without the expected header.**  Rejected under a
   header: a moved column would load silently.  Required without one,
   where there is nothing to check.
7. **Leaving headerless files out.**  Considered: they are the one case
   where nothing guards a reorder.  Admitted because the cost is one
   option and the alternative, a whole line split in a view, guards
   even less.

## Open questions

- **Footers.**  Lines after the table (a total, an end marker) fail
  the width check today.  A `skip_end` count, or a rule on a marker,
  waits for a use.
- **Comment lines** (`#` before a line) inside the table.
- **Trailing empty fields** when the header and the records disagree
  on them (`a,b,c,` over `1,2,3`).  Today a width error; tolerating
  only empty trailing fields would be lenient in a way that may hide a
  shifted record.
- **A width check without a header**: an entry-level `width = n`
  would at least catch an added or lost column in a headerless file.
- Whether entries naming one file should be required to agree on
  `skip_lines` and `has_header`, as they read one layout.
