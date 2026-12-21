# Syntax reference

The forms of the language: declarations, types, pipeline stages,
expressions, and the library.  Each section links to the pages that
explain it.

## A program

```mensura
{{#include ../examples/syntax-reference.mensura}}
```

## Declarations

A program is a sequence of declarations.  By convention names are
`snake_case`, except units, enums, and shapes, which are `PascalCase`;
the convention is a recommendation, and any case compiles.  Stores,
registries, and views must have names that differ in more than case, as
must the columns of one table, and a unit, shape, enum, or dimension
alias may not take a built-in type's name or another one's.  A name may
not start with `__`, which is reserved for the toolchain.  A comment runs from `//`
to the end of the line.

| Declaration | Form |
|---|---|
| import | `import name` |
| unit | `unit Name { field: type ... }`, or `unit Name {}` for a store of one row |
| enum | `enum Name { "a" "b" ... }`, or `enum Name ordered { ... }` |
| store | `store name { unit { Name } attr { field: type ... } }` |
| registry | `registry name { ... }`, with a store's body |
| shape | `shape Name { attr { field: type ... } }` |
| view | `view name { pipeline }` |
| constant or function | `let name { expression }` |

A partition divides a table into two parts by a condition on its key:

```mensura,ignore
partition name { source { table } parts { p { |k| condition } q { otherwise } } flow { p -> q } }
```

Inside a store or registry, after the `unit` clause:

| Block | Form |
|---|---|
| one row per key | `attr { field: type ... }` |
| many rows per key | `attr* { field: type ... }` |
| the table a unit-typed field refers to | `domain { field: table ... }` |
| how late a row may arrive | `lateness { field: duration }` |

A store or a view may claim shapes, and a view may be placed in a part of
a partition:

```mensura,ignore
store name : Shape { ... }
view name : Shape { ... }
view name in partition.part { ... }
```

See [Units and keys](../modelling/units.md),
[Stores and attributes](../modelling/stores.md),
[Registries](../modelling/registries.md),
[Shapes](../modelling/shapes.md), and
[Partitions](../splitting/partitions.md).

## Types

| Type | Written |
|---|---|
| text, whole number, real number, truth value | `text`, `int`, `real`, `bool` |
| calendar day, moment in time, clock reading with no zone | `date`, `instant`, `datetime` |
| enum or unit | its name |
| quantity with a dimension | `length[real]`, `(length / time)[real]`, `time[real]` |
| may be missing | `type?` |
| may be invalid (in an expression, never in a declaration) | `type!`, `type?!` |

The base dimensions are `length`, `mass`, `time`, `current`,
`temperature`, `amount`, and `luminosity`.  See
[Scalar types](../modelling/scalar-types.md).

## Pipelines

A view's body is a table followed by stages, each after `|>`.  A table is
a store, a registry, a view, or a part written `partition.part`.  A body
may bind names first, each binding ended by `;`:

```mensura,ignore
view name {
  let step = table |> stage;
  let (left, right) = step |> split |k| condition;
  right |> stage
}
```

In the lambdas below, `k` is the row's key, `r` is its other columns, and
`b` is the bag of rows that share a key.  A column is read as `k.field`,
`r.field`, or `b.field`.

The stages:

- `flat_map |k, r| record`: rewrite or expand rows; it never removes one.
- `filter |k, r| condition`: keep the rows where the condition is `true`.
- `map_bags |k, b| record`: reduce or scan each bag.
- `promote column ...`: move columns into the key.
- `demote column ...`: move columns out of the key.
- `group_by column ...`: make the named columns the key, moving the
  other key columns out and the named attributes in; `group_by ()` gives
  the empty key.
- `lookup table |k, r| key_record`: read another table at a key.
- `lookup_total table |k, r| key_record`: the same, where every row must
  find one.
- `lookup table`, `lookup_total table`: read a table that has no key.
- `split |k| condition`: divide into two tables.
- `(left, right) |> union`: put two tables back together.
- `pivot name value`: spread an enum column into columns.
- `unpivot name value`: gather columns into an enum column.
- `window w column width step`: assign rows to windows of time.
- `closed`: keep only finished windows.
- `last column`, `last (desc column)`, or `last (column, column, ...)`:
  keep each bag's row with the largest point, later columns breaking ties.
