# Functions on dates

The parts of a date, the day of the week, and day and month arithmetic live
in the bundled `calendar` module, so a program that uses them says
`import calendar`.

```mensura
{{#include ../examples/calendar-functions.mensura}}
```

| function | takes | gives |
| --- | --- | --- |
| `calendar.year d`, `calendar.month d`, `calendar.day d` | a `date` | an `int`; months run `1` to `12` |
| `calendar.weekday d` | a `date` | an `int`, Monday `1` to Sunday `7` |
| `calendar.day_of_year d` | a `date` | an `int`, `1` to `366` |
| `calendar.add_days n d` | an `int` and a `date` | a `date` |
| `calendar.add_months n d` | an `int` and a `date` | a `date` |
| `calendar.date_in zone t` | a zone name and an `instant` | a `date` that may be invalid |

## Months are not days

`calendar.add_days` moves by days and can be undone: three days forward and
three back is where you started.  `calendar.add_months` moves by calendar
months and keeps the day of the month when the target month has it, else
gives the month's last day: one month after January 31 is February 28, or
29 in a leap year.  So one month forward and one back does not always
return to the same date.  There is no subtraction of two dates yet.

A date past the year 9999 or before the year 1 cannot be held, so
`calendar.add_days 1` of December 31, 9999 has an answer that a `date`
cannot hold.  Its type stays plain, and
[`try`](missing-and-invalid.md#catching-a-result-too-large-try) catches it.

## Where an instant falls

An `instant` is a moment, the same everywhere; which day it falls on depends
on where you are.  `calendar.date_in zone t` gives the date at `t` in a time
zone named as the IANA database names it, such as `"America/Sao_Paulo"` or
`"UTC"`.  The zone is an argument, often a column, never a setting of the
machine.  The toolchain bundles its own copy of the database, so the same
program gives the same dates everywhere.  A name the database does not know
gives an [invalid](missing-and-invalid.md) date, which `!!` can replace.
