# 0068: Dot-edge reals, and the first set of `parse`

## Status

Accepted and implemented.  Amends `0057-format-and-parse.md`: decision 4 (the real
language gains a leading and a trailing dot), decision 5 (the reading
language of each spec, and one new spec, `{:,}`), and decision 1 (a
few templates `format` accepts are rejected by `parse`).  Implements
the scalar half of its step 1; the named and record forms (its step 2)
stay out.  Touches the scalar grammar and the template module in
`mensura-syntax`, the lexer, `expr_check` and the lowering in
`mensura-types`, the scalar reader and evaluator in `mensura-runtime`,
`04-grammar.md`, `06-expressions.md`, `09-typing-reference.md`, and
`docs/toolkit/05-ingestion.md` and `08-batch-io.md`.

## Context

ADR 0057 defined one scalar grammar and the `format`/`parse` pair, and
its step 1 shipped the grammar and `format`.  Two needs remain.

Exported data writes reals as `.5` and `5.` (spreadsheets, C's
`printf("%g")`, many statistics packages), and the grammar rejects both,
so a CSV column of such values does not load.  Python, JavaScript, and
C read both spellings; Rust reads `5.` only.

`parse` is the other half of the pair.  It has the most room to grow
(locales, lenient readers, guessing), so its first set should be the
specs `format` already has, each read as exactly as `format` writes it,
plus the one extension real data keeps asking for: digit grouping
(`5,350,380`).  ADR 0057 left grouping out until a second use; files
from several sources now carry grouped numbers in quoted columns.

## Decision

### 1.  A real may start or end with its dot

The unsigned number grammar becomes, with `I = 0|[1-9][0-9]*` and
`E = [eE][+-]?[0-9]+`:

```
I E?  |  I \. [0-9]* E?  |  \. [0-9]+ E?
```

It is a `real` when it has a dot or an exponent.  New are `.5`, `5.`,
`.5e3`, and `5.e3`; the whole-text readers add the leading `-` as
before (`-.5`, `-5.`).  Not admitted: a lone `.`, `.e3`, a second dot,
and a leading zero before more digits (`00.5`, `05.`).

**Programs.**  The lexer reads the same grammar, with two rules that
keep every existing program's tokens:

- A `.` followed by a digit starts a number only when it does not touch
  what precedes it.  Touching a name, a number, a closing bracket, or a
  string (`r.5`, `x.0`, `(a).5`), it is a lexical error: a field name
  starts with a letter or `_`, and `r .5` with a space is `r` applied to
  `0.5`.  Without the rule, `r.5` would silently mean `r 0.5`.
- A trailing dot belongs to the number unless a name or a second dot
  follows it, so `5.field` stays member access on `5`, and `5...` stays
  `5` and a spread.  `5.e3` is a real, as `5e3` is: an exponent is read
  before a name, as it already is in `1e5` against `1em`.

Every spelling that changes meaning was an error before (member access
on a literal, or a parse error), so no valid program changes.

**Data.**  The ingestion decoder, the CSV loader, command-line values,
and `parse` read every spelling above.  A JSON number keeps JSON's own
grammar; a JSON string for a `real` field is read by this one.

`format` is unchanged and keeps writing the canonical text, so the
language grows and `format` does not: `format "{}" (parse[real!] "{}"
".5")` is `0.5`, as for `1.50` (ADR 0057 decision 6, first law).

### 2.  `parse[T!] t s`, the anonymous form

`T` is `int`, `real`, `bool`, `date`, `instant`, `text`, or an enum,
and `t` a string literal with one anonymous placeholder.  Typing,
lifting, and failure are ADR 0057 decision 2's: the result is `T!`,
`T?!` for a `text?`, and a text outside the template's language is the
failed value.  `parse` is not evaluated in a const expression, like
`format`.

Each spec reads exactly the texts `format` writes with it, widened only
where the type's `{}` language is wider (a `real`'s, an `instant`'s
offset), and under `{:,}`, which also reads a number with no comma.  An
`int` keeps one text per value under every other spec.

| Spec | Type | Reads |
|---|---|---|
| `{}` | each | the scalar grammar, as decision 1 extends it |
| `{:+}` | `int`, `real` | `+` or `-`, then the unsigned `{}` text; `-0` is no `int` |
| `{:N}` | `int`, `real` | `max(0, N - n)` spaces, then a `{}` text of `n` characters |
| `{:0N}` | `int` | an optional `-`, then `N` digits, or more than `N` with no leading zero |
| `{:.Nf}` | `real` | a `{}` text with no exponent and exactly `N` digits after its dot; no dot for `N = 0` |
| `{:.Ne}` | `real` | `-?D(\.D{N})?e[+-]D+`, one digit before the dot, the dot only for `N > 0` |
| `{:,}` | `int`, `real` | `{}` with no exponent, its integer part either free of commas or in comma groups of three |
| a pattern | `date`, `instant` | each directive as ADR 0057 decision 5 lists it |

- **`{:0N}`** reads what `format` writes, which is at least `N` digits:
  `format` never fails, so a wider value is written whole and must read
  back, and a padded text wider than `N` (`0123` for `{:03}`) is not
  read, so that an `int` keeps one text per value.  Exactly `N` digits
  would refuse what `format` writes; at least `N` with any zeros would
  give `7` two texts.
- **`{:N}`** reads exactly the padding `format` writes.  A width is
  about alignment, and a field padded wrongly is malformed.