- `dense w population column`: complete the window grid.
- `assume { complete }`, `assume { arranged }`, `assume { confined }`:
  state a fact the checker cannot derive.

These are the only stages.  A function bound with `let`, or taken from a
module such as `series.lag`, works on values: apply it in the expressions
inside a stage, never as a stage after `|>`.

A `flat_map` body returns one record, an `if` whose branches are records
with the same fields, or a collection `(record, record)` to expand.  `()`
is the record with no fields: `flat_map |k, r| ()` keeps only the key,
and `map_bags |k, b| ()` gives each key once.  To drop rows, use
`filter`; its condition may not be missing, so state what a missing one
decides with `?? false` or `?? true`.

A table may have no key.  `group_by ()`, or `demote` of every key
column, gives one bag of all the rows, and a reducer over it gives one
row.  A lookup into a table with no key takes no key function: every
row reads that one row.

```mensura,ignore
view whole { t |> group_by () |> assume { complete } |> map_bags |_, b| (.m = stats.mean b.x) }
view v { t |> lookup_total whole }
```

See [Views](../transforming/views.md),
[Reshaping rows with flat_map](../transforming/flat-map.md),
[Keeping rows with filter](../transforming/filter.md),
[Pivoting and unpivoting](../transforming/pivot.md),
[Windows over time](../windows/over-time.md),
[Finality and the grid](../windows/finality.md), and
[Looking up another table](../splitting/lookup.md).

## Expressions

The expressions:

- `1`, `2.5`, `.5`, `5.`, `1e-3`, `"text"`: a number, a text.
- `(.a = x, .b = y)`: a record.
- `(...r, .a = x)`: a record that keeps a row's columns.
- `(x, y)`, and `()` when empty: a collection.
- `if condition then x else y`: a choice.
- `|x| expression`, or `|x, y| expression` for one pair: a function.
- `f x y`: an application.
- `#b`: the rows in a bag.
- `cast[real] n`, `cast[int, round] x`, `cast[int!, exact] x`: a conversion.
- `format "{:.2f}" x`, `format "{}" d`, `x |> format "{:+}"`: the text of
  a value.
- `format "{.a} x {.b:.2f}" r`: the text of a record's fields.
- `parse[int!] "{}" s`, `parse[date!] "{:%d/%m/%Y}" s`,
  `s |> parse[real!] "{:,}"`: a value from a text.
- `parse[.a: int!, .b: real!] "{.a} x {.b}" s`, read as
  `(parse[...] t s).a`: a record from a text.
- `missing`, `invalid "reason"`: a missing or invalid value; the reason, a
  string literal, is required and says which rule the value broke.
- `{ let a = x; let b = a * 2.0; (.a = a, .b = b) }`: a block, anywhere
  its result may stand.

The rounding modes of `cast` are `floor`, `ceil`, `trunc`, `round`, and
`round_even`.  To round a `real` to decimal digits and keep it a `real`,
use `math.round n x` or `math.round_even n x`.

A block names a value once.  It may stand anywhere its last expression
may, so a lambda body that returns a record or rows can be a block:
`|_, b| { let n = #b; (.n = n, .twice = n * 2) }`.  Each `let` sees the
lambda's parameters and the bindings before it.  A `let` holds a value,
never a record literal, a collection, or a function, and inside a lambda
it may not reuse a name already bound there.  Every `let`, in a block, a
view body, or a constant, must be read; discard an unused side of a
split with `_`.

