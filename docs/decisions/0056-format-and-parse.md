# 0056: `format` and `parse`, one scalar grammar for literals and data

## Status

Proposed.  Touches `06-expressions.md`, `09-typing-reference.md`,
`04-grammar.md` (exponents in real literals), the lexer
(`mensura-syntax`), `expr_check`, the ingestion decoder and the temporal
validators (`mensura-runtime`), and `docs/toolkit/05-ingestion.md`.
Settles the text half that `docs/decisions/0053-cast.md` decision 3
left to this ADR.  Amends `docs/decisions/0034-typed-ingestion.md`
decision 3 on one point (decision 7 below).  No `formal/` work beyond
the round-trip property, which tests pin.

## Context

`cast` converts numbers and time and never text (ADR 0053).  Text needs
its own pair: a template can hold several placeholders, each with its
own spec, and conversion should go both ways with one vocabulary.

A second need arrived from batch I/O.  A CSV file delivers every cell as
text, and the loader must turn it into a typed value.  Today there are
two unrelated definitions of what text denotes a value:

| Type | In a program (the lexer) | In data (`ingest::decode_scalar`) |
|---|---|---|
| `text`, enum | string literal, NFC (ADR 0054) | NFC, variant check |
| `int`, `real` | digits, `digits.digits`; no sign, no exponent | a JSON number |
| `bool` | `true`, `false` | a JSON boolean |
| `date` | no literal | `temporal::validate_date`, `YYYY-MM-DD` |
| `instant` | no literal | `temporal::normalize_instant`, RFC 3339 |

Only text and enums share a rule, the NFC one of ADR 0054.  A loader
with its own number and date options would add a third definition.
This ADR makes one: the canonical text of a scalar is defined once, and
the lexer, the decoder, `parse`, and command-line arguments all use it.

Precedents: C++20 `std::format` and the P1729 `std::scan` proposal (one
spec language for both directions, templates checked at compile time,
scanned types as type arguments); Python f-strings and the `parse`
package; `printf`/`scanf` and `strftime`/`strptime` (symmetric but
untyped); SQL `to_char`/`to_date`; Rust `format!` (one direction).

## Decision

### 1.  `format "template" a b ...` returns `text`

The template is a string literal, checked at compile time; the number
and types of the arguments follow from its placeholders.  `format` never
fails.  Optional arguments lift as for every operator (ADR 0039), so a
`real?` argument gives a `text?`.  No lexer change.

### 2.  `parse[T] "template" s` returns `T?`

The bracket lists the placeholder types, which are what the text holds,
not the result type, so the `?` is never written: `parse[date] "{}" s`
is a `date?`.  `parse[int?]` is rejected, since an absent value is a
failed parse.  (Contrast `cast`, whose bracket is the result type.)  A
missing `s` gives a missing result.

A failed parse is a missing value, not an evaluation error: the data can
cause it, which is the failure rule of issue #112.

The whole of `s` must match.  Literal text in the template matches
exactly, after NFC.  A `text` or enum placeholder must be followed by
literal text or end the template; it extends to the first occurrence of
that literal, without backtracking.  Two adjacent placeholders with no
literal between them are a compile error.

### 3.  `"{}"` is the canonical form, and it is the scalar grammar

Each type has one canonical text.  `format "{}"` writes it and
`parse[T] "{}"` reads it:

| Type | Canonical text |
|---|---|
| `int` | `-?[0-9]+`; `format` writes no leading zeros |
| `real` | `-?[0-9]+(\.[0-9]+)?([eE][+-]?[0-9]+)?`; `format` writes the shortest digits that read back to the same value, always with a `.` or an exponent |
| `bool` | `true`, `false` |
| `date` | `YYYY-MM-DD` |
| `instant` | RFC 3339 with an explicit offset; `format` writes `YYYY-MM-DDTHH:MM:SS.sssZ` |
| `text` | itself, NFC |
| enum | the variant's spelling, NFC |

`NaN` and infinities are not reals and are never read.  `parse[real]`
accepts an integer-spelled text (`"300"` reads as `300.0`): the bracket
names the type, so the spelling need not carry it (decision 7).

This grammar is implemented once and shared:

- **The lexer** reads numeric literals with it, without the sign: in a
  program `-3` stays negation applied to `3`.  Real literals gain the
  exponent (`1.5e-3`, `1e5`), so a program can write every value a file
  can.  An integer-spelled literal stays an `int` in a program: there the
  spelling decides the type, and ADR 0014 still forbids widening.
