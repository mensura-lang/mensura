# 0073: Civil date-times, two-digit years, and the calendar's missing parts

## Status

Proposed.  Adds a civil scalar domain, `datetime` (a wall-clock reading
with no zone), the one ADR 0036 decision 1 made room for and its
alternative 8 deferred until a consumer appeared.  Adds `%y` to the
pattern directives, lets a `format` pattern write part of a date, and
adds six `calendar` functions.  Amends
`0036-temporal-domains-and-torsor-arithmetic.md` (decision 2's domain
table gains a row; `diff(date)` stays deferred), `0057-format-and-parse.md`
decision 5 (`%y`; which patterns `format` accepts; offset-less
timestamps, its first open question), `0061-scalar-modules.md` decision 8
(new rows, and `date_in` with a const zone is plain), and
`0068-dot-edge-reals-and-scalar-parse.md` decision 2 (the reading
language of patterns).  Closes ADR 0061's open question 1 (`hour_in`) and
ADR 0057's open questions on offset-less timestamps and `%y`.

No grammar change: `datetime` is a contextual type name like `instant`.
Touches the scalar grammar and the template module in `mensura-syntax`,
the model, `resolve`, and `expr_check` in `mensura-types`, the
`calendar` stdlib and its oracle, the decoder, the evaluator, and the
SQLite mapping in `mensura-runtime`, and the docs listed under
Consequences.

## Context

Programs that work with dates and times hit five gaps, each of which
has a workaround long enough that writing it dominates the program.

1. **Two-digit years.**  A file writes `14-Mar-26` or `03/14/26`.
   ADR 0057 left `%y` out because "a two-digit year needs a century
   rule that guesses".  The workarounds are worse guesses: gluing
   `"20"` onto the year text with `unicode.join` before parsing, or a
   twelve-branch chain over month names.
2. **Timestamps with no offset.**  Exported logs and spreadsheets write
   `2026-03-14 09:26:53`, a wall-clock reading with no zone.  An
   `instant` pattern must contain `%z`, by design (ADR 0036: a
   zone-naive timestamp is a civil reading, not a moment), and a
   `date` pattern rejects time directives, so the text cannot be read
   as either.  The decoder and the CSV loader reject the column.
3. **No time of day.**  `calendar` gives a `date`'s year, month, and
   day, but nothing gives an hour, a minute, or a second, of anything.
   Programs that bucket readings by hour of day test the raw text with
   sixty-branch `if unicode.contains ":07:" ...` chains.
4. **No difference of dates.**  ADR 0036 deferred `diff(date)` until a
   consumer existed, and ADR 0061 kept the deferral; the book says
   "there is no subtraction of two dates yet".  Programs that need the
   days between an order and its shipment hand-write a proleptic
   day-number formula.
5. **No year-month text.**  `format "{:%Y-%m}" d` is rejected: a `date`
   pattern must name a year, a month, and a day, in both directions,
   although the rule exists only so that `parse` knows which date it
   read.  The named form already writes it,
   `format "{.y}-{.m:02}" (.y = calendar.year d, .m = calendar.month d)`,
   but nothing points there, and programs build the text with
   thirty-one-branch chains instead.

Gaps 1, 3, and 4 are missing functions.  Gap 5 is a rule written for
`parse` and applied to `format`.  Gap 2 is the one that touches the
model, and it is the question ADR 0036 left with a named answer: "If a
scheduling consumer appears, the answer is not a zone on `instant` but
a civil domain in the family of decision 1, paired with a zone", and
"A civil wall-clock domain ... if a consumer appears, and its name:
`datetime` is now available and would read correctly to a SQL
audience."  The consumer is not scheduling but intake: data recorded on
a wall clock whose zone the file does not say.

The principles this ADR keeps, all from ADR 0036 and ADR 0061:

- Civil and absolute are different families; nothing converts between
  them without a zone, and a zone is data (an argument), never a mode.
- Points are not quantities; a difference of points has a type, and
  the time dimension's `time[real]` is the duration type.
- `diff(date)` is not `time[real]`: days are not 86400 s everywhere.
- No operation reads the clock, a locale, or an ambient zone.
- Failure follows ADR 0060: undefined is `!`, unrepresentable keeps
  the plain type and is caught by `try`.

## Decision

### 1.  `datetime`: a civil date and time of day

