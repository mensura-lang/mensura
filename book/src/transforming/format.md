# Writing values as text

`format` writes a value as text.  It is always available, with no import.
Its first argument is a template, a string literal in which `{}` marks
where the value goes:

```mensura
{{#include ../examples/format-text.mensura}}
```

`format "{} items" n` is `"5 items"` when `n` is `5`.  A `{}` placeholder
stands alone in its template (to write several values, name them, as
[below](#several-values-named-placeholders)), and `{{` and `}}` write a
literal brace:
`format "{{{}}}" 5` is `"{5}"`.  The compiler reads the template when it
checks the program, so a template that does not fit its value is an
error before any data is read.  The value can also be piped in:
`r.seats |> format "seat {}"` is the same as `format "seat {}" r.seats`.

`format` never fails.  A missing value gives a missing text and an
invalid value an invalid one, so `format "{}" r.tip` is a `text?` when
`r.tip` is a `real?`.

## The plain text of each type

`{}` writes the value as the language itself spells it, the same text a
data file holds:

| type | `{}` writes |
| --- | --- |
| `int` | `-7`, `300` |
| `real` | the shortest digits that read back as the same number: `1.5`, `0.1`, `100000`; scientific notation below `0.000001` and from `1e21` up (`1.5e-7`); never `-0` |
| `bool` | `true` or `false` |
| `date` | `2026-07-31` |
| `instant` | `2026-07-31T08:07:31.221Z`, always in UTC |
| `datetime` | `2026-07-31T10:07:31.221`, with no offset |
| `text`, enum | the text itself |

## Specs

A spec after a colon, `{:spec}`, changes how a number, a date, a clock
reading, or an instant is written.  Text, enums, and `bool` take none.

| spec | for | writes | example |
| --- | --- | --- | --- |
| `{:+}` | `int`, `real` | the sign, even for zero | `+5`, `-1.5`, `+0` |
| `{:N}` | `int`, `real` | spaces on the left up to `N` characters | `{:5}` of `42` is `   42` |
| `{:0N}` | `int` | zeros after the sign up to `N` digits | `{:03}` of `-7` is `-007` |
| `{:.Nf}` | `real` | exactly `N` decimals | `{:.2f}` of `1.23456` is `1.23` |
| `{:.Ne}` | `real` | scientific, `N` decimals, a signed exponent | `{:.2e}` of `12345.678` is `1.23e+4` |
| `{:,}` | `int`, `real` | the whole digits in comma groups of three | `{:,}` of `5350380` is `5,350,380` |
| a pattern | `date`, `datetime`, `instant` | the directives below | `{:%d/%m/%Y}` |

A width or a zero padding never cuts a value short: `{:02}` of `12345` is
`12345`.  `N` has at most three digits.  An `int` takes no decimals; write
`format "{:.2f}" (cast[real] n)`.  `{:,}` writes a `real` with all its
digits and no exponent: `{:,}` of `1234.5` is `1,234.5`.  Specs do not
combine, so there is no grouped `{:.2f}`.

**Rounding.**  `{:.Nf}` and `{:.Ne}` round the number exactly as it is
stored, which is in binary, to the nearest text with `N` decimals; a value
exactly halfway rounds to the even last digit.  So `0.125` gives `0.12` and
`0.375` gives `0.38`, while `2.675` gives `2.67`, because the stored number
is a little below `2.675`.  A result that rounds to zero has no sign:
`{:.2f}` of `-0.001` is `0.00`.

**Patterns.**  A pattern is literal text and these directives:

| directive | writes |
| --- | --- |
| `%Y` | the four-digit year |
| `%y` | the last two digits of the year |
| `%m`, `%d` | the month and the day, two digits |
| `%-m`, `%-d` | the month and the day, no leading zero |
| `%H`, `%M`, `%S` | the hour, minute, and second, two digits |
| `%-H` | the hour, no leading zero |
| `%L` | the milliseconds, three digits |
| `%z` | the offset from UTC, always `Z` |
| `%b`, `%B` | the month's name, `Jan` or `January` |

A pattern may write only part of a value: `format "{:%Y-%m}" r.day`
writes the month, `2026-07`, and `{:%H:%M}` the time of a `datetime`.
`%y`, like `{:.2f}`, loses something: `1969` and `2069` both write `69`.

A `date` pattern takes no time of day; write the day of a `datetime`
with `calendar.date_of` instead.  A `datetime` pattern takes no `%z`,
since a clock reading has no offset.  An `instant` pattern needs `%z`: a
time without its offset does not say which moment it is, and an instant
is written in UTC.  To write the time an instant shows on a local clock,
format `calendar.datetime_in zone t` (see
[Dates and times](calendar.md)).

## Several values: named placeholders

A template can write several values when it names each one: `{.f}`, or
`{.f:spec}` with a spec.  `format` then takes a record and writes each
named field in its place:

```mensura
{{#include ../examples/format-named.mensura}}
```

Each placeholder has its own spec, from the same table as above.  The
record may have fields the template does not name, so a whole row `r` is
the usual argument, and only the named fields are read.  Each named field
must be a single value of the record.

A template has either one `{}` or only named placeholders, never both, and
names each field at most once.  Two placeholders are never side by side:
`"{.a}{.b}"` is an error, because a reader could not tell where the first
value ends.  Put text between them, even a single space.

The result is missing when a named field is missing, as `.noted` shows,
and invalid when a named field is invalid; an invalid field wins over a
missing one.

## The same text everywhere

Nothing about the machine changes what `format` writes: no language
setting, no time zone.  The decimal separator is always `.`, month names
are always English, and every text `format` returns is in the composed
Unicode form that all text in Mensura has.

A physical quantity is not formatted directly, since the number depends on
the unit.  Divide by the unit you want and write the unit in the template,
as `format "{:.1f} km" (r.distance / si.km)` does above.

To read a value back out of a text, use [`parse`](parse.md), which takes
the same templates.