- **The ingestion decoder** reads every text-valued cell with it
  (`parse[T] "{}"` for the column's type), and the planned CSV loader
  likewise; a loader option for a column is a template, never a separate
  mini-language.
- **`parse` and `format`** are the same functions exposed in expressions.
- **Command-line arguments** that carry values (`mensura floor`) use it.

If `date` or `instant` ever gain literals, they use it too.

### 4.  One small spec language, shared by both directions

A placeholder is `{}` or `{:spec}`; `{{` and `}}` write literal braces.

| Type | Spec |
|---|---|
| `int` | width, zero padding, sign (`{:05}`, `{:+}`) |
| `real` | `.Nf` (fixed), `.Ne` (scientific), width, sign |
| `date`, `instant` | a pattern of `%Y %m %d %H %M %S`, `%L` (milliseconds), `%z` (offset), `%b` and `%B` (English month names) |
| `text`, enum, `bool` | none |

- **Month names** are English and locale-free: `%b` is `Jan` to `Dec`,
  `%B` is `January` to `December`.  `format` writes them capitalized;
  `parse` ignores ASCII case.  They are needed for files such as
  `"Sep 17, 2017"`.
- **In `parse`, numeric specs do not constrain the input** beyond the
  type's grammar; leading zeros are read.  Day, month, hour, minute, and
  second fields read one or two digits.
- **An `instant` pattern must contain `%z`**: a timestamp without an
  offset does not say which moment it is.  Reading one is left open
  (see Open questions).
- Everything else (fill characters, alignment, digit grouping, hex,
  locale names, `%y`) is out until needed.  Thousands separators
  (`"5,350,380"`) stay unsupported: three benchmark tasks need them and
  all three use one file, which is not yet a second use.  A two-digit
  year (`%y`) needs a century rule that guesses, and breaks the round
  trip below; one benchmark file (`19-Jan-18`) is left unreadable by it.

### 5.  The round trip

For every value `v` and template `t`:

- `format t (parse t (format t v)) = format t v`: reading what was
  written and writing it again changes nothing.
- `parse t (format t v) = v` whenever `t` is lossless, which is every
  spec except `.Nf` and `.Ne` with fewer digits than the value needs,
  and `%L` absent from an instant pattern.  The canonical `"{}"` is
  always lossless.

Property tests pin both; a `formal/` lemma is welcome but not required.

### 6.  Never locale-dependent; dimensions rejected; NFC out

- No setting, environment variable, or operating system locale changes
  any result.
- A dimensioned value in a placeholder is rejected with a hint: divide
  by the unit and write the unit's text in the template
  (`format "{} km" (d / si.km)`).
- Every string `format` returns is NFC (ADR 0054 decision 3).

### 7.  The decoder reads an integer-spelled value into a `real` column

ADR 0034's decoder rejects JSON `300` for a `real` column, on the
grounds that the domains stay apart.  In data, though, the schema
already names the type, so the spelling decides nothing; rejecting it
refuses most real files, whose writers drop the `.0`.  The decoder now
reads it as the exact real, like `parse[real] "{}"`.  Integers beyond
2^53 that do not convert exactly are rejected.  Nothing changes in
programs.

## Staging

- **Step 1.**  Extract the scalar grammar into one function and route
  the lexer and the decoder through it (exponents, the decoder change of
  decision 7).  Then `format`, and `parse` with one placeholder, typed
  `T?` under today's optionality rules.  Step 1 is what the CSV loader
  needs.
- **Step 2.**  `parse` with several placeholders, returning an optional
  tuple `(T1, ..., Tn)?`.  Needs optional tuples or records and a way to
  take them apart (beside `let (a, b)` from `split`), which is its own
  design.

## Sugar and naming

- `f"..."` is deferred: pure sugar for `format`, added later as one lexer
  change (the cost is expressions inside a literal; see Python's PEP
  701).
- `s"..."` is rejected: without pattern matching it has nowhere to bind,
  and in Scala it means format, not scan.
- `parse`, not `scan`: `scan` is already the running-fold primitive.

## Consequences

- Batch I/O decodes each CSV cell with `parse[T]` and the column's
  template, `"{}"` by default.  Missing values have no literal form, so
  the list of spellings read as missing stays a loader option.
- The corpus gains reject cases for an optional bracket type, adjacent
  placeholders, a spec that does not fit its type, a dimensioned
  argument, and an instant pattern without `%z`.
- The book's expressions chapter documents `format` and `parse`, and the
  ingestion page documents the canonical forms.

## Open questions

- Timestamps without an offset, common in exported files: a zone
  argument, as the `instant` to `date` conversion of #112 takes, or a
  civil date-time type.
- Whether `%y` with an explicit century argument is worth adding.
