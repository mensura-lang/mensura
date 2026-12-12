# Reading values from text

`parse` reads a value out of a text.  It is the mirror of
[`format`](format.md): the same templates, the same specs, read the other
way.  Its bracket names the type it reads, with a `!`, because reading can
fail:

```mensura
{{#include ../examples/parse-text.mensura}}
```

`parse[int!] "{} items" s` is `5` when `s` is `"5 items"`.  The type in the
bracket is `int`, `real`, `bool`, `date`, `datetime`, `instant`, `text`,
or an enum, and the template is a text literal with one `{}` placeholder (to read
several values at once, see
[below](#several-values-named-placeholders)).  As with
`format`, the compiler checks the template with the program.  The text can
be piped in: `r.amount |> parse[int!] "{:,}"`.

## When the text does not match

A text that does not match the template gives an
[invalid](missing-and-invalid.md) value, never an error that stops the run:
the data can be wrong, and the program decides what that means.  That is why
the bracket says `int!` and not `int`.  Give a default with `!!`, turn the
failure into a missing value with `!! missing`, or test it with
`is invalid`, as the example does.

A missing text gives a missing value, so `parse[int!] "{}" r.note` is an
`int?!` when `r.note` is a `text?`: missing when the note is, invalid when
it holds something else.

Nothing is guessed and nothing is trimmed.  `parse[int!] "{}" " 3"` is
invalid because of the space, and `parse[bool!] "{}" "True"` is invalid
because only `true` and `false` are booleans.

## What each spec reads

`{}` reads a value the way a program writes it, the same text a data file
holds: `-7`, `true`, `2026-07-31`.  A `real` may be written in more than one
way, and `{}` reads them all: `1.5`, `1.50`, `.5`, `5.`, `1e-3`, and `300`
for `300.0`.  A `datetime` or an `instant` may have a `T` or a space
between the date and the time, `00` to `59` seconds, and up to three
digits after them: `2026-03-14 09:26:53` is a `datetime`, and
`2026-03-14 09:26:53Z` an `instant`.  An `instant` needs its offset and
a `datetime` must not have one.

The other specs read what `format` writes with them, and `{:,}` also
reads a number written without commas:

| spec | reads | for example |
| --- | --- | --- |
| `{:+}` | a sign, always | `+5`, `-1.5`, `+0` |
| `{:N}` | spaces on the left up to `N` characters, then the number | `{:5}` reads `   42` |
| `{:0N}` | zeros up to `N` digits; a wider number without leading zeros | `{:03}` reads `007` and `12345`, not `0123` |
| `{:.Nf}` | exactly `N` decimals | `{:.2f}` reads `12.35` and `.50`, not `12.3` |
| `{:.Ne}` | one digit, `N` decimals, and a signed exponent | `{:.2e}` reads `1.23e+4` |
| `{:,}` | digits in comma groups of three, or with no comma at all | `{:,}` reads `5,350,380` and `5350380`, not `5,35,0380` |
| a pattern | the directives of the pattern | `{:%d/%m/%Y}` reads `07/03/2026` |

`{:,}` reads a `real` too, with its decimals after a dot: `1,234.5`, or
`-12.5` with no comma.  A column that groups only some of its numbers
reads whole.  Commas, when there are any, must be in the right places:
`1,23` and `12,3456` are invalid.  The separator is always `,` and the
groups always three digits, whatever the machine's language settings.
`format` always writes the groups: `format "{:,}" 12500` is `12,500`.

A pattern reads its directives as `format` writes them: `%d` is exactly two
digits, `%-d` one or two without a leading zero, and `%b` and `%B` the
English month names with a capital letter (`Mar`, `March`).  The fields must
make a real date, so `30/02/2026` is invalid.  A pattern for `parse` must
say which value it is: a `date` pattern needs a year, a month, and a day,
and a `datetime` or an `instant` pattern also an hour and `%M` (and an
`instant` pattern `%z`); seconds and milliseconds are zero when the
pattern has none.

The year may be `%Y` or `%y`.  `%y` reads two digits: `00` to `68` are
2000 to 2068, and `69` to `99` are 1969 to 1999, the rule C, Python, and
R follow.  So `%d/%m/%y` reads `14/03/26` as March 14, 2026.  Data from
outside those years reads a century off; move it with
`calendar.add_months (-1200)`.  A pattern with both `%Y` and `%y` reads
only a text where the two agree.

A `text` placeholder takes the text up to the literal after it:
`parse[text!] "{} kg" "2 kg"` is `"2"`.  An enum placeholder does the same,
and the text must be one of the enum's values.

## Templates `parse` cannot read

A number placeholder reads as far as the number goes.  So a template whose
text after the placeholder could be part of the number is an error:
`parse[int!] "{}5" s` could never tell `15` from `1` and `5`, and
`parse[real!] "{}." s` would read `5.` as the number and then miss the
final dot.  Put a space or other text between them, or use a fixed spec
such as `{:.2f}`.  `format` accepts these templates, since writing is never
ambiguous.

## Several values: named placeholders

A template with named placeholders, as `format` takes them, reads several
values from one text.  The bracket then lists one entry per placeholder,
`.f: T!`, in any order, each with its type and its `!`.  The result is a
record with one field per entry, and each field is read with member
access.  A block reads the text once and names the record, so each field
is taken from the name:

```mensura
{{#include ../examples/parse-record.mensura}}
```

Every field of the record is invalid when its piece of the text does not
read; the record itself is never missing or invalid.  The text is read
from left to right, once, and reading stops at the first piece that does
not match.  A field is valid when the text matched through the literal
text after its placeholder, and, for the last one, through the end of the
text.  So on `21.5 K at 07/03/2026, bay 4`, `.value` is `21.5` and every
field from `.scale` on is invalid; and the last field is valid only when
the whole text matches, which is why `.malformed` tests it.

The text must be a `text`, never missing or invalid: settle it first with
`??` or `!!`, or read an optional text one value at a time with `{}`
templates, which carry its missing values through.

The rules for templates hold for each placeholder: two placeholders never
stand side by side, a field appears once, and the text after a number
placeholder may not be part of the number.  A single character between
two placeholders counts as possibly followed by a digit, so
`"{.a}e{.b}"` is an error for a `real` `.a`, since `1e5` would read whole
into `.a`.

To blame a malformed text on one piece rather than on everything after
it, read each piece as text with a named template, and then each piece
with its own `parse`.

## Reading a column from a file

A file whose cells are not written the way the language writes values, such
as amounts with thousands separators, loads into a `text` field, and a view
reads it with `parse`, as the example does with `orders`.  Every malformed
cell then shows up as an invalid value in the view, where the program
handles it, instead of stopping the load.