A `format` template is a text literal with one placeholder, `{}` for
the plain text of the value or `{:spec}`, or with only named ones,
`{.f}` or `{.f:spec}`, which write a record's fields; `{{` and `}}`
are braces, and two placeholders are never side by side.
The specs are `{:+}` (always a sign), `{:N}` (padded to `N` characters),
`{:,}` (digits in comma groups of three), and `{:0N}` (zeros up to `N`
digits, `int` only) for numbers; `{:.Nf}` and `{:.Ne}` (`N` decimals,
fixed or scientific) for `real`; and a pattern of `%Y`, `%y` (two
digits), `%m`, `%d`, `%H`, `%M`, `%S`, `%L`, `%z`, `%b`, `%B` (and
`%-m`, `%-d`, `%-H` without a leading zero) for `date`, `datetime`, and
`instant`, as in `{:%d/%m/%Y}`; `%z` is required for `instant`, refused
for `datetime`, and a `date` takes no time.
`parse[T!]` takes the same templates and reads what `format` writes with
each spec (`{:,}` also reads a number with no comma); its bracket names
the type, `int`, `real`, `bool`, `date`, `datetime`, `instant`, `text`,
or an enum, always with `!`, and a text that does not match is an
invalid value.  A pattern for `parse` names a whole value, and `%y`
reads `00` to `68` as 2000 to 2068 and `69` to `99` as 1969 to 1999.
With named placeholders the bracket lists one `.f: T!` per field, in
any order, and the result is a record whose fields are invalid from the
first piece of the text that does not match.
`{:.Nf}` rounds the stored value to the nearest text with `N` decimals,
a tie to the even digit, so format the value itself rather than rounding
it first.

Operators, from the loosest to the tightest.  The pipe `|>` binds loosest
of all, then:

| Operators | Note |
|---|---|
| `or`, `and` | one word per chain; parenthesize to mix |
| `not` | |
| `==` `!=` `<` `<=` `>` `>=` `in`, `is missing`, `is invalid` | no chaining |
| `??` `!!` `<<` `>>` `<:` `:>` | one operator per chain |
| `+` `-` | |
| `*` `/` | |
| unary `-` | |
| `^` | |
| application, `#`, `.field` | |

`x ?? d` is `d` when `x` is missing, and `x !! d` is `d` when `x` is
invalid.  `<<` and `>>` are the smaller and the larger of two values, and
`<:` and `:>` keep the left and the right.  Arithmetic mixes `int` and
`real` in two places only: an integer literal beside a `real` reads as one
(`r.rate * 100`, `r.peak ?? 0`), and `/` divides truly whatever its
operands (`hits / total` is a `real`).  After `filter |_, r| not (r.x is missing)`,
`r.x` is total in the stages that follow, so a reducer over it needs no
`??`.  See [Missing and invalid values](../transforming/missing-and-invalid.md).

## Library

A module is used after `import`, and its members are written
`module.name`.  The helpers a module defines for itself are not
members (`stats.n` is an error), and your own names never
change what a module's function computes.  When a call to a module
function fails, the error points at the argument and says what the
function takes.

**`bag`** reduces a bag's column to one value: `bag.sum b.x`.

| | |
|---|---|
| `sum`, `prod`, `min`, `max` | of the values |
| `any`, `all` | of `bool` values |
| `count_known` | the values that are present |
| `count_true` | the true values |
| `count_if p` | the values that satisfy `p` |
| `first_by f key`, `last_by f key` | `f` at the first or the last row by `key` |

`first_by` and `last_by` read the rows with functions, so they take the
bag itself: `bag.last_by (|r| r.name) (|r| (r.x, r.at)) b` is the name
at the largest `x`, the latest among ties.

**`stats`** is descriptive statistics: `stats.mean b.x`.

| | |
|---|---|
| `mean`, `median`, `quantile q` | |
| `var_pop`, `var_samp`, `std_pop`, `std_samp` | |
| `skew_pop`, `skew_samp`, `kurt_pop`, `kurt_samp` | |
| `cov_pop`, `cov_samp`, `corr` | of two columns |
| `quantile_w q x n` | each row counts `n` times |
| `mode` | the most frequent value, the smallest among ties; any orderable column |

The two-column functions read each column with a function:
`stats.corr (|r| r.x) (|r| r.y) b`, and
`stats.quantile_w 0.5 (|r| r.x) (|r| r.n) b`.

**`math`** is functions on numbers: `math.sqrt x`.

| | |
|---|---|
| `abs`, `sqrt`, `exp`, `ln`, `sign` | |
| `div`, `mod` | floor division of `int`s and its remainder |
| `round n`, `round_even n` | to `n` decimal digits, ties away from zero or to even |
| `close_abs tol`, `close_rel r` | closeness of two values |

**`calendar`** is functions on dates and clocks: `calendar.year d`.