A `datetime` is a calendar day and a time of day on that day's wall
clock, with no zone: `2026-03-14T09:26:53.000`.  It is a member of the
civil family with `date`.  Like `instant` it carries exactly
millisecond resolution and spans years 0001 to 9999.

| domain     | family   | equatable | orderable | numeric | finite-enumerable |
| ---------- | -------- | --------- | --------- | ------- | ----------------- |
| `date`     | civil    | yes       | yes       | no      | no                |
| `datetime` | civil    | yes       | yes       | no      | no                |
| `instant`  | absolute | yes       | yes       | no      | no                |

- **Equality, order, keys.**  Two `datetime` values are equal when they
  read the same on the wall clock, and order is the clock's order:
  year, then month, day, hour, minute, second, millisecond.  It is
  key-eligible, as every equatable domain is (ADR 0014), so readings
  at minute cadence from a source that writes local time can key a
  store.  Storage is `TEXT` in the canonical form of decision 2, which
  is fixed-width, so lexicographic order is the clock's order, as for
  `date` and `instant`.
- **No mixing.**  `datetime` compares with nothing but `datetime`.
  Against a `date` the mismatch is a granularity the program states
  (`calendar.date_of`, decision 4); against an `instant` it is the
  family mismatch of ADR 0036, repaired only with a zone (decision 3).
- **No arithmetic.**  `datetime - datetime` and `datetime +/- x` are
  type errors (decision 5 says why).  A `datetime` is therefore not a
  `window` order key, since a window's extents are `diff` of its
  domain (ADR 0037 decision 3); `scan`, `fold_by`, `last`, and every
  other order key accept it, since they need only order.
- **On the name.**  ADR 0036 decision 2 rejected `datetime` for the
  absolute domain because across SQL, Python's naive
  `datetime.datetime`, and Java's `LocalDateTime` it denotes a
  zone-naive wall clock, and kept the name free for exactly this
  domain.  A reader from those traditions now meets the meaning they
  expect.

### 2.  Its text, and offset-less timestamps

The scalar grammar (ADR 0057 decision 4) gains a row:

| Type | `L("{}")` | `format "{}"` writes |
|---|---|---|
| `datetime` | `YYYY-MM-DD`, `T` or one space, `HH:MM:SS`, an optional fraction of one to three digits; no offset | `YYYY-MM-DDTHH:MM:SS.sss` |

- **A space for the `T`.**  RFC 3339 (section 5.6, note) allows a space
  between date and time, and most exports write one.  The `instant`
  `{}` language widens the same way; `format` keeps writing `T` for
  both, so the round trip of ADR 0057 decision 6 is unchanged (the
  space form reads back to the canonical text, as `1.50` does).
- **An offset is rejected, not dropped.**  `2026-03-14T09:26:53Z` is
  not in the `datetime` language: the offset says which moment it is,
  and reading it as a wall clock would discard that.  The diagnostic
  names `instant`.  Symmetrically, an `instant` text without an offset
  stays rejected, and its message now names `datetime` and
  `calendar.instant_in` (decision 3).
- **Patterns.**  A `datetime` takes the date directives and `%H`,
  `%-H`, `%M`, `%S`, `%L`, and never `%z`.  For `parse` it needs the
  year, a month, the day, an hour, and `%M`, as an `instant` pattern
  does; absent `%S` and `%L` read as zero.
- **Range and validity.**  As for `instant` (ADR 0036 decisions 6 and
  7): the fields must form a real date, hours run `00` to `23`, seconds
  `00` to `59` (no leap-second label), and a fraction finer than a
  millisecond is outside the language, never truncated.
- **Loading.**  A column declared `datetime` reads its cells with
  `"{}"`, so a CSV of `2026-03-14 09:26:53` loads with no view; a cell
  outside the language is a load error, as for every type.

So a wall-clock column is read as what it is.  Which moment it names is
a separate, explicit step:

```mensura
// `logged` is a datetime column; the plant's clocks run on Berlin time.
.at = calendar.instant_in "Europe/Berlin" r.logged
```

### 3.  Crossing families: a zone, as an argument

Three `calendar` functions cross between the families, each taking the
zone first, as `date_in` does:

| Binding | Type | Notes |
|---|---|---|
| `date_in` | `text -> instant -> date!` | existing: the date at `t` in the zone |
| `datetime_in` | `text -> instant -> datetime!` | new: the wall clock at `t` in the zone |
| `instant_in` | `text -> datetime -> instant!` | new: the moment the zone's clock reads `dt` |

