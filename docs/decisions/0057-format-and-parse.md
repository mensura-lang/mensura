# 0057: `format` and `parse`, one scalar grammar for literals and data

## Status

Accepted and implemented: the scalar grammar shared by the lexer, the
decoder, and command-line arguments, and `format` and `parse` with the
anonymous placeholder (step 1); the named form, the record form of
`parse`, and field entries in a bracket (step 2).  Amended by
`0068-dot-edge-reals-and-scalar-parse.md`: reals may start or end with
their dot (decision 4), each spec's reading language and a `{:,}` spec
(decision 5), and the templates `parse` rejects (decision 1).  The
implementation settles points this ADR leaves open: a
template needs a placeholder; specs do not combine (`{:+.2f}` is
rejected); `N` has at most three digits; `{:0N}` and `{:N}` write every
digit of a value wider than `N`, so `format` never fails; a `.Nf` or
`.Ne` text that rounds to zero has no sign, like the canonical text of
negative zero; and `format` is not evaluated in a const expression.
Step 2 settles three more: the record from `parse` is read by member
access, since a spread operand stays a path and a spread `F!` field
could never be a column; a one-character literal between two
placeholders counts as followed by a digit in the read-back rules of
ADR 0068 decision 3 (`"{.a}e{.b}"` is rejected for a `real`); and an
unrepresentable value in a named field passes through `format` before a
failed one, which passes before a missing one.
Touches `06-expressions.md`, `09-typing-reference.md`,
`04-grammar.md` (exponents in real literals, field entries in a
bracket), the lexer and parser (`mensura-syntax`), `expr_check`, the
ingestion decoder (`mensura-runtime`), the temporal validators (moved
to `mensura-syntax`, where the grammar lives whole), and
`docs/toolkit/05-ingestion.md`.  Settles the text half that
`docs/decisions/0053-cast.md` decision 3 left to this ADR, and extends
its decision 7 (decision 3 below).  Depends on
`docs/decisions/0056-failure-marker.md`, and amends its decision 6 on
the record form of `parse` (decision 2 below).  Amends
`docs/decisions/0034-typed-ingestion.md` decision 3 on one point
(decision 8 below).  No `formal/` work beyond the round-trip laws,
which tests pin.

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
untyped, and lenient in different ways on each side); SQL
`to_char`/`to_date`; Rust `x.to_string()` beside `s.parse::<T>()`.

## Decision

### 1.  A template denotes a language of texts

A template is a string literal, checked at compile time.  Its
placeholders are either **one anonymous placeholder**, `{}` or
`{:spec}`, or **only named placeholders**, `{.f}` or `{.f:spec}`, never
both: the same either-or as `( )`, which holds a collection or a record.
`{{` and `}}` are literal braces; literal text is NFC.

The template's type `T` is the placeholder's type in the anonymous form,
and a record of its fields in the named form.  The template denotes a
**language** `L(t)`: the set of texts it matches, fixed by the literal
text and each placeholder's spec (decisions 4 and 5).  Nothing outside
the language is read, and nothing is guessed.

Matching is one pass from left to right, with no backtracking:

- literal text must occur exactly;
- a `text` or enum placeholder takes the text up to the first
  occurrence of the literal that follows it, or to the end;
- any other placeholder takes the longest prefix of the remaining text
  that is in its language.

`L(t)` is the set of texts this pass consumes whole.  So `"{}e5"` does
not match `1e5`: the `real` takes all of it.

The same templates are valid in both directions.  A template is
rejected when:

- two placeholders are adjacent, with no literal text between them;
- a named field occurs twice;
- a `text` or enum placeholder is followed by another placeholder
  rather than literal text or the end;
- a spec does not fit its placeholder's type;
- an `instant` pattern has no `%z` (decision 5).

### 2.  `format` and `parse` are mirrors

```
format t               : T -> text
parse[T!] t            : text -> T!
parse[.f: F!, ...] t   : text -> (.f: F!, ...)
```

- **The bracket is the result type**, as in `cast` (ADR 0053 decision
  2).  `format` learns its type from its argument; `parse` cannot, so
  its bracket names it: `T!` for the anonymous placeholder's type `T`,
  or one entry `.f: F!` per named placeholder, in any order.  Every type
  carries its `!`; omitting it is an error saying so.  A `?` is
  rejected: optionality comes from the input, never from the bracket.
- **Success and failure.**  `format t v` is always a text of `L(t)`;
  `format` never fails.  The scalar `parse t s` is the value when `s`
  is in `L(t)` and failed otherwise (ADR 0056 decision 6).
- **Lifting.**  The scalar forms lift over both markers (ADR 0039,
  ADR 0056 decision 2): `format` of a missing value is a missing text
  and of a failed value a failed text; `parse` of a `text?` is a `T?!`,
  missing exactly when the input is.
- **The record form of `format`.**  `format t r` reads the template's
  fields from `r`, which may carry others (`format "{.city}" r` for a
  whole row), and lifts: the text is failed if any template field is,
  otherwise missing if any is.