- **`{:,}`**, new, is minimal and locale-free: the separator is `,`.
  Reading is lenient about whether a number is grouped, never about
  how: a number with no comma is read as `{}` reads it (`1234`,
  `5350380`, `-12.5`), and one with commas must have a first group of
  one to three digits, with no leading zero, and then groups of exactly
  three (`1,23` and `12,3456` are not read).  Exported columns often
  group only some values, and an ungrouped number is no ambiguity,
  while a malformed group is.  The integer part may be empty as in
  decision 1 (`.5`, `1,234.`).  `format` writes it too, always
  grouped: an `int`'s digits from four up, and a `real` in plain
  notation (no exponent, so `1e21` writes every digit).  The round trip
  still holds, since every grouped text reads back.
  Specs still do not combine, so `{:,.2f}` stays out; reading `1,234.56`
  needs only `{:,}`.
- **Patterns.**  `%Y` is four digits; `%m`, `%d`, `%H`, `%M`, `%S`
  exactly two; `%-m`, `%-d`, `%-H` one digit, or two with no leading
  zero; `%L` three; `%z` is `Z` or `+HH:MM`/`-HH:MM`; `%b` and `%B`
  are the English names, exactly capitalized.  The fields must form a
  valid date or instant, and a field written twice (`%B (%m)`) must
  agree.  An `instant` pattern for `parse` needs the year, a month, the
  day, `%H` or `%-H`, `%M`, and `%z`; absent `%S` and `%L` read as zero.
  Nothing is defaulted from outside the text.
- **`text` and enums** take the text up to the literal that follows, as
  ADR 0057 decision 1 says; an enum's text, in NFC, must be a variant.
  **`bool`** reads `true` or `false`.

Out of this first set, each until a use needs it: the named and record
forms; combined specs; fill and alignment characters; other grouping
separators and group sizes (locales, Indian grouping); `.` as a
grouping separator or `,` as a decimal one; percentages and currency
symbols (write them as literal text: `"{} %"`); trimming, beyond what
`{:N}` and the loader's `trim` already do; case-insensitive month
names; `%y`; instants without an offset (ADR 0057's open question);
and a `+` under `{}`.

### 3.  `parse` rejects a template it could not read back

The pass of ADR 0057 decision 1 gives a non-`text` placeholder the
longest prefix in its language.  When the literal after a placeholder
can continue its value, the pass swallows it, and `parse` could never
read what `format` writes (`"{}5"` on `15`; `"{}."` on `5.`, now that
`5.` is a real).  `parse` rejects such a template at check time; the
second law of ADR 0057 decision 6 then holds for every template
`parse` accepts.  `format` keeps accepting them: it only writes.

A literal continues the value when it starts with:

- a digit, after any number placeholder;
- `.`, or `e`/`E` followed by a digit or a sign, after a `real` under
  `{}`, `{:+}`, or `{:N}`;
- `,` followed by a digit, or `.` for a `real`, after `{:,}`.

Inside a pattern, and at its end, the same holds for the unpadded
directives `%-m`, `%-d`, `%-H`: a digit, or a numeric directive, after
one is rejected (`%-d%m`).

This is the one place where ADR 0057 decision 1's "the same templates
are valid in both directions" no longer holds, with the `instant`
pattern rule of decision 2.  Backtracking would accept these templates
(alternative 3); this ADR keeps the one pass.

The second law has one stated exception, which this decision does not
remove: a `text` or enum value that contains the literal following its
placeholder does not read back, since the placeholder ends at that
literal's first occurrence (ADR 0057 decision 1).
`parse[text!] "<{}>"` of `format "<{}>" "a > b"` is the failed value.
The law holds for every `text` and enum value free of that literal.

### 4.  Loading stays the default grammar; `parse` runs in a view

The CSV loader gains no per-column template in this change.  A column
whose cells need a spec (grouped amounts, `07/03/2026` dates) is
declared `text`, and a view parses it:
`.amount = parse[int!] "{:,}" r.amount`.  The failed value then says
which rows are malformed, and the view discharges it with `!!` or tests
it with `is invalid`.

The per-column template ADR 0057 decision 4 anticipates is sugar over
this composition and keeps that meaning (a cell outside the column's
template is a load error), to be added when a second use asks for it.
The smaller change ships first because it adds no binding-file syntax
and no second place a template is checked.

## Consequences

- `parse` joins `format` as an ambient builtin that cannot be
  redeclared; the bracket accepts an enum name, so the checker sees the
  program's enum declarations.
- The corpus gains rejects for a missing `!`, a `?` in the bracket, a
  quantity target, a template `parse` cannot read back, and a leading
  dot touching a name.
- The book documents `parse` beside `format`, and the number and CSV
  spellings `.5` and `5.`.

## Alternatives considered

1. **Dot-edge reals in data only.**  Rejected: the lexer would need a
   second number grammar, and a program could not write what a file
   holds, which ADR 0057 decision 4 set out to end.  The two lexer rules
   cost less than the split.
2. **Lenient specs** (`{:0N}` reading any zero padding, `{:N}` any
   spaces).  Rejected for now: each is a second text per value, and a
   reader that accepts more hides a malformed column.  Widening later
   is compatible; narrowing is not.  `{:,}` is the exception
   (decision 2): ungrouped digits are common in grouped columns and
   are never malformed.
3. **`{:,}` requiring the groups** from four integer digits.  Rejected:
   a column that groups some values and not others would fail on the
   ungrouped ones, with nothing wrong in them.
4. **Backtracking in the pass** instead of decision 3.  Rejected: ADR
   0057 chose one pass for predictability, and the rejected templates
   (`"Total: {}."` for a `real`) are rare and have a clear rewrite (a
   space, or a fixed spec).
5. **A loader template now.**  Deferred, decision 4.