**Failure.**  Each is undefined, and so `!`, when the zone is unknown.
`instant_in` is also undefined for a reading the zone's clock skips
(the hour lost when clocks go forward) and for a reading the clock
shows twice (the hour repeated when they go back): the first has no
moment and the second has two, and choosing one silently is the guess
ADR 0034 decision 3 refuses.  A program that wants a choice writes it,
for instance by falling back to the zone's standard offset:

```mensura
// Outside the clock changes, Berlin time; inside them, its winter offset.
.at = calendar.instant_in "Europe/Berlin" r.logged
      !! calendar.instant_in "Etc/GMT-1" r.logged
```

A result outside years 0001 to 9999 (an instant late on 9999-12-31 read
east of UTC) is unrepresentable: plain type, caught with `try`.

**A const zone settles the zone's failure at check time.**  ADR 0056
decision 6 makes an operation `!` "when the data can make it undefined
and the checker cannot rule that out".  When the zone argument is a
const expression (a literal, or a top-level `let` of one), the data
cannot make it unknown: the checker looks it up in the bundled
database, rejects an unknown name with a diagnostic (suggesting the
nearest known names), and otherwise drops the zone's share of the
failure.  So:

| Call | Result |
|---|---|
| `calendar.date_in "UTC" t` | `date` |
| `calendar.datetime_in "America/Sao_Paulo" t` | `datetime` |
| `calendar.datetime_in r.zone t` | `datetime!` |
| `calendar.instant_in "UTC" dt` | `instant` |
| `calendar.instant_in "Europe/Berlin" dt` | `instant!` (skipped and repeated readings) |
| `calendar.instant_in "Etc/GMT+3" dt` | `instant` |

`instant_in` is plain only for a const zone whose offset is fixed by
definition: `UTC` and the `Etc/GMT` family (`Etc/GMT+3` is three hours
*behind* UTC, the database's own sign convention, which the docs
state).  The rule is not "a zone with no transitions in the bundled
database", because a later database can add transitions to a real
region and would then turn a checked program into a rejected one.  A
fixed-offset zone has no transitions by construction.

This is not a new kind of fact.  It is the same move as ADR 0061's
refinement that a const expression computes a `math` call at check
time, a failure there being a diagnostic: a const argument is
evaluated when the program is checked, against the same pinned
database the evaluator reads, so the check and the run cannot
disagree.  It also amends ADR 0061 decision 8's `date_in` row, which
was `!` in every case.

### 4.  Parts: the time of day, and the date of a date-time

| Binding | Type | Notes |
|---|---|---|
| `hour` | `datetime -> int` | primitive; `0` to `23` |
| `minute`, `second` | `datetime -> int` | primitives; `0` to `59` |
| `date_of` | `datetime -> date` | primitive; the day the reading falls on |

All four are total and plain.  Their results are non-negative, a fact
read off the domain's range, which ADR 0061 already records for `year`
and needs no lemma.  `date_of` needs no zone: it moves within the civil
family, from a reading to its day, and fabricates nothing.

The date parts (`year`, `month`, `day`, `weekday`, `day_of_year`) stay
`date -> int` and compose with `date_of`:
`calendar.month (calendar.date_of r.logged)`.  The parts of an
`instant` need a zone and go through the `datetime` of decision 3:

```mensura
.hour_utc = calendar.hour (calendar.datetime_in "UTC" r.taken)
.day_local = calendar.date_in r.site_zone r.taken   // a date!
```

A program that reads only the date of an offset-less timestamp writes
`calendar.date_of (parse[datetime!] "{}" s)`, or the record form that
works today, `parse[.day: date!, .clock: text!] "{.day} {.clock}" s`.
A `date` pattern keeps rejecting time directives: reading `%H` and
discarding it would hide data the text holds.

`millisecond` is left out until a use asks for it; `format "{:%L}"`
writes it as text.

### 5.  Differences

**Dates: `calendar.days_between`.**

| Binding | Type | Notes |
|---|---|---|
| `days_between` | `date -> date -> int` | primitive; `days_between a b` is the days from `a` to `b`, negative when `b` is earlier |

```mensura
.transit_days = calendar.days_between r.ordered r.shipped
```

It is total and plain: the range of `date` bounds the count far inside
`int`.  It is the inverse of the existing `add_days`, which already
counts days as an `int`: `add_days (days_between a b) a == b` for all
dates, and `days_between a (add_days n a) == n` whenever the sum is
representable.  The unit is in the function's name at every call site,
which answers the objection ADR 0036 decision 4 raised against a bare
`int` (`(d2 - d1) > cycle_count` reads as meaningful and is not).

