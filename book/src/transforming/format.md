# Writing values as text

`format` writes a value as text.  It is always available, with no import.
Its first argument is a template, a string literal in which `{}` marks
where the value goes:

```mensura
{{#include ../examples/format-text.mensura}}
```

`format "{} items" n` is `"5 items"` when `n` is `5`.  The template holds
exactly one placeholder, and `{{` and `}}` write a literal brace:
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
| `text`, enum | the text itself |

## Specs

A spec after a colon, `{:spec}`, changes how a number, a date, or an
instant is written.  Text, enums, and `bool` take none.

| spec | for | writes | example |
| --- | --- | --- | --- |
| `{:+}` | `int`, `real` | the sign, even for zero | `+5`, `-1.5`, `+0` |
| `{:N}` | `int`, `real` | spaces on the left up to `N` characters | `{:5}` of `42` is `   42` |
| `{:0N}` | `int` | zeros after the sign up to `N` digits | `{:03}` of `-7` is `-007` |
| `{:.Nf}` | `real` | exactly `N` decimals | `{:.2f}` of `1.23456` is `1.23` |
| `{:.Ne}` | `real` | scientific, `N` decimals, a signed exponent | `{:.2e}` of `12345.678` is `1.23e+4` |
| `{:,}` | `int`, `real` | the whole digits in comma groups of three | `{:,}` of `5350380` is `5,350,380` |
| a pattern | `date`, `instant` | the directives below | `{:%d/%m/%Y}` |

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
| `%m`, `%d` | the month and the day, two digits |
| `%-m`, `%-d` | the month and the day, no leading zero |
| `%H`, `%M`, `%S` | the hour, minute, and second, two digits |
| `%-H` | the hour, no leading zero |
| `%L` | the milliseconds, three digits |
| `%z` | the offset from UTC, always `Z` |
| `%b`, `%B` | the month's name, `Jan` or `January` |

A `date` pattern needs a year, a month, and a day, and takes no time of
day.  An `instant` pattern needs `%z`: a time without its offset does not
say which moment it is, and an instant is written in UTC.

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
