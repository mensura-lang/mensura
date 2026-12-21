# Descriptive statistics

The mean, the standard deviation, quantiles, and correlations are reductions
like any other: each collapses a bag to one value inside a `map_bags`.  They
live in the bundled `stats` module, so a program that uses them says
`import stats`.

```mensura
{{#include ../examples/view-statistics.mensura}}
```

Each statistic takes a bag of numbers as its last argument, usually a
column of the bag of rows (`b.temperature`), so it also reads well at the
end of a pipe: `b.temperature |> stats.mean`.  The two-column statistics,
`stats.corr` and the covariances, take one function per column and the bag
of rows itself, because pairing two columns needs the row that carries both.

A reducing `map_bags` needs whole bags, and the statistics are no
exception: here `assume { complete }` states it, as in
[Aggregating over a bag](views.md#aggregating-over-a-bag).

## Population or sample

The two common conventions for the spread of a sample disagree: dividing
the sum of squared deviations by `n` gives the population variance, and
dividing by `n - 1` the unbiased sample estimate.  numpy's `var` and `std`
default to the first, pandas' to the second.  Mensura has no default; the
choice is in the name:

| statistic | divides by `n` | divides by `n - 1` |
| --- | --- | --- |
| variance | `stats.var_pop` | `stats.var_samp` |
| standard deviation | `stats.std_pop` | `stats.std_samp` |
| covariance | `stats.cov_pop` | `stats.cov_samp` |

Skewness and kurtosis follow the same naming.  `stats.skew_pop` is the
plain moment ratio `m3 / m2^(3/2)`, scipy's default, and `stats.skew_samp`
the adjusted estimator that pandas' `skew` and a spreadsheet's `SKEW`
report.  `stats.kurt_pop` and `stats.kurt_samp` are the same pair for
kurtosis, and both are *excess* kurtosis: zero for a normal distribution.
`stats.corr` is Pearson's correlation, where the two conventions cancel.

A statistic that may not exist is a `real!`, and where it does not, its
value is [invalid](missing-and-invalid.md): the sample variance of a
single value, the sample skewness of fewer than three, the sample
kurtosis of fewer than four, the skewness or kurtosis of a column that
never varies, or a correlation with one.  So `var_samp`, `std_samp`,
`cov_samp`, `corr`, and the four `skew_*` and `kurt_*` bindings need a
`!!` before they are stored, as in the example: `!! missing` stores an
absent value.  `mean`, `var_pop`, `std_pop`, `cov_pop`, and `median`
divide only by a count, which is never zero, so they are a plain `real`,
and so is `quantile` at a fraction written as a number (below).

Reach for `!! missing` before a number.  A literal default such as
`stats.corr (|r| r.temperature) (|r| r.vibration) b !! 0.0` turns a
correlation that does not exist, over a single reading or a temperature
that never changed, into a plausible one: a zero that reads as "unrelated"
and that every later step takes at face value.  With `!! missing` the
column is a `real?`, the bag without an answer stays visibly absent, and a
later statistic over it must say what a missing value counts as.  A
literal default is right only when the number is meant, and then it says
so: `stats.var_samp b.temperature !! 0.0` takes the spread of a single
reading as zero.

## Median and quantiles

`stats.median` is the middle value of the bag, or the mean of the two
middle values when the bag has an even number of them.  `stats.quantile p`
interpolates linearly between the two values around position `(n - 1) p`
of the sorted bag, counted from zero, which is numpy's and pandas' default
method.  `p` is a fraction, `0.25` for the first quartile and `0.9` for
the 90th percentile.  A `p` written as a number outside `[0, 1]` is an
error at that number: `stats.quantile 90.0 b.x` is rejected with "`p` is
a fraction in [0, 1]; for the 90th percentile write 0.9".  A `p` the
program computes may fall outside the range, so `stats.quantile r.p b.x`
is a `real!`, invalid where `p` is outside it, never the smallest or
largest value in disguise.  Ties need no special handling.  Each sorts the bag, with
[`map_ranked`](views.md#places-in-an-order-map_ranked), so its cost grows
like a sort's.

## The most frequent value

`stats.mode` is the value that occurs most often in the bag.  Several
values can be equally frequent, and the answer must not depend on how the
rows happen to be stored, so the rule is fixed: among the most frequent
values, the smallest.  Unlike the other statistics it is not limited to
numbers: any column with an order works, an `int`, a `real`, a date, or an
[`ordered` enum](../modelling/scalar-types.md), whose smallest value is
its first declared variant.

```mensura
{{#include ../examples/view-mode.mensura}}
```

Text has no order, so the mode of a `text` column, or of an enum that is
not `ordered`, is not available this way.

The same question can be asked of the rows rather than of one column:
count the rows of each value, then keep the row with the largest count,
with [`last`](../windows/over-time.md#the-row-at-the-largest-value).  There
the choice among equally frequent values is yours, through the direction
of the value in the order:

```mensura
{{#include ../examples/mode-by-count.mensura}}
```

The `assume { complete }` sits before `promote status`, so it claims that
each machine's readings are all here.  That claim survives the count and
the `demote status` back to the machine, so `last` needs no second one.
Written after the `promote`, it would claim less: that each machine's
readings *of each status* are whole, which allows a status whose readings
were all lost, and `last` would then need its own claim.

## Counted observations

When a row stands for several observations, a reading seen `repeats`
times, `stats.quantile_w` takes the value and the count as two functions,
then the bag of rows:

```mensura
{{#include ../examples/view-weighted-quantile.mensura}}
```

The result is the quantile of the bag in which every row is repeated as
many times as it counts, so a count of one everywhere gives
`stats.quantile`.  A row that counts zero times takes no part.  The count
is an `int`; a negative count, or no observations at all, makes the
result invalid, so it is a `real!` and needs a `!!`.

## Units come along

A statistic of a dimensioned column keeps the column's dimension.  Above,
`spread` is a length, like the `vibration` it summarizes.  A variance
squares the dimension, so `stats.var_pop b.vibration` is an area, while a
correlation, a skewness, and a kurtosis have no dimension at all, whatever
their columns measure.

## The same answer every time

Adding floating-point numbers in a different order can change the last
digits of the sum, so in most tools a mean computed over a shuffled or
partitioned table can differ from the same mean computed in one pass.  In
Mensura every sum of `real` values is exact and rounded once at the end,
and every statistic is built on such sums.  A statistic therefore has the
same value however its rows were ordered or split, and a sum like
`1e100 + 1.0 - 1e100` is `1.0`, not `0.0`.

## Missing values and integer columns

A statistic never skips a missing value silently.  Over an optional column
it is an error, and the program says what a missing value should count as
before reducing, for example
`stats.mean (map (|v| v ?? 0.0) b.temperature)`, or drops the rows that
have no value, [below](#over-the-present-values-only).

An `int` column works as it is with every statistic: `stats.mean b.cycles`,
`stats.var_samp b.cycles`, `stats.quantile 0.9 b.cycles`.  Each value is
read as a `real`, exactly as `cast[real]` reads it, and the result is a
`real` too, the same number the statistic gives over that column
converted.  The median of `1 2 3 4` is `2.5`, and a quantile between two
counts interpolates between them.  `stats.mode` is the exception: its
answer is one of the values, so the mode of an `int` column is an `int`.

## Over the present values only

Many tools skip a missing value by default: pandas' `mean` is over the
values that are there.  In Mensura the skip is a stage of its own.  A
`filter` drops the rows with no value, and the column it tests is total
after it, so the statistic takes it as it is:

```mensura
{{#include ../examples/stats-present-values.mensura}}
```

`readings` is a registry, so each machine's bag is whole, and a filter
keeps what remains of it whole: `mean_present` needs no `assume`.  Over a
store, write `assume { complete }` after the filter, as for any reducer.

The statistic is then over the rows that have a value, not over all the
rows.  A mean of the present temperatures is not a mean of the readings,
and the program says which one it computes by where the filter stands.

A machine whose temperatures are all missing loses every row to the
filter, so `mean_present` has no row for it at all.  Look it up from the
table you want the answer for, with `lookup`, and the gap comes back as
a missing `mean`:

- `per_machine` looks up from the machine population: one row per
  machine, as pandas' `groupby(...).mean()` gives.
- `deviation` looks up from the readings themselves: one row per
  reading, as `groupby(...).transform("mean")` gives.

Do not write `lookup_total` here.  It requires a match for every row, so
the first machine with no temperature stops the view with an error naming
it.

A filter drops whole rows, so statistics that skip different columns
come from different pipelines: the mean temperature over the rows with a
temperature, and the mean vibration over the rows with a vibration, are
two filters and two views.