`date - date` stays a type error, with a hint naming `days_between`.
The operator is kept free for `diff(date)` and the `period` domain
ADR 0036 sketches; nothing here commits to it or rules it out, and if
`period` lands, `days_between` stays as its whole-day reading.

**Instants: already there.**  `instant - instant : time[real]` has
existed since ADR 0036.  Read as a number by dividing by a unit, as
every quantity is (ADR 0053 decision 4):
`(r.ended - r.started) / si.hour` is a `real` count of hours.  This is
a documentation gap only; the calendar and windows pages gain the
example.

**Date-times: none.**  `datetime - datetime` is rejected, for the
reason ADR 0036 rejected `time[real]` for dates: the wall clock is not
uniform, so a difference across a clock change is wrong by an hour,
and saying so is the program's job.  The hint shows the explicit form,
which states the clock it assumes:

```mensura
// Both readings are on a clock that never changes (the source writes UTC).
.shift = calendar.instant_in "UTC" r.clock_out
         - calendar.instant_in "UTC" r.clock_in    // time[real], plain
```

With a const fixed-offset zone the conversions are plain (decision 3),
so the cost is two calls, not a fallback.  For the same reason there is
no `datetime + time[real]` and no `add_hours`: translate the
`instant`, then read it back with `datetime_in`.

### 6.  `%y`: a two-digit year with a fixed pivot

`%y` is exactly two digits.  `parse` reads `00` to `68` as 2000 to 2068
and `69` to `99` as 1969 to 1999.  `format` writes the last two digits
of any year, zero-padded, so `%y` is a **lossy** directive in ADR 0057
decision 6's sense, like `.2f`: the second round-trip law holds for
years 1969 to 2068.

