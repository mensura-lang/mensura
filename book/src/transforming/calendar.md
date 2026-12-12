# Dates and times

The parts of a date or a clock reading, the day of the week, day and month
arithmetic, and the crossings between a clock and a moment live in the
bundled `calendar` module, so a program that uses them says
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
| `calendar.days_between a b` | two `date`s | an `int`, the days from `a` to `b` |
| `calendar.hour c`, `calendar.minute c`, `calendar.second c` | a `datetime` | an `int`; hours run `0` to `23` |
| `calendar.date_of c` | a `datetime` | its `date` |
| `calendar.date_in zone t` | a zone name and an `instant` | a `date` |
| `calendar.datetime_in zone t` | a zone name and an `instant` | a `datetime` |
| `calendar.instant_in zone c` | a zone name and a `datetime` | an `instant` that may be invalid |

## Months are not days

`calendar.add_days` moves by days and can be undone: three days forward and
three back is where you started.  `calendar.add_months` moves by calendar
months and keeps the day of the month when the target month has it, else
gives the month's last day: one month after January 31 is February 28, or
29 in a leap year.  So one month forward and one back does not always
return to the same date.

Two dates do not subtract with `-`.  `calendar.days_between a b` counts the
days from `a` to `b`, negative when `b` is earlier, and undoes `add_days`:
`calendar.add_days (calendar.days_between a b) a` is `b`.  The name says
the unit, which `a - b` would not.

A date past the year 9999 or before the year 1 cannot be held, so
`calendar.add_days 1` of December 31, 9999 has an answer that a `date`
cannot hold.  Its type stays plain, and
[`try`](missing-and-invalid.md#catching-a-result-too-large-try) catches it.

## Clocks and moments

An `instant` is a moment, the same everywhere; a `datetime` is what a clock
showed, with no zone (see [Scalar types](../modelling/scalar-types.md)).
Which day or hour a moment falls on depends on where you are, and which
moment a clock reading names depends on where the clock was.  So the two
meet only through a time zone, named as the IANA database names it, such as
`"Europe/Berlin"` or `"UTC"`:

```mensura
{{#include ../examples/calendar-clocks.mensura}}
```

- `calendar.datetime_in zone t` is the clock in `zone` at the moment `t`,
  and `calendar.date_in zone t` its date.
- `calendar.instant_in zone c` is the moment at which the clock in `zone`
  reads `c`.

An `instant` has no hour of its own: ask for the hour of its clock
reading in some zone, `calendar.hour (calendar.datetime_in "UTC" t)`.  A
`datetime` has no arithmetic, not even a difference, because a wall clock
jumps when it changes to or from summer time: convert both readings to
moments with a zone and subtract those, which gives a duration.  For a
clock that never changes, the zone is `"UTC"`.

The zone is an argument, often a column, never a setting of the machine.
The toolchain bundles its own copy of the database, so the same program
gives the same results everywhere.

## When a conversion can fail

A zone name the database does not know has no clock, so a zone read from a
column can make any of the three conversions
[invalid](missing-and-invalid.md), which `!!` can replace.  A zone written
in the program, such as `"Europe/Berlin"`, is looked up when the program is
checked instead: a misspelt one is an error that suggests the right name,
and `date_in` and `datetime_in` with it cannot fail.

`instant_in` can still fail with a known zone.  When the clocks go forward,
a reading such as 02:30 never happens that night, and when they go back, it
happens twice.  The first names no moment and the second names two, so both
are invalid rather than a guess; the example above keeps the row and marks
the value missing.  Only a zone whose offset never changes rules this out:
`"UTC"`, `"GMT"`, and the `"Etc/GMT"` family, whose signs are inverted
(`"Etc/GMT+3"` is three hours behind UTC).  With one of those, `instant_in`
cannot fail.