| | |
|---|---|
| `year`, `month`, `day`, `weekday`, `day_of_year` | parts of a `date`; Monday is `1` |
| `add_days n`, `add_months n` | move a `date`; months clamp to the last day |
| `days_between a b` | the days from `a` to `b` (dates do not subtract) |
| `hour`, `minute`, `second`, `date_of` | parts of a `datetime` |
| `date_in zone`, `datetime_in zone` | the `date` or `datetime` of an `instant` in an IANA zone |
| `instant_in zone` | the `instant` of a `datetime`; invalid for a skipped or repeated hour |

**`unicode`** is functions on text: `unicode.lower s`.

| | |
|---|---|
| `lower`, `upper`, `trim` | |
| `contains x`, `starts_with x`, `ends_with x` | whether the text has `x` |
| `byte_length`, `code_points` | lengths in UTF-8 bytes and in code points |
| `join sep a b` | `a`, then `sep`, then `b` |

**`series`** computes one value per row of a bag, in an order:
`series.cumsum (|r| r.x) (|r| r.at) b`, where the first function reads
the value and the second reads what to order by.

| | |
|---|---|
| `cumsum`, `running_min`, `running_max` | |
| `first_value`, `last_value` | |
| `lag`, `lead` | the previous and the next row's value |
| `rank` | takes the order only |

`series.rank (|r| r.at) b` ranks by `at`.  Wrap an order in `desc` to
reverse it.  An order may be several values in parentheses,
`|r| (r.day, desc r.seq)`: compared on the first, and on the next only
among rows equal on the ones before.

**`si`** is units of measure: `15.0 * si.minute`, `2.0 * si.kilometer`.
The base units `second`, `meter`, `kilogram`, `ampere`, `kelvin`, `mole`,
and `candela` need no import, and `si` offers them too: `si.second` is
`second`.

The reductions are built from four functions that need no import, and
that take an operator in backticks: `fold` reduces a bag, `scan` and
`prescan` walk it in order, and `fold_by` reduces it in order.  `fold_by`
also takes any function `|acc| |x| ...` of the type it folds.
`map_ranked` takes a weight instead of an operator and gives each element
its place in an order: the weight strictly below its key and the weight
through it, equal for ties.

```mensura,ignore
fold `+` (|r| r.x) b
scan `>>` (|r| r.x) (|r| r.at) b
fold_by (unicode.join ", ") (|r| r.name) (|r| r.at) b
fold_by `:>` (|r| r.name) (|r| (r.x, r.at)) b    // bag.last_by
map_ranked (|_| 1) (|below| |through| |r| below + 1) (|r| r.x) b
```

See [Descriptive statistics](../transforming/statistics.md),
[Functions on numbers](../transforming/math.md),
[Dates and times](../transforming/calendar.md),
[Functions on text](../transforming/text.md),
[Writing values as text](../transforming/format.md), and
[Views](../transforming/views.md).

## Running a program

```text
mensura check program.mensura
mensura run program.mensura --data <dir> --out <dir>
mensura run program.mensura --load <bindings.toml> --out <dir>
mensura run program.mensura --load <bindings.toml> --bind <store>=<file>
mensura scaffold data.csv [--delimiter ';']
mensura scaffold data.csv --key <columns> --rows one|several --complete|--partial [--bindings <bindings.toml>]
```

`--data` reads each store from `<store>.csv` in the directory, with one
column per field, and `--out` writes each view to `<view>.csv`.  A field
reads the header of its name, or else the one header that reads as its
name in lowercase with `_` for spaces and punctuation (`Weekly Hours` for
`weekly_hours`).  A bindings file, passed with `--load`, names the file
of a store, the header of a field, and the cell texts read as missing;
its file names are relative to itself, or else to the directory you run
from:

```toml
[[load]]
store = "readings"
file  = "sensor_log.csv"

[load.columns]
reading = { header = "Value (raw)", missing = ["n/a"] }
```

A field keeps its name whatever the header says; a field whose header
reads as its name (`temp` under `Temp`) needs no entry.  `--bind` names a
store's file from the directory you run from.  `mensura scaffold` shows
what a CSV file holds; given its key, rows per key (`attr` or `attr*`), and
whether it is complete (a registry), it prints the file's store and writes
the bindings it needs.  See
[Loading and exporting files](../getting-started/loading-and-exporting.md)
and its section
[When the files do not match the names](../getting-started/loading-and-exporting.md#when-the-files-do-not-match-the-names).
