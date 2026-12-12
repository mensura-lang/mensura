# 0073: Civil date-times, two-digit years, and the calendar's missing parts

## Status

Accepted and implemented, with a const zone limited to a string literal
for now (decision 2).  Amends
`0036-temporal-domains-and-torsor-arithmetic.md`,
`0057-format-and-parse.md`, `0061-scalar-modules.md`, and
`0068-dot-edge-reals-and-scalar-parse.md` (see Consequences).

## Context

Programs that handle dates and times hit five gaps, each with a long
workaround: no two-digit year in patterns; no way to read a timestamp
without a UTC offset (`2026-03-14 09:26:53`); no hour, minute, or
second of anything; no difference of two dates; and no year-month text,
because a `date` pattern must name a whole date even for `format`.

The existing design shapes the answer.  `date` (civil) and `instant`
(absolute, UTC) are different families, and nothing crosses between
them without a zone, which is an argument, never a mode (ADR 0036,
ADR 0061).  A difference of points has a type; durations are
`time[real]`, and `diff(date)` is deliberately not `time[real]`, since
days are not 86400 s everywhere.  No operation reads the clock or a
locale.  ADR 0036 already named the answer for wall-clock data: a civil
domain called `datetime`, deferred until a use appeared.

## Decision

### 1.  `datetime`, a civil wall clock

A `datetime` is a calendar day and a time of day, with no zone, at
millisecond resolution over years 0001 to 9999.  It is equatable,
orderable, and key-eligible; it compares only with `datetime`.  Its
canonical text is `2026-03-14T09:26:53.000`, and reading accepts a
space for the `T` (as RFC 3339 allows; `instant` gains the same) and
rejects an offset, which would name a moment.  It has no arithmetic,
so it cannot order a `window`.

Wall-clock data then loads as what it is, and the step that makes it a
moment is written in the program.

### 2.  Crossing families takes a zone

`calendar.datetime_in zone t` gives the wall clock at an instant, and
`calendar.instant_in zone dt` the moment a wall clock reads `dt`.
Both are `!` for an unknown zone, and `instant_in` also for a reading
the clock skips or shows twice at a change: one has no moment and the
other two, and picking one would be a guess.

```mensura
// A skipped or repeated local hour is invalid; keep the row, mark it missing.
.at = calendar.instant_in "Europe/Berlin" r.logged !! missing
```

A zone that is a const expression is checked with the program: an
unknown name is a diagnostic, and the result loses the zone's `!`.
(As implemented, the zone must be written as a string literal at the
call; a top-level `let` of one still keeps the `!`.)
For `instant_in` it is plain only for zones with a fixed offset (`UTC`
and the `Etc/GMT` family, whose sign is inverted: `Etc/GMT+3` is three
hours behind UTC), since a later zone database may add clock changes to
any real region.  This is check-time evaluation of a const argument,
as ADR 0061 already does for `math`, and it makes `date_in "UTC" t`
plain as well.

### 3.  Time-of-day parts

`calendar.hour`, `minute`, and `second` take a `datetime`, and
`calendar.date_of` gives its day; all are total.  An `instant` has
parts only through a zone:
`calendar.hour (calendar.datetime_in "UTC" r.taken)`.  A `date`
pattern still rejects time directives: dropping text silently is what
`date_of` makes explicit.

### 4.  Differences

`calendar.days_between a b` is the `int` count of days from `a` to `b`,
the inverse of `add_days`, which already counts days as an `int`.  The
unit is in the name at each call, which answers ADR 0036's objection to
a bare day count.  `date - date` stays an error pointing to it, so the
operator stays free for the `period` domain ADR 0036 sketches.

`instant - instant` is already `time[real]`; `/ si.hour` reads it as a
number.  `datetime - datetime` is rejected, for ADR 0036's reason: a
wall clock is not uniform across a change.  The program converts both
sides with a zone and subtracts instants, stating the clock it assumes.

### 5.  `%y`, with the POSIX pivot

`%y` is two digits; `parse` reads `00` to `68` as 2000 to 2068 and
`69` to `99` as 1969 to 1999, as `strptime` does in C, Python, and R.
The rule is fixed and stated, so it reads no clock and guesses nothing
from the data.  `format` writes the last two digits, so `%y` is lossy,
like `.2f`.  With `%Y` in the same pattern the two must agree.  Data
outside the window is moved a century with `add_months (-1200)`.

### 6.  `format` may write part of a value

The rule that a pattern names the whole value applies to `parse` only:
`format "{:%Y-%m}" r.day` writes `2026-03`.  `format` is already lossy
(`.2f`, `%y`), and `parse` already rejects templates `format` accepts.
An `instant` pattern still needs `%z`, since a clock text without `Z`
reads as local time; the local clock is written through `datetime_in`.

### 7.  Rejections point to the composition

Subtracting dates names `days_between`; subtracting date-times, asking
an `instant` for its hour, and an `instant` text with no offset each
name the zone conversion; a time directive in a `date` pattern names
`date_of`.

## Consequences

- Each gap closes with one call or one directive, and every zone a
  result depends on is visible in the program.
- Amends ADR 0036: the civil family gains `datetime` (its alternative
  8); `diff(date)` stays deferred.  Amends ADR 0057 decision 5: `%y`,
  patterns for `format`, and the offset-less timestamp of its open
  questions.  Amends ADR 0061 decision 8: new `calendar` rows, and a
  const zone makes `date_in` plain; closes its `hour_in` question.
  Amends ADR 0068 decision 2: the reading language of patterns and of
  `instant`'s `{}`.
- `%y` reads the wrong century outside 1969 to 2068, by a documented
  rule.
- The book and language reference document the new type, directive,
  and functions when they land.

## Formal note

No `formal/` obligation.  `datetime` gets no difference type, so the
torsor module gains no instance; the new functions are scalar
primitives like the existing `calendar` ones, pinned by oracle tests;
their non-negative results are ranges of the domain; and the const-zone
rule evaluates a const argument rather than propagating a fact.

## Alternatives considered

1. **A zone stated in the template or loader binding.**  Rejected: a
   mode, unable to come from a column, and it hides a failure in
   `parse`.
2. **Read an offset-less timestamp as UTC.**  Rejected: the silent zone
   ADR 0036 exists to prevent.
3. **Let a `date` pattern skip a trailing time.**  Rejected: it drops
   data with no trace in the program.
4. **`hour_in zone t` and siblings.**  Rejected: a name per part, and
   no way to write a local clock as text.
5. **`datetime` differences on a uniform clock.**  Rejected: silently
   wrong across a clock change.
6. **`date - date : int`.**  Rejected: freezes `diff(date)` as a bare
   count.
7. **The `period` domain now.**  Deferred: every use so far wants a day
   count.
8. **A `%y` window around today, or a century in the template.**
   Rejected: the first reads the clock; the second is new syntax for
   what `add_months` does.
9. **Total UTC-only conversion functions.**  Rejected: more names,
   where the const-zone rule covers every literal zone.

## Open questions

- A zone bound by a top-level `let`: checked at its definition, but its
  text does not reach the call's type, so the result keeps its `!`.
- An explicit choice (earlier, later) for a repeated hour in
  `instant_in`.
- `millisecond`, and a midnight `datetime` of a `date`.
- A date built from year, month, and day.
- `period`, and with it `date` windows.
- Temporal literals.