- **The pivot is the POSIX one** (`strptime`'s, and so C's, Python's,
  and R's), not a choice of this ADR.  A reader who knows `%y` from
  any of them gets the same years.
- **It is fixed, not a window around today.**  A sliding window (the
  next fifty years from now) reads the clock, which ADR 0061 decision
  6 forbids: the same file would load differently next year.
- **It is stated, not a guess.**  ADR 0057's objection was to a rule
  that guesses.  A fixed, documented map is a rule; it is wrong for
  data outside its hundred years, and such data needs no new
  directive: `calendar.add_months (-1200) d` moves a date back a
  century, with the year, month, and day intact (February 29 of 2000
  clamps to February 28 of 1900, which has no 29th).
- **Both year directives may appear and must agree**, as `%B (%m)`
  must (ADR 0068 decision 2).  A pattern for `parse` names the year
  with `%Y` or `%y`.
- `%y` is a numeric directive: after an unpadded one (`%-d%y`) it is
  rejected by ADR 0068 decision 3's rule.

### 7.  A `format` pattern may write part of a value

The rule that a pattern name the whole value (ADR 0057 decision 5: "a
`date` pattern must determine the date") applies to `parse` only.  A
pattern for `format` may write any directives its type has:

```mensura
.period = format "{:%Y-%m}" r.day          // 2026-03
.label = format "{:%b %Y}" r.day           // Mar 2026
.slot = format "{:%H:%M}" r.logged         // a datetime: 09:26
```

`format` already writes lossily (`.2f`, `%y`, an `instant` without
`%L`), so this changes nothing about what `format` promises, and
ADR 0068 decision 3 already lets `format` accept templates `parse`
rejects.  The rules on which directives fit a type stay: a `date`
pattern takes no time directive, and a `datetime` pattern no `%z`.

An `instant` pattern for `format` keeps requiring `%z`.  An instant is
written in UTC, and a clock text with no `Z` reads as local time,
which is wrong everywhere but UTC.  The local clock of an instant is
written through decision 3:
`format "{:%H:%M}" (calendar.datetime_in r.zone r.taken)`.

### 8.  Diagnostics

Each rejection names the composition that does the job, with no ADR
number in the text (ADR numbers live in code comments):

| Program | Message says |
|---|---|
| `a - b`, two dates | dates do not subtract; `calendar.days_between a b` counts the days from `a` to `b` |
| `a - b`, two datetimes | a wall clock is not uniform; convert each with `calendar.instant_in` and a zone, then subtract |
| `calendar.hour t`, an instant | an instant has no hour until a zone is given: `calendar.hour (calendar.datetime_in "UTC" t)` |
| `calendar.hour d`, a date | a `date` has no time of day; a `datetime` does |
| `parse[instant!]` with no `%z`, or an offset-less `instant` cell | read it as a `datetime`, then give its zone with `calendar.instant_in` |
| a `date` pattern with `%H` | read a `datetime`, then take `calendar.date_of` |
| a `datetime` pattern with `%z`, or an offset in a `datetime` cell | an offset names a moment: read an `instant` |
| an unknown const zone | not a zone the bundled database knows, with the nearest names |
| `datetime` against `instant` or `date` | the family or granularity mismatch, and the function that converts |

### 9.  No formal obligation

Nothing here adds a checker propagation rule over tables or extends
the torsor algebra:

- `datetime` gets no `diff`, so `formal/Mensura/Units/Torsor.lean`
  gains no instance, and no `window` can be built over it.
- The new functions are scalar primitives, total or `!`-producing under
  ADR 0060, like the existing `calendar` primitives, whose correctness
  is pinned by oracle tests, not theorems (ADR 0061 decision 1).
- The non-negative facts of decision 4 are ranges of the domain, which
  ADR 0061 already admits without a lemma.
- The const-zone rule of decision 3 is check-time evaluation of a
  const argument against the pinned database, not a propagated fact;
  ADR 0056 decision 7's table is unchanged.
- A new key-eligible domain enters the reach and completeness models
  as an opaque equatable key type, which those models are already
  stated over.

## Consequences

- Wall-clock data loads as itself, and the step that assigns it a zone
  is visible in the program, once, as an argument.
- Five long workarounds become one call each: `%y`, `datetime` plus
  `instant_in`, `hour`, `days_between`, and a partial `format`
  pattern.
- The civil family has two members, so ADR 0036's "coming from SQL"
  note changes: `datetime` is SQL's `DATETIME`/`TIMESTAMP WITHOUT TIME
  ZONE`, and `instant` is `timestamptz`.
- `%y` reads the wrong century for data outside 1969 to 2068, by a
  documented rule, and the docs show the `add_months (-1200)` repair.
- `datetime` cannot key a `window`; the docs show the `instant_in`
  step for windowed wall-clock data.

**Tests** (each rejection a `(src, needle)` row at the layer that owns
it; accept-only programs in the corpus):

- `mensura-syntax` template tests: `%y` reads `68` as 2068, `69` as
  1969, `00` as 2000; `%y` with `%Y` must agree; `format` writes `%y`
  of 1905 and 2005 as `05`; a `datetime` `{}` reads the `T` and the
  space forms, one to three fraction digits, and rejects an offset, a
  fourth fraction digit, hour `24`, and second `60`; the `instant`
  `{}` reads the space form; `format` accepts `%Y-%m`, `%b %Y`, `%H:%M`
  and `parse` rejects them; a `datetime` pattern rejects `%z`; the
  round-trip property tests cover `datetime` and `%y` (on 1969 to
  2068).
- `expr_check` rejection rows: `date - date`, `datetime - datetime`,
  `datetime + time[real]`, `datetime` against `instant` and `date`,
  `calendar.hour` of an `instant` and of a `date`, an unknown const
  zone, a `window` over a `datetime` key.  Accept rows pin the result
  types of decision 3's table (plain against `!`).
- `calendar` oracle tests: `days_between` against a day-number oracle
  across leap years and the range ends, and its inverse law with
  `add_days`; `hour`, `minute`, `second`, `date_of`; `datetime_in` and
  `instant_in` across a spring-forward gap and an autumn fold in a
  zone with both (invalid), the same readings outside them, and
  `Etc/GMT+3`'s sign; an instant on 9999-12-31 read east of UTC is
  unrepresentable.
- Runtime: a store keyed by `datetime` round-trips through SQLite and
  sorts by clock; the decoder and the CSV loader read a `datetime`
  column in both separator forms and reject an offset.

**Docs to update on implementation:**

- `book/src/modelling/scalar-types.md`: list `instant` and `datetime`
  (the page lists neither today, and calls `date` "a calendar day or
  instant"), with table rows.
- `book/src/transforming/calendar.md` and
  `book/src/examples/calendar-functions.mensura`: the new functions,
  wall clocks and zones, `days_between` in place of "there is no
  subtraction of two dates yet", and the hours-between example.
- `book/src/transforming/format.md`: `%y`, the `datetime` row, and
  partial patterns (year-month).
- `book/src/transforming/parse.md`: `datetime`, `%y` and its pivot,
  reading an offset-less timestamp.
- `book/src/getting-started/loading-and-exporting.md`: `datetime`
  columns.
- `book/src/windows/over-time.md`: a duration as a number of hours,
  and windows over wall-clock data via `instant_in`.
- `book/src/reference/syntax.md`: the new type name, directive, and
  functions, after the open edits to that page land.
- `docs/language/06-expressions.md`, `09-typing-reference.md` (the
  domain table, the calendar rows, the SQL note), and
  `12-modules-and-imports.md`; `docs/toolkit/05-ingestion.md` and
  `08-batch-io.md` (the `datetime` text).
- `crates/mensura-types/stdlib/calendar.mensura`: its header's "there
  is no date difference yet" becomes a pointer to `days_between`.

## Alternatives considered

1. **Read an offset-less timestamp as an `instant` at a zone the
   template states** (`{:%Y-%m-%d %H:%M:%S@Europe/Berlin}`), or a zone
   the loader binding sets for a column.  Rejected.  A zone in a
   template is a mode, which ADR 0061 decision 6 rules out; it cannot
   come from a column (a per-row site zone); and it hides the step
   that can fail (a skipped or repeated reading) inside `parse`, whose
   failure then means two things.  It also leaves wall-clock data
   whose zone is genuinely unknown with no honest type.  The
   composition `calendar.instant_in z (parse[datetime!] "{}" s)` says
   the same in two visible steps.
2. **Read the timestamp as UTC by default.**  Rejected: it is the
   silent zone ADR 0036 decision 1 exists to prevent, wrong by hours
   for every source not on UTC.  A program that knows its source is
   UTC writes `"UTC"`, and the result is plain (decision 3).
3. **Let a `date` pattern skip a trailing time.**  Rejected: it
   discards text the file holds with no trace in the program.
   `calendar.date_of` states the truncation, and the record form of
   `parse` already reads a date followed by anything.
4. **`hour_in zone t`, `minute_in zone t`, ...** over `instant`
   (ADR 0061's open question).  Rejected: one name per part, each
   repeating the zone, and no way to write the local clock as text.
   One `datetime_in` gives every part and every pattern.
5. **`diff(datetime) = time[real]` on a uniform clock** (what
   `LocalDateTime` and pandas do).  Rejected for ADR 0036's reason: it
   is wrong across a clock change, silently.  The explicit `"UTC"`
   conversion costs two calls and states the assumption.
6. **`date - date : int`**, the operator.  Not adopted: it freezes
   `diff(date)` as a bare count, which ADR 0036 declined, and puts the
   unit back in the reader's head.  `days_between` gives the same
   count with the unit named and leaves the operator to `period`.
7. **The `period` domain now.**  Deferred again: it needs a
   construction surface, aggregate signatures, and window extents,
   and every use met so far wants a day count, which `days_between`
   gives.
8. **A `%y` window around the current year**, or a pivot stated in the
   template (`%y` with a century argument).  The first reads the clock
   (ADR 0061 decision 6).  The second adds a spec syntax for a need
   that `add_months (-1200)` already meets, and differs from every
   `strptime` a reader knows.
9. **A date from parts**, `calendar.date_of_parts y m d : date!`, as
   the general fix for odd year texts.  Not adopted here: ADR 0036
   decision 3 limits how points come to exist, and every case met so
   far is a text that a pattern now reads.  Recorded as an open
   question.
10. **Plain results through extra total functions** (`calendar.utc_clock
    t`, `calendar.at_utc dt`) instead of the const-zone rule.
    Rejected: two more names for one zone, while the const-zone rule
    makes every literal zone, and `date_in`, plain where it can be.

## Open questions

- **Choosing at a clock change.**  Whether `instant_in` should take an
  explicit disambiguation (earlier, later, reject), as `Temporal` and
  `java.time` do, once a program needs to keep the repeated hour.
- **`millisecond`**, and a midnight `datetime` of a `date`
  (`calendar.start_of d`), both civil and total; out until wanted.
- **A date from parts** (alternative 9).
- **`period`**, still ADR 0036's to settle, and with it `date` windows.
- **Temporal literals** (ADR 0036 decision 8): a `datetime` literal
  would use decision 2's grammar.