- **The record form of `parse`.**  It takes a total `text` and returns
  a record whose every field may have failed.  No marker sits on the
  record itself.  The pass of decision 1 stops at its first mismatch,
  and a field is valid exactly when the pass succeeded through the
  literal text that follows its placeholder, and through the end of
  the text for the last placeholder.  Hence:
  - every field is valid exactly when `s` is in `L(t)`;
  - the invalid fields are a suffix in template order, so the last
    placeholder's field tests the whole text;
  - a literal confirms the field before it: `"{.price} USD x {.qty}"`
    on `12 EUR x 3` fails both fields, and `"{.a} {.b}"` on
    `1 2 and more` gives `a = 1` and fails `b`.

  The result spreads into a row, `(...r, ...parse[...] t r.label)`, and
  each field is discharged with `!!` or tested with `is invalid`.  An
  optional text is parsed field by field with the scalar form.

A failed parse is a failed value, never a missing one and never an
evaluation error: the data can cause it, and an absent input stays
distinct from a malformed one.  The CSV loader, which sees the cell,
reports a present cell outside the language as a load error.

Fields that fail independently are a composition: capture the pieces
as text, then parse each.

```mensura
let p = parse[.price: text!, .qty: text!] "{.price} USD x {.qty}" r.label
(.price = parse[real!] "{}" p.price, .qty = parse[int!] "{}" p.qty)
```

### 3.  Field entries in a bracket

A bracket element is a type, a mode name, or a field entry `.f: T`.
A leading `.` decides it, so the bracket stays LL(1), and the generic
type-application node of ADR 0053 decision 7 carries the entries.  The
resolver accepts field entries on `parse` only.  No record type enters
the type grammar.

### 4.  `"{}"` is the scalar grammar

The anonymous placeholder without a spec defines each type's language
and the canonical text `format` writes:

| Type | `L("{}")` | `format "{}"` writes |
|---|---|---|
| `int` | `0` or `-?[1-9][0-9]*` | the only member |
| `real` | `-?(0\|[1-9][0-9]*)(\.[0-9]+)?([eE][+-]?[0-9]+)?` | the shortest digits that read back to the value: plain notation for magnitudes in `[1e-6, 1e21)` and zero, scientific outside; negative zero writes `0` |
| `bool` | `true`, `false` | the only member |
| `date` | `YYYY-MM-DD` | the only member |
| `instant` | RFC 3339 with an explicit offset, at most milliseconds | `YYYY-MM-DDTHH:MM:SS.sssZ` |
| `text` | every NFC text | itself |
| enum | the variants' spellings | the variant |

`NaN` and infinities are not reals and are in no language.  A `real`
text is in the language only if its value rounds to a finite `real`:
`1e400` is a lex error as a literal and a failure in `parse`.  A text
that underflows rounds, as any real literal does.
`parse[real!] "{}" "300"` is `300.0`: the bracket names the type, so the
spelling need not carry it.

`real` and `instant` are the two types whose language is larger than
what `format` writes (`1.50`, `1e5`, and an offset other than `Z` are
read; `format` writes `1.5`, `100000`, and `Z`).  The other types have
one text per value.

This grammar is implemented once and shared:

- **The lexer** reads numeric literals with it, without the sign: in a
  program `-3` stays negation applied to `3`.  Real literals gain the
  exponent (`1.5e-3`, `1e5`), so a program can write every value a file
  can.  In a program the spelling still decides the type: `300` is an
  `int`, and ADR 0014 still forbids widening.
- **The ingestion decoder** reads every text-valued field with it, and
  the planned CSV loader reads every cell with it; a loader option for a
  column is a template, never a separate option language.
- **`parse` and `format`** are the same functions, exposed in
  expressions.
- **Command-line arguments** that carry values (`mensura floor`) use it.

If `date` or `instant` ever gain literals, they use it too.

### 5.  One small spec language

Each spec narrows or reshapes its type's language, and `parse` accepts
exactly that language: a spec constrains reading as much as writing.

| Type | Spec | Language |
|---|---|---|
| `int` | `{:0N}` | exactly `N` digits, zero-padded, after the sign |
| `int`, `real` | `{:+}` | the sign always written: `+` or `-` |
| `int`, `real` | `{:N}` | padded with spaces on the left to at least `N` characters |
| `real` | `{:.Nf}` | fixed, exactly `N` decimals |
| `real` | `{:.Ne}` | scientific, exactly `N` decimals, exponent `e[+-]D+` |
| `date`, `instant` | a pattern | the directives below, and literal text |
| `text`, enum, `bool` | none | |

Pattern directives:

| Directive | Text |
|---|---|
| `%Y` | four-digit year |
| `%m`, `%d`, `%H`, `%M`, `%S` | exactly two digits |
| `%-m`, `%-d`, `%-H` | one or two digits, no padding |
| `%L` | exactly three digits of milliseconds |
| `%z` | `Z` or `+HH:MM`/`-HH:MM`; `format` writes `Z` |
| `%b`, `%B` | `Jan` to `Dec`, `January` to `December`, exactly so capitalized |

- Month names are English and fixed, never a locale.
- An `instant` pattern must contain `%z`: a timestamp without an offset
  does not say which moment it is.  Reading one is left open.
- A `date` pattern must determine the date: `%Y`, a month, and a day.
- Out until needed: fill characters, alignment, digit grouping, hex,
  locale names, case-insensitive month names, and `%y`.  Thousands
  separators (`"5,350,380"`) stay unsupported: three benchmark tasks
  need them, all on one file, which is not yet a second use.  A
  two-digit year needs a century rule that guesses, so one benchmark
  file (`19-Jan-18`) stays unreadable.

### 6.  The round trip

For every template `t`:

- `format t (parse t s) = s` for every `s` that `format t` can write.
  For a text of `L(t)` that `format` does not write (`1.50`), it is the
  canonical text (`1.5`).
- `parse t (format t v) = v` for every total `v` when `t` is lossless;
  for the record form, `v` restricted to the template's fields.  The
  lossy specs are `.Nf` and `.Ne` (they round) and an `instant` pattern
  without `%L` (it truncates to the second).  `"{}"` is always lossless.

Both laws are stated on total values; lifting carries a missing or
failed side through unchanged.

Property tests pin both laws; a `formal/` lemma is welcome but not
required.

### 7.  Never locale-dependent; dimensions rejected; NFC out

- No setting, environment variable, or operating system locale changes
  any result.
- A dimensioned value in a placeholder is rejected with a hint: divide
  by the unit and write the unit's text in the template
  (`format "{} km" (d / si.km)`).
- Every text `format` returns is NFC (ADR 0054 decision 3).

### 8.  The decoder reads an integer-spelled value into a `real` column

ADR 0034's decoder rejects JSON `300` for a `real` column, on the
grounds that the domains stay apart.  In data the schema already names
the type, so the spelling decides nothing; rejecting it refuses most
real files, whose writers drop the `.0`.  The decoder now reads it as
`parse[real!] "{}"` reads `"300"`: the nearest real.  An integer too
large to be exact rounds, as `0.1` does; the spelling changes nothing.
Nothing changes in programs.

The bridged demonstration (ADR 0049 decisions 6 and 9) listed "an integer sent
for a `real`" among the values its intake rejects.  That value now
decodes; the replay sends a string where a number is declared instead.

## Staging

The design above is settled for both forms; only the implementation is
staged.

- **Step 1.**  Extract the scalar grammar into one function and route
  the lexer and the decoder through it (exponents, decision 8).  Then
  `format` and `parse` with the anonymous placeholder.  This is what the
  CSV loader needs.
- **Step 2.**  The named form and field entries in the bracket.

## Sugar and naming

- `f"..."` is deferred: pure sugar for `format`, added later as one lexer
  change (the cost is expressions inside a literal; see Python's PEP
  701).
- `s"..."` is rejected: without pattern matching it has nowhere to bind,
  and in Scala it means format, not scan.
- `parse`, not `scan`: `scan` is already the running-fold primitive.

## Consequences

- Batch I/O reads each CSV cell with the column's template, `"{}"` by
  default.  Missing values have no text in any language, so the list of
  spellings read as missing stays a loader option, applied before
  `parse`.
- The corpus gains reject cases for each invalid template of decision
  1, a `?` or a missing `!` in the bracket, a bracket that disagrees
  with the template, a dimensioned argument, and a field entry in a
  bracket other than `parse`'s.
- The book's expressions chapter documents `format` and `parse`, and the
  ingestion page documents the canonical texts.  The `parse` page says
  that the last field tests the whole text: a pipeline that reads only
  an earlier field does not see a malformed tail.

## Alternatives considered

1. **A failed record, `R!`** (ADR 0056 decision 6 as merged).  Rejected:
   it puts a marker on a record, which needs lifting rules for
   projection and spread, and it discards a prefix that matched.
2. **Fields failing independently.**  Rejected as a primitive: blaming
   one field needs a second, untyped way to cut the text, which cuts
   wrongly when a separator can occur inside a value (`-3-4`, dates,
   `1e-5`).  It is the composition shown in decision 2.
3. **A parenthesized record type in the bracket**, `parse[(.f: T)]`.
   Rejected: it would add record types to the type grammar for this one
   use.
4. **`parse[T]` without the `!`.**  Rejected: the bracket is the result
   type in `cast`, and one rule for both is easier to learn.

## Open questions

- Timestamps without an offset, common in exported files: a zone
  argument, as the `instant` to `date` conversion of #112 takes, or a
  civil date-time type.
- Whether `%y` with an explicit century is worth adding.
- A `text?` input to the record form of `parse`.  With the markers on
  the fields it could return `F?!` fields, lifting the total-input
  restriction compatibly.
