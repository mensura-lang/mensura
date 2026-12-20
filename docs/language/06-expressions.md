# Expressions

Mensura has one expression sublanguage.  The same grammar and the same
typing rules are used everywhere an expression is evaluated: an
authorization predicate (`when:`, `where:`), an auto-filled field
(`@auto(...)`), and, later, every operation in a data pipeline.  A site
differs only in the **context** it exposes (the names in scope) and the
**result type** it requires; the language itself is defined once.  This
is the decision recorded in `docs/decisions/0007-single-expression-sublanguage.md`.

This document defines the expression sublanguage: how values are written
and combined, what the operators are and how they union, and how the
multiset of rows at a key, and the possibly missing values inside them,
surface in expressions.  The
concrete LL(1) grammar lives in `04-grammar.md`; this document is about
meaning and shape, and quotes grammar only where it clarifies a design
choice.  Casing of names follows `05-naming-and-casing.md`.  The
table-level operations (`flat_map`, `map_bags`, the joins, `split`, the `|>`
pipe) are part of this same sublanguage but are catalogued in the
pipeline document; this document stops at the value level.

The syntax shown is preliminary, like the rest of the language docs at
this stage; the design content is not.

## Purity and contextual execution

Every expression is **pure** and **lazy**.  It is a description of a
value computed from the names in scope; it reads no external state,
performs no side effect, and does not decide when it runs.  Evaluation
is **contextual**: the site that hosts the expression supplies the free
names, fixes the expected result type, and owns the decision of when and
how the description is executed.  An authorization predicate runs when a
request is checked; an `@auto` expression runs when a row is written; a
pipeline expression runs when its view is materialized.  The expression
text is the same kind of thing in every case.

A consequence worth stating up front: because expressions are pure
descriptions and not statements, there are no special evaluation
contexts.  An operation that needs to compute something per row receives
an explicit function (a lambda), not an implicitly scoped block.  This
keeps every construct an ordinary value or an ordinary application.

## Application and grouping

Function application is **juxtaposition**, written left to right and
left-associative: `f x` applies `f` to `x`, and `f x y` is `(f x) y`.
Multi-argument functions are **curried**: a two-argument function is
applied as `f x y`, and partial application (`f x`) is an ordinary
value, which is what lets pipeline operations compose with the `|>`
pipe.  There is no `f(x)` call form; `f (x)` is simply `f` applied to a
parenthesized group and means the same as `f x`.

Each bracket has exactly one role:

- **`( )`** is for grouping, the homogeneous collection, and records.  `(e)`
  is `e`; `()` is the empty collection and `(a, b, ...)` a collection of like
  values (the form a `flat_map` body uses to drop or expand rows, and the form a
  merge consumes, for example `(train, test)`); and `(.a = x, .b = y)` is a
  labeled **record**, where the leading `.` marks a field.  A record item
  may also be a **spread** `...e`, which expands to the fields of the
  record `e`: `(.celsius = r.kelvin - 273.15, ...r)` computes one column
  and keeps the rest.  An explicit field overrides a spread field of the
  same name wherever it is written; two explicit fields, or two spreads,
  sharing a name are an error.  The order of a record's fields carries no
  meaning, so `(.a = x, ...r)` and `(...r, .a = x)` are the same record
  (`docs/decisions/0043-record-spread.md`).  A `( )` is *either* a
  positional collection or all record items, never mixed.  A
  heterogeneous sequence `([ ... ])` is reserved for the future (ADR 0015).
  In an **order key**, `(a, desc b, ...)` is a lexicographic key (ADR
  0078): compared on `a`, then on `b` among elements equal on `a`, each
  component in its own direction.  Its components need not share a type,
  and it is not a value: it cannot be stored or computed with.
- **`{ }`** is for blocks and declaration bodies.  In expression
  position it is a block, `{ let a = x; result }`, a value wherever its
  result may stand ("Blocks" below,
  `docs/decisions/0072-value-blocks.md`).  An operation's block argument
  keeps its own meaning by position, which is why `assume { complete }`
  is just `assume` applied to a block.
- **`[ ]`** is a parameter list at a declaration site, such as
  `Tabular[Person]` or `FeatureWindow[U]`.  It does not appear in
  expressions.
- Application is juxtaposition and uses no bracket at all.

Because application binds tighter than every infix operator, `f x + g y`
is `(f x) + (g y)`, and `data |> flat_map f` is `data |> (flat_map f)`.

The `|>` pipe is **reversed application**: `x |> g` means `g x`, nothing
more.  Application is the one primitive; the pipe only reverses it.  This
single rule, with currying, is what relates the application and pipe
spellings of an operation.  It collapses the four ways one might write a
two-argument call into **two** equivalence classes, not one:

| juxtaposition | means                            | pipe mirror     |
| ------------- | -------------------------------- | --------------- |
| `f a b`       | `(f a) b`                        | `b \|> f a`     |
| `f (a, b)`    | `f` applied to the pair `(a, b)` | `(a, b) \|> f`  |

So `f a b` is the same as `b |> f a`, and `f (a, b)` is the same as
`(a, b) |> f`, but `f a b` is **not** the same as `f (a, b)`: the first
passes two curried arguments, the second passes one argument that is a
pair.  That distinction is not an extra rule to learn; it falls out of
currying, and each pipe form is the exact mirror of a juxtaposition form.
This is the discipline recorded in
`docs/decisions/0018-application-piping-equivalence.md`; how the checker
realizes it is `docs/toolkit/01-application-checking.md`.

## Values

The atomic values are:

- **Numbers**: integer and real literals such as `42` and `3.14`.  A
  real literal has a fraction, an exponent, or both (`1e5`, `1.5e-3`);
  the spelling decides the type, and `04-grammar.md` gives the grammar.
  These
  are dimensionless and are stored in whatever numeric representation the
  runtime configuration selects.  Ordinary arithmetic applies to them.
  A `real` is always finite.  An operation the data can make undefined
  (division by zero, a negative number to a fractional power, zero to a
  negative power) is `invalid` where the checker cannot rule it out,
  below; overflow is unrepresentable, as integer overflow is (below),
  and a literal too large for a `real` is a lex error.  There is no
  `NaN` or infinity to store.  Underflow rounds toward zero, as any real
  result rounds.
- **Strings**: `"text"`.
- **Booleans**: `true`, `false`.
- **Collections**: `(a, b, ...)`, a homogeneous sequence of like values; `()`
  is the empty collection.  A `flat_map` body uses this to drop (`()`) or expand
  (`(a, b)`) rows (ADR 0015).
- **Records**: `(.a = x, .b = y)`, labeled products; a field may carry an
  explicit type, `(.a : T = x)`.  `:` is typing, `=` is the value, matching
  the other expression-level binder, the statement `let`
  (`name [: Type] = value`); item-level bindings are brace-closed instead
  (`12-modules-and-imports.md`).  A record field carries no
  `const`/`var` role marker; the marker ADR 0015 reserved is dropped
  (`docs/decisions/0019-attr-blocks-and-dropped-const-var.md`).
- **Lambdas**: `|x| e` and `|x, y| e` (see below); an optional return type is
  written `|x| : T e`.
- **Conditionals**: `if c then a else b` (see below).
- **Names**: an identifier resolved against the site's context.

Member access is written `a.b.c` and binds tighter than application, so
`f a.b` is `f (a.b)`.

Dimensioned values need no literal form: a physical quantity is written
with ordinary multiplication against a unit constant
(`9.8 * meter / second^2`; see `11-physical-units.md`, ADR 0026).  The
`NxE` measured literal (`10x3`) once reserved here coupled a dimension
with a measurement precision; ADR 0026 separates the two, so the literal
is deferred with the future precision library and is no longer reserved
for units.

### Lambdas

A lambda is an anonymous function written `|x| e`, with parameters
between bars and the body after, following Rust.  Multiple parameters
are comma-separated: `|a, b| a + b`.  Lambdas are the explicit way to
give an operation a per-element computation, for example a reduction's
mapper `|v| v * v`, or a predicate folded with `` `or` `` to quantify
(`fold `or` (|v| v > 30) b.readings`).  Pipeline lambdas are **key-first**,
binding the key before the
value: `flat_map`/join `|k, r|`, `map_bags |k, b|`, `split |k|` (ADR 0015, and
`07-pipelines.md`).  `|_, r|` ignores the key.

The closing bar of a lambda and the `|>` pipe both use `|`.  The two
never collide in practice: `|>` is the pipe and is always infix, while a
lambda's bars are `|` immediately followed by a parameter list, never by
`>`.  The single lexing wrinkle is a closing bar pressed against a `>`
with no space (`|x|>0`), which a maximal-munch lexer would read as
`|x` then `|>`; writing the comparison with a space (`|x| > 0`)
resolves it, and the formatter enforces that spacing.

### Blocks

A block names a value once and reads it as often as needed:
`{ let a = x; let b = f a; result }`.  It is admitted exactly where its
result expression is, and its value is the result's, with the bindings
in scope (`docs/decisions/0072-value-blocks.md`).  That includes the
places a stage reads a record: a `map_bags` body, a `flat_map` row,
collection, or `if` over rows, and a lookup's key record.  There the
stage reads the block's result, and every record rule applies to it
unchanged.

```mensura
readings
|> flat_map |_, r| {
     let gross = r.price * cast[real] r.quantity;
     if gross <= 0.0 then () else (.gross = gross, .net = gross - r.discount)
   }
```

Bindings are sequential: each sees the lambda's parameters, the earlier
bindings, enclosing blocks, and the top-level names.  A binding may hold
any value, including a row, a unit-reference group, the fiber, or the
record a record `parse` returns, and may carry an ascription
`let a: real? = ...` that widens its markers.  A binding may not bind a
record literal or a collection (only a stage builds those), a function
(only a top-level `let` creates one), or a `let (a, b)` pair (only a view
body has one), and an `assert` is not admitted.  Inside a lambda, a
binding may not reuse a name already bound there, by a parameter or by
another binding.  A bound name is a path, so a state test on it narrows
the branch it guards.

Every `let` is read: a binding whose name nothing reads is an error, in
a value block, a top-level const block, and a view body alike.  A block
means its result with each binding substituted, so naming a value
changes no result; the evaluator computes each binding once.

### Conditionals

A conditional is written `if c then a else b` (ADR 0015): the condition `c` is
a known boolean, and the two branches must have the same type, which is the
type of the whole expression.  Both branches are always present; there is no
`else`-less form.  It is an ordinary value, so it nests anywhere an expression
is expected, including a field value, `(.flag = if r.hot then 1 else 0)`, and
a `flat_map` body, where `if c then r else ()` keeps or drops the row.  Each
branch is typed under the facts the condition establishes for it (below).

## Operators and precedence

The precedence order is **partial** (ADR 0040).  The rule fits in a
breath: school math chains, one logic word chains, and everything else
takes parentheses.  The ordered spine, from loosest-binding to tightest:

| Operators | Associativity | Notes |
|---|---|---|
| `\|>` | left | the pipe; loosest, accepts anything |
| `or`, `and` | left | one homogeneous level: a chain is one word |
| `not` | prefix | |
| `== != < <= > >=`, `in`, `is missing`, `is invalid` | non-associative | |
| `+ -` | left | |
| `* /` | left | |
| `-` | prefix (unary) | |
| `^` | right | |
| application | left | juxtaposition |
| `#` | prefix | cardinality; its operand is a member access |
| `.` | postfix | member access, tightest |

One level is **unranked**: `??` (the coalescing discharge, ADR 0039),
`!!` (the failure discharge, ADR 0056),
and the tacks `<< >>`, `<: :>` (ADR 0031).  Its operands are
arithmetic-or-tighter, so `a + b << c` is `(a + b) << c` and
`r.previous ?? 0.0 * kelvin` needs no parens; a self-chain keeps its
associativity (`??` discharges right, a tack folds left); and any other
meeting, with a different unranked operator, a comparison, `is`, or a
logic word, is a parse error naming both operators and the fix
(`(a << hi) >> lo`, `(a ?? b) < c`, `(a < b) ?? false`).  The ladder is
closed: a future operator is born unranked, and a rank must be earned
by decision record (ADR 0040, Decision 4).

Most operators use tokens the lexer already emits; ADR 0031 adds `#`,
`<<`, `>>`, `<:`, and `:>`, and ADR 0039 adds `??`.  A few rules the
layering implies:

- **Comparisons do not chain.**  `a < b < c` is rejected; a conjunction
  (`a < b and b < c`) says it instead.  This keeps the comparison level
  non-associative and unambiguous.
- **`and` and `or` do not mix bare.**  `a and b or c` is rejected;
  `(a and b) or c` says which way it groups.  A chain of one word needs
  no parens, and neither does a conjunction of comparisons,
  `a < b and c < d`.
- **`not` sits below the comparisons**, so `not a == b` is
  `not (a == b)`, matching the common reading.
- **Unary minus and `^`.**  `^` binds tighter than unary minus, so
  `-2^2` is `-(2^2)`; the right operand of `^` may itself be a unary
  expression, so `2^-3` is `2^(-3)`.
- **`-` between two atoms is subtraction**, never application of a
  negated argument.  `f - x` is subtraction; a negated argument must be
  parenthesized, `f (-x)`.  This is the one ambiguity juxtaposition
  introduces, and it is resolved in favour of the binary reading.
- **`#` binds looser than `.` and tighter than the comparisons**, so
  `#b.x` is `#(b.x)` and `#b > 3` reads as written.  It also sits inside
  the application spine, so `f #b` is `f (#b)`.

### The four operators of ADR 0031

`a << b` and `a >> b` are the **binary minimum and maximum**.  Both
operands are of one orderable domain, dimension included, and the result is
of that domain, so the earlier of two dates and the smaller of two
temperatures both work.  They are independently useful (clamping,
earlier-of-two-dates), and they are also the rows the aggregate minimum and
maximum derive from.

`a <: b` and `a :> b` are **keep-left** and **keep-right** (APL's tacks):
`a <: b` is `a`, `a :> b` is `b`, both operands of one domain.  Their
algebra is two lines deep, associative but *not* commutative, with no
identity.  Their scalar reading is trivial by design; their habitat is the
backticked combiner slot (`07-pipelines.md`), where they are what make the
ordered window operations derivable.

`#b` is the **cardinality** of a bag of rows: the number of rows in the
fiber `b`.  Unlike the value reductions it does not require a total bag, because
it never reads the values: a row whose column is missing still counts, and
the empty bag counts zero.  The operand is the fiber itself (ADR 0052).
`#b.x` is rejected: projection keeps every row, so it would always equal
`#b` while reading like SQL's `COUNT(x)`, which skips missing values.
Counting the rows where a column is present is `bag.count_known b.x`, a
fold at `+` whose mapper is `|v| if v is missing then 0 else 1`, so it is
total over an optional column.  Over a `bool` column it counts present
values, true and false alike; the true values are `bag.count_true b.x`,
the fold `fold `+` (|v| if v then 1 else 0) b.x`.  More generally,
`bag.count_if p b.x` counts the values that satisfy the predicate `p`
(`bag.count_if (|t| t > 30.0) b.temp`), and over the bag of rows itself
`p` receives a whole row (`bag.count_if (|r| r.alarm and r.temp > 30.0)
b`).  Both decide with an `if`, whose condition is total, so over an
optional column the predicate states what a missing value counts as
(`bag.count_if (|v| v ?? false) b.x`); `bag.count_true` over an optional
column is rejected rather than skipping the missing values silently
(ADR 0039 decision 3).

A backtick-quoted operator (`` `+` ``, `` `<<` ``, `` `:>` ``) is a
**combiner**, the argument the reductions take.  The set of admissible
operators is closed, so an unknown combiner is an error naming the table;
it extends by decision record, never by assertion at a call site.

An **order key** is the lambda the ordered primitives (`scan`,
`prescan`, `fold_by`, `map_ranked`) take, and `last`'s point is its
column-name form.  It lands in an orderable domain, total and valid,
since a missing or failed value has no place in the order; `desc e`
orders by the dual; and a parenthesized sequence `|r| (r.day, desc
r.seq)` orders lexicographically, the later components deciding only
among elements equal on the earlier ones (ADR 0078).  `desc` of a
sequence flips each component, and a nested sequence flattens.  No rule
places missing values first or last: a placement is written as a leading
component (`|r| (if r.x is missing then 0 else 1, r.x ?? 0.0, r.at)`).
The typing of keys, and when an order is tie-free, is
`09-typing-reference.md` section 5.4.

### Temporal arithmetic (ADR 0036)

The temporal point domains carry torsor arithmetic, not numeric
arithmetic: a point and a duration are different things, and the
operator rules keep them apart.  Three rows, gated by
`formal/Mensura/Units/Torsor.lean` (ADR 0021):

- `instant - instant : time[real]`.  The difference of two absolute
  points is an ordinary duration, usable wherever a quantity is:
  `r.ended - r.started > 10.0 * si.minute` is a plain dimensioned
  comparison.
- `instant + time[real] : instant` and `instant - time[real] : instant`.
  A duration translates a point, and the point is written first; nothing
  else moves a point.

Nothing else types.  Two instants do not add (a point is not a
quantity, ADR 0036 decision 3), a point never scales, `date` has no
arithmetic at all until `diff(date)` is settled (decision 4), and
`instant` never mixes with `date` or `datetime`: they are different
temporal families, and no conversion relates them without a zone.
`date - date` is rejected with a pointer to `calendar.days_between`,
which counts the days as an `int` (ADR 0073).  A `datetime`, a wall
clock with no zone, has no arithmetic either, not even a difference: a
wall clock is not uniform across a clock change, so a program converts
both readings with `calendar.instant_in` and a zone and subtracts the
instants.

**Translation is exact or unrepresentable.**  The duration operand must
be a whole number of milliseconds, `instant`'s resolution: translating
by `0.0001 * second` (a tenth of a millisecond) is unrepresentable
(below), never a rounding.  Silent rounding could send equal points to
unequal ones (breaking key identity) and would drift a window grid
slowly and invisibly.  A result outside the representable range (years
0001-9999) is likewise unrepresentable.  The extents that matter most are const expressions, so the M5
windows slice moves their check to compile time (ADR 0030).

### Scalar functions: `math`, `calendar`, `unicode` (ADR 0061)

Functions on numbers live in the bundled `math` module, imported like
any other: `math.abs`, `math.sqrt`, `math.exp`, `math.ln`, `math.div`
and `math.mod` (floor division and its remainder, which has the
divisor's sign), `math.round n x` and `math.round_even n x` (below),
`math.sign`, and the closeness predicates
`math.close_abs tol a b` and `math.close_rel r a b`.  They lift `?` and
`!` like operators.  An undefined case is `!` unless a sign fact rules
it out (`math.sqrt (x * x)` and `math.ln 2.0` are plain), and a result
too large keeps the plain type, as `*` does.  Dimensions follow the
function: the root of an area is a length.  `int / int` stays undefined,
and rounding a `real` to an `int` stays `cast[int, mode]`.

`math.round n x` rounds a dimensionless `real` to `n` decimal digits
after the point, a negative `n` to tens, hundreds, and so on, and gives a
`real`.  Ties go away from zero, as in `cast[int, round]`;
`math.round_even` sends them to even, as `cast[int, round_even]` does.
The tie is decided once, on the exact binary value, and the decimal
result is then read as the nearest `real`: `2.675` is held as
`2.67499...`, so both give `2.67` at two digits, as `format "{:.2f}"`
writes it.  A quantity is rejected, since decimal places depend on the
unit; it is divided by a unit first.  Both are defined on every value,
and a result past the `real` range is unrepresentable.  Closeness is never an
equality: it is not transitive, so it is no key and no `lookup`
criterion, and it has no default tolerance.  `09-typing-reference.md`
section 5.6 tabulates the rules.

The bundled `calendar` module holds the functions on dates
(`calendar.year`, `calendar.weekday`, `calendar.add_months`,
`calendar.days_between a b`, and `calendar.date_in zone t`, the civil
date of an instant in an IANA zone, which fails on an unknown zone), on
wall clocks (`calendar.hour`, `minute`, `second`, and `date_of` of a
`datetime`), and the two crossings between a wall clock and a moment:
`calendar.datetime_in zone t` and `calendar.instant_in zone dt`, the
second failing also on a reading the zone's clock skips or shows twice
(ADR 0073).  A zone written as a string literal is looked up when the
program is checked: an unknown one is a diagnostic, and the result
loses the zone's `!`; for `instant_in` only a fixed-offset zone
(`"UTC"`, `"Etc/GMT+3"`) removes it, since any real region may gain a
clock change.  `unicode` holds those on text
(`unicode.lower`, `unicode.trim`, `unicode.contains needle s`, and the
two counts `unicode.byte_length` and `unicode.code_points`, and
`unicode.join sep a b`, which `fold_by` folds with to list a bag in a
key's order).  None reads
a locale, the clock, or an ambient zone, and the same section tabulates
them.

### Conversions: `cast` (ADR 0053)

An `int` becomes a `real` without a cast in two places only, where
nothing is lost (ADR 0074):

- an integer literal beside a `real`-backed value, as an operand of
  `+ - * /` or `< <= > >=`, the default of `??` or `!!`, or a branch of
  an `if`: `r.duration > 180`, `r.rate * 100`, `r.peak ?? 0`.  It
  becomes the bare `real` of its value, so `mass + 1` is still a
  dimension error and `2 * mass` a mass.  A binding keeps its own type
  (`let limit { 80 }` is an `int`), and a function argument, a record
  field, and the exponent of `^` do not adapt;
- an `int` operand of `/`, which is true division: `hits / total` is a
  `real`, and `int / int` never truncates.

Anywhere else an `int` and a `real` do not mix, and the conversion is
written.  It has one form, `cast[T] x`, or
`cast[T, mode] x` when there is more than one way to convert.  The
bracket holds only compile-time choices (the target type, then a mode
name); the operand is an ordinary argument, so `x |> cast[real]` is the
same cast.  The table is closed:

| From to | Form | Notes |
|---|---|---|
| `int` to `real` | `cast[real] n` | total; exact up to 2^53 |
| `real` to `int` | `cast[int, m] x` | `m` is `floor`, `ceil`, `trunc`, `round`, or `round_even` |
| `real` to `int!` | `cast[int!, exact] x` | invalid unless `x` is a whole number |
| `real` to `real` | `cast[real] x` | the identity |
| `int` to `int` | `cast[int] n`, `cast[int, m] n` | the identity, for every mode `m` |

A cast to the type its operand already has is the operand itself, so
code written once for `int` and `real` alike may convert unconditionally.
It still cannot fail: `cast[int!, exact]` of an `int` is an error.

`round` rounds half away from zero (`2.5` is `3`, `-2.5` is `-3`);
`round_even` rounds half to even (`2.5` is `2`, `0.5` is `0`).  A
rounded value outside the `int` range is unrepresentable.

The bracket's type is the result type, the failure marker `!` included
(ADR 0056).  A conversion that can fail must say so: `cast[int, exact]`
is an error asking for `cast[int!, exact]`, and a total conversion takes
no `!`.  No target takes a `?`: an optional operand lifts as for every
operator (`cast[real]` of an `int?` is a `real?`, and `cast[int!, exact]`
of a `real?` is an `int?!`), so the absence of the operand and the
failure of the conversion stay two different states.  A missing or
inapplicable mode is an error listing the valid ones.  Over a bag the
cast applies element-wise.

Three things are never a cast:

- **Dimensions.**  A quantity is made with `x * si.km` and read as a
  number with `d / si.km` (`11-physical-units.md`).
- **Text.**  Converting to or from `text` is the job of `format` and
  `parse` (ADR 0057, below).
- **`bool` to `int`.**  Counting true values is `bag.count_true` and
  `bag.count_if`.

Only `cast` and `parse` take bracketed arguments; any other head is
applied by juxtaposition.  The former `to_real` is retired: `cast[real]` replaces
it, and the old spelling is rejected with a hint naming the new one.

### Text from values: `format` (ADR 0057)

`format t x` writes `x` as text in the template `t`, a string literal
checked with the program.  `format` is ambient, like `cast`, and cannot
be redeclared.  The template holds one anonymous placeholder, `{}` or
`{:spec}`, or only named ones, `{.f}` or `{.f:spec}`, never both; `{{`
and `}}` are literal braces.  `{}` writes the canonical text of decision 4 of the
ADR, the scalar grammar's.  The specs are `{:+}`, `{:N}`, and `{:,}`
(comma groups of three, ADR 0068) on `int` and `real`, `{:0N}` on
`int`, `{:.Nf}` and `{:.Ne}` on `real`, and a pattern of `%`
directives on `date`, `datetime`, and `instant`; `text`, enums, and
`bool` take none.  A pattern may write part of the value
(`format "{:%Y-%m}" r.day` writes `2026-03`), and `%y` writes the last
two digits of the year.  An `instant` pattern needs `%z`, since a clock
text without an offset reads as local time; a `datetime` pattern
rejects `%z`, and a `date` pattern rejects time directives, pointing to
`calendar.date_of` (ADR 0073).  A spec that does not fit the
value's type is a type error, and so is a quantity: divide by a unit
and write the unit in the template (`format "{} km" (d / si.km)`).
`.Nf` and `.Ne` round the binary value correctly, ties to even.  The
result is `text`, carrying the value's `?` and `!`: `format` itself
never fails.  No result depends on a locale, and every result is NFC.
A const `format` is not yet implemented.

With named placeholders, `format t r` writes each named field of the
record `r` in its placeholder, with that placeholder's spec:
`format "{.qty} x {.price:.2f}" r`.  The record may carry fields the
template does not name, so `r` is often a whole row; each named field
must be a single value.  The text is failed if any named field is,
otherwise missing if any is.  Two placeholders are never adjacent (a
reader could not tell where one value ends), and a field occurs at
most once.

### Values from text: `parse` (ADR 0057, ADR 0068)

`parse[T!] t s` reads the text `s` in the template `t` as a value of
type `T`: `int`, `real`, `bool`, `date`, `datetime`, `instant`, `text`,
or an enum.  The bracket is the result type and carries its `!`; a `?` in it is an
error.  The template is the same string literal `format` takes, with
one placeholder, and each spec reads exactly the texts `format` writes
with it, widened only where the type's own grammar is (`1.50` and `.5`
under `{}` for a `real`) and under `{:,}`, which also reads a number
with no comma (`1234`); commas, when present, must group by three.  A
text outside the template's language is
the failed value, never an evaluation error and never a missing value;
a `text?` gives a `T?!`, missing exactly when the input is.  A `text`
or enum placeholder takes the text up to the literal after it; any
other takes the longest prefix in its language, without backtracking.
So `parse` rejects a template whose literal after the placeholder could
continue the value (`"{}5"`, or `"{}."` for a `real`, which reads
`5.`), a `date` pattern without a year, month, and day, and a
`datetime` or `instant` pattern without a year, month, day, hour, and
`%M`; absent seconds and milliseconds read as zero.  The year may be
`%Y` or `%y`, which reads `00` to `68` as 2000 to 2068 and `69` to `99`
as 1969 to 1999, the POSIX rule; with both, they must agree.  `parse`
cannot be redeclared and is not evaluated in a const expression.

The record form `parse[.f: F!, ...] t s` reads a template with named
placeholders.  The bracket holds one field entry per placeholder, in any
order, each type with its `!`; a field entry is decided by its leading
`.`, and only `parse` accepts one.  The result is a record whose every
field is `F!`, with no marker on the record itself, so it is read by
member access: `(parse[.qty: int!, .price: real!] "{.qty} x {.price}"
r.label).qty !! 0`.  The input must be a total `text`.  The one pass
stops at its first mismatch, and a field is valid exactly when the pass
got through the literal text after its placeholder, and through the end
of the text for the last one: the failed fields are a suffix in template
order, and the last field tests the whole text.  The read-back rules
above hold for each placeholder; a one-character literal between two
placeholders counts as followed by a digit, since the next value may
start with one (`"{.a}e{.b}"` is rejected for a `real` `a`).

## Cardinality and missing values

A table keys a **multiset of nested rows**: at a key there may be no row
(`card 0`, "not sampled"), one row, or several.  That row count is the
**cardinality**, and it is the only multiset in the model.  A single
value inside a row is **not** a multiset: each value is either **known**
or **missing**, always 0 or 1 (`Cell = Option` in
`formal/Mensura/Core/Defs.lean`).  Cardinality (how many rows) and
missingness (whether a value is there) are orthogonal axes.

A value-scoped expression runs at one row, so a bare column read there is
a single value.  A bag-scoped expression (the `b` of a `|k, b|` lambda, see
`07-pipelines.md`) sees the whole bag of rows at a key, so a column read
there is the **bag** of that column's values across the rows.  Operators
state what they accept on each axis, and the language never silently
bridges either gap:

- **Scalar operators** (`+ - * / ^`, the comparisons, `and`/`or`/`not`)
  require **a single value**: cardinality 1.  Applying one to a bag is a
  **hard type error**, not an implicit fold.  Numeric splits into `int`
  and `real`, and operators are gated by the scalar domain (ADR 0014):
  operands must match, except that an integer literal beside a `real`
  and an `int` operand of `/` read as `real` ("Conversions" below),
  `/` has a `real` result, `==`/`!=` is
  not defined on `real`, and ordering (`< <= > >=`) and `min`/`max`
  apply to the orderable domains (`int`, `real`, `date`, `datetime`,
  `instant`).
- **The missing axis lifts** (ADR 0039).  An optional operand is
  accepted, and the result is then optional: absent when any operand is
  absent, the ordinary application otherwise, with the domain and
  dimension rules unchanged under the `?`
  (`formal/Mensura/Expr/Missing.lean`).  So `r.previous + 1.0` over a
  `real?` is a `real?`, and `r.temp > r.previous` is an **optional
  boolean**.  There is no three-valued logic: `false and missing` is
  missing, not false, because absence absorbs uniformly.  (For the same
  reason `and`/`or` evaluate both operands rather than short-circuiting,
  like the tacks: a diagnostic in the discarded side still surfaces.)
- **Decision boundaries stay total** (ADR 0039 decision 3).  Absence
  flows through values; it never flows past a decision unconsulted.  An
  `if` condition (and therefore a `flat_map` filter) demands a total
  boolean, so an optional comparison must state its absent-row policy:
  `(r.temp > r.previous) ?? false`.  A fold or scan accumulates total
  values, so a mapper over an optional column is rejected until it is
  discharged; no aggregate skips absent values silently.  Keys are total
  (ADR 0010).  `#` counts rows, never values, and is unaffected.
- **`??` is the only exit from optionality**: `e ?? d` is the present
  value or the default, whose domain must match, dimension included
  (`?? 0.0 * kelvin`, not `?? 0`).  Right-associative: a chain
  discharges at its first present value and is total exactly when its
  final default is.  Every `??` is a grep-able policy statement; there
  is no implicit collapse anywhere else in the language.
- **Reduction** is the explicit way to consume a bag.  `fold` is the
  primitive (`fold `+` (|v| v) b.credits`), `#` counts a bag's rows (`#b`), and
  membership `v in b.tags` tests.  The named reductions (`bag.sum`,
  `bag.min`, `bag.max`, `bag.any`, `bag.all`, `bag.prod`,
  `bag.count_known`, `bag.count_true`, and `bag.count_if`, and over the
  fiber `bag.first_by` and `bag.last_by`, the value at either end of an
  order) are const bindings in the `bag` module rather than
  builtins, so they are imported
  (ADR 0031, `12-modules-and-imports.md`).  The descriptive statistics
  (`stats.mean`, `stats.var_samp`, `stats.median`, `stats.corr`, and
  the rest) are definitions over `fold`, and the order statistics over
  `map_ranked`, in the bundled `stats` module
  (`09-typing-reference.md` section 5.4).  Each returns a single value.
  A literal is a single value.

So a bag is always collapsed deliberately, by reduction
(`bag.max b.readings > 30.0`, or `fold `>>` (|v| v) b.readings` written
out) and never by accident.  A possibly missing value *propagates
honestly and is discharged deliberately*: carry the `?` as far as it
goes and write `??` only where the default is a true statement about
the domain (**discharge late**, ADR 0039 decision 4).  The fleet
example's `reading_rate` is the worked case: the rate is honestly
absent on each machine's first reading, and the serving layer renders
the absence.  Values are **total** (always known) by default; an
**optional** value, one that may be missing, is written with a `?` on
its type (ADR 0010).

### Failed values: `!`, `!!`, and `invalid` (ADR 0056)

A second marker, `!`, says a value **may have failed**: the operation
that computed it was undefined on its data.  It is independent of `?`:

| Type | States |
|---|---|
| `T` | a value |
| `T?` | a value or absent |
| `T!` | a value or failed |
| `T?!` | a value, absent, or failed |

The rules mirror the missing axis, one for one:

- **Failure lifts, and wins.**  Every operator lifts over `!` as it does
  over `?`.  The result is failed when any operand failed, otherwise
  absent when any operand is absent.
- **`!!` is the only exit**: `e !! d` is `e`'s value unless `e` failed,
  and `d` then.  It types as `??` does, the default having `e`'s scalar
  type, dimension included, and the result keeps a `!` only if `d` has
  one.  `??` leaves a failure failed and `!!` leaves an absence absent,
  so `(x ?? 0) !! 0` and `(x !! 0) ?? 0` agree.  The two are unranked
  against each other, so the parentheses are required.
- **A failure never passes a decision.**  The condition of an `if`, the
  value of a fold or scan, an order key, and a lookup key must be free
  of `!`, as they must be total.
- **A failure is never a column.**  No store, registry, or view column
  has a `!` type, and no stage of a pipeline yields one: every `!` is
  discharged inside the expression that produced it, with `!!` or by
  routing the row away (`if e is invalid then () else r`).  A declared
  type (a field, a const ascription) takes no `!`, and a const expression
  has none.

What produces a `!` is the exact cast, `cast[int!, exact] x`, the literal
`invalid "reason"`, and the two operations the data can make undefined (ADR 0056,
Decisions 6 and 7): `a / b` unless `b` is known non-zero, and `a ^ b` with
a `real` exponent unless `a` is known non-negative and, when `b` is not a
non-negative literal, non-zero (a negative integer exponent on a
dimensioned base needs a non-zero base).  The checker tracks the two
facts conservatively.  A literal has its value's; a unit and a count `#b`
(a fiber is never empty) are positive; `cast[real]` and an `int` read as
`real` by `/` keep them; a square
`e * e` and a product, sum, quotient, or power of non-negatives are
non-negative; a `+` fold of non-negatives is non-negative and of
positives positive, since a bag is never empty; an `if` keeps what both
branches share.  Non-zero does not survive `*` or `^`, because a product
of two small values rounds to zero, except for values that are exactly
one: a unit is, and so is a product, quotient, or integer power of ones,
so `9.8 * meter / second^2` is plain.  An expression built only from
literals, consts, units, and operators on them has the facts of the value
it folds to, computed as the evaluator computes it, so
`x / (60.0 * si.minute)` is plain (ADR 0077 decision 3); a closed
expression that folds to a value cannot fail, and one that folds to a
failure, `x / (2.0 - 2.0)`, is an error (below).  A comparison in
an `if` condition gives its branch facts on a path (below).  Anything
else has no fact.  The rules are proved in
`formal/Mensura/Expr/Sign.lean`.

**Undefined and unrepresentable** (ADR 0060).  An undefined result has
no correct answer, and is the `!` above.  An unrepresentable result has
one that its type cannot hold: an `int` or `real` overflow, a rounded
cast outside the `int` range, an `instant` translated off its grid or
its range.  Marking those would put `!` on all arithmetic, so the type
stays plain, and a program that wants to handle them writes `try`:

```mensura
try (r.pulses * r.scale) !! 0
```

`try e` has `e`'s type with `!` joined (`T!`, or `T?!` from a `T?`); an
unrepresentable result anywhere in the evaluation of `e`, the functions
it calls included, makes it the failed value, handled with `!!` or
`is invalid` like any other.  It takes one value, as a function does, so
its scope is a term or a parenthesized expression.  An unrepresentable
result absorbs through every operation until a `try`, `??` and `!!`
included, and a `try` also catches one carried into `e` from an earlier
stage of the same view.  Outside any `try` it reaches the output, which
is then dropped and reported rather than stopping the run
(`docs/toolkit/06-serving.md`, `docs/toolkit/08-batch-io.md`).  A `+`
fold over `int` accumulates exactly and checks only its result, so
whether a sum is unrepresentable does not depend on the order of its
values.

`missing` and `invalid "reason"` are **literals**: the absent value and
the failed one.  With the first a failure discharges into an absence,
`cast[int!, exact] r.x !! missing`.  With the second a program declares
its own failures, which is how a domain rule rejects a value, and says
which rule (ADR 0079):

```mensura
if r.age >= 0 then r.age else invalid "an age is never negative"
```

The reason is required and is a string literal, fixed at compile time;
a bare `invalid` used as a value is an error asking for one.  `missing`
takes none: an absent value states that nothing was recorded, not that
a rule was broken.  Every built-in failure has a reason of its own too
("real division by zero").  A reason is compile-time only: a failed
value at run time carries none.

Neither literal has a scalar type of its own.  It takes one as the
default of `??` or `!!` (from the left operand) or from the other branch
of an `if`, and is an error anywhere else.  A discharge whose default is
the state it discharges (`x ?? missing`, `x !! invalid "msg"`) is
rejected, since it does nothing.

**Folding decides.**  Folding extends to booleans (ADR 0079): a
comparison whose operands both fold, and `not`, `and`, and `or` over
operands that all fold, fold to `true` or `false`; a connective needs
every operand, since it is strict.  An `if` whose condition folds has
the type of the branch it takes, so `if 1 > 0 then a / b else 0.0` is
typed as `a / b` is.  The branch not taken is still checked, but nothing
in it is reached.  A value that folding decides is invalid is a compile
error whose message is the reason:

- Written directly in a view, it is reported at the condition that
  selects the `invalid` or at the failing operation (`1.0 / 0`).
- Reached through a call, the body is typed with the arguments' values
  (`12-modules-and-imports.md`), and the error is reported at the
  argument whose value decides it, phrased for the function called:
  ``stats.quantile 90.0 b.x`` is "`stats.quantile` is always invalid
  here: `p` is a fraction in [0, 1] ...", at `90.0`.  Where no single
  argument decides it, the error is at the call.

So a function with a domain rule on a parameter states it once, and a
call whose literal satisfies it pays nothing: `stats.quantile 0.9 b.x`
is a plain `real`, while a computed `p` gives `real!`.

A discharge with **nothing to remove** is rejected too (ADR 0077
decision 6): a `!!` on a value with no `!` ("`!!` has nothing to remove:
this value cannot be invalid") and a `??` on a value with no `?`, a value
a guard or a narrowing has made total included.  The rule is not checked
inside a function body, a const function or a bundled module's binding,
since the body is typed at each call and a discharge one call needs may
be dead at another; a lambda written in a view is checked.

Typing a literal from a record field's annotation,
`(.rate : real? = missing)`, waits for field annotations to be checked.

### Missing and invalid values, and the row

`is missing` tests whether a value is **missing**, and `is invalid`
whether it **failed**.  They apply to values only, lifted results
included (`(r.a + r.b) is missing`), and always return a *total* boolean.
Each asks about one state: a failed value is not missing and a missing
one is not invalid, so a value that is neither is an ordinary value, and
"present" is written `not (x is missing)`.

A test **narrows** the branch it guards
(`docs/decisions/0059-narrowing.md`).  When the tested expression is a
path (a name or a field path at any depth), the branch where the test is
false sees the path without the tested marker: in
`if r.previous is missing then a else b`, `b` sees `r.previous : real`.
`not` swaps the branches, `a and b` narrows the `then` branch by the facts
of both sides, and `a or b` the `else` branch; `a or b` gives its `then`
branch, and `a and b` its `else` branch, the facts both sides share.
`and` and `or` are strict, so `b` is typed without `a`'s facts: in
`r.n > 0 and r.x / r.n > 1.0` the division is still `real!`, and the guard
is written as an enclosing `if`.  A computed expression is not narrowed;
a block names it, `{ let d = r.a - r.b; if d > 0.0 then x / d else 0.0 }`.
A `flat_map` body that forwards `r` from a narrowed branch outputs the
narrowed columns as total.  The discharges for a default are `??` and
`!!`, above.

A **comparison** gives its branch sign facts on a path
(`docs/decisions/0077-guards-discharge-failure.md`), so a guard that
rules a failure out discharges it:
`if r.sd > 0.0 then (r.x - r.mean) / r.sd else 0.0` is a plain `real`.
For a path `p` and an expression `e` with the facts above:

| `c` | `p` where `c` is true |
|---|---|
| `p > e`, `e` non-negative | positive |
| `p >= e`, `e` non-negative | non-negative; positive if `e` is |
| `p < e`, `e` a constant `<= 0` | non-zero |
| `p <= e`, `e` a constant `< 0` | non-zero |
| `p == e`, `int` | `e`'s facts |
| `p != e`, `int` | non-zero if `e` is the constant `0` |

A row reads with the operands in either order (`0.0 < p` is `p > 0.0`).
Where a comparison is false its converse holds, the orderings being
total on present values, so the `else` of `if p <= 0.0` sees `p`
positive and the `else` of `if p == 0` sees it non-zero.  Orderings apply
to `int`, `real`, and quantities (against a dimensioned zero,
`0.0 * si.meter`), equality to `int` only.  A path's facts accumulate
(`p != 0 and p >= 0` makes an `int` positive) and join those it already
has.  The facts unlock `/`, `^`, `math.sqrt`, `math.ln`, `math.div`, and
`math.mod` as the facts of an expression do.  A fact lives in its branch:
a binding made before the guard keeps the type it was given, and no
column carries a sign fact.

A **defaulted condition** gives the facts of its sure branch:
`(c) ?? false` is true only where `c` is present and true, so its `then`
branch sees every path `c` tests (under operators that lift) present and
has the facts of `c`; its `else` branch gets nothing.  `(c) ?? true` is the
mirror for the `else` branch, and `(c) !! false` and `(c) !! true` the same
for a failure.  So
`if (r.sd > 0.0) ?? false then (r.x - r.mean) / r.sd else 0.0` is plain
where `r.sd` is a `real?`.  The checker's facts are proved sound in
`formal/Mensura/Expr/Guard.lean`.

A *row* (an entity) being absent is a different thing: it is the key
having no rows at all (`card 0`), "not sampled."  A value-scoped
expression never observes this, because it only ever runs where a row
exists, so **testing a row for absence is not allowed** at the expression
level for now.  The intended future form is a row-cardinality operator,
`#row == 0` for "not sampled," reserved but not specified here.

## The context model

A site is a pair: the **context** of names it puts in scope, and the
**result type** it requires.  The expression grammar is the same across
sites; only this pair changes.

- The **context** is a set of named values.  An authorization predicate
  exposes `principal` and `row` (see
  `docs/decisions/0005-identity-and-authorization.md`); an `@auto`
  expression exposes the ambient values it is allowed to read; a
  pipeline operation exposes the columns of the table it runs over,
  through the lambda it is given.  A bare name resolves against this
  context, and member access (`principal.kind`, `r.machine`) is typed
  against the named value's type.  Names that classify values (units,
  shapes, enums) are PascalCase by convention; the value-level names in
  a context (columns, principals, parameters) are snake_case, per
  `05-naming-and-casing.md`.
- The **result type** is what the site checks the expression against: a
  boolean for a predicate (`when:`, `where:`, a `split` predicate), a
  value for `@auto` or a derived column, and so on.  The aggregates form
  a distinct family: they are well-typed only where an aggregate result
  is expected, and a later document fixes which builtins each context
  admits.

Which builtins (`now`, `env`, `lookup`, `prev`, the aggregates) are in
scope is therefore a property of the context, not of the grammar.  The
grammar knows only names, application, member access, and the operators
above.

## Enumerated values

An enumerated type is declared once, by name, and referenced by that
name, rather than written inline at each use:

```
enum Status {
  "active"
  "inactive"
  "in-progress"
}
```

`Status` is a type, so it is PascalCase, and its variants are string
literals, so they may hold values that are not valid identifiers
(`"in-progress"`, spaces, accents) and map directly onto the categorical
representation the storage layer uses.  In an expression an enumerated
value is compared as a string, `r.status == "active"`, and the checker
validates the literal against the type's variant set, so `== "activ"` is
a compile error.  The declaration form is grammar-level and is specified
in `04-grammar.md`; it replaces the earlier inline `enum(...)` type.

An enum is equatable, key-eligible, and enumerable, but not orderable:
its variants are categories with no order between them.  An ordinal
category (a Likert scale, a severity, an education level) is declared
`ordered`, and its order is the declaration order, the first variant
least (ADR 0055):

```
enum Severity ordered { "low" "medium" "high" }
```

An ordered enum is orderable: `< <= > >=`, `` `<<` ``/`` `>>` ``,
`bag.min`/`bag.max`, `desc`, a `scan` order key, and `last` all apply.
Both operands are the same enum type, and a string literal operand is
checked against the variants as under `==`, so `r.severity >= "medium"`
typechecks and `>= "meduim"` does not.  The order is never the text's:
as strings `"high" < "low" < "medium"`, but here `"low" < "medium" <
"high"`, and the runtime compares by declaration position everywhere it
orders.  Comparing an unordered enum with `<` (or reducing it with
`bag.max`) is an error whose message suggests adding `ordered`.

An ordered enum has no arithmetic, no `sum`, and no conversion to `int`:
a distance between levels is not meaningful on an ordinal scale, and a
program that wants a numeric score writes the mapping out with `if`.
Because the order is part of the type, reordering the variants of an
ordered enum, or adding or removing the marker, is a change to every
store that uses it, and the schema guard refuses it like any other store
edit (`docs/toolkit/06-serving.md`).

## Worked examples

An authorization predicate (boolean result, context exposes `principal`):

```
principal.kind == "device" and "temperature-sensor" in principal.roles
```

A derived value over a single row (the key-first lambda ignores the key and
binds the value row; `mass` and `height` are single-valued columns):

```
|_, r| r.mass / r.height ^ 2.0
```

A predicate that reduces a bag before comparing (a bag lambda; `b.readings`
is the bag of readings across the key, so a scalar comparison on it would be
a type error and `max` collapses it first):

```
|_, b| bag.max b.readings > 30.0
```

A membership test over such a bag:

```
|_, b| "staff" in b.roles
```

A `flat_map` body that filters, keeping only the rows that need attention (the
empty collection `()` drops a row, the value row `r` keeps it; ADR 0015):

```
|_, r| if r.status == "degraded" then r else ()
```

## Forward references and open questions

- **Consolidated rules.**  The expression rules above are collected, with the
  pipeline and completeness rules, in `09-typing-reference.md` (the M0 freeze).
- **Measured SI values.**  Settled by `11-physical-units.md` (ADR 0026):
  units are ordinary dimensioned constants combined with the explicit
  operators (`9.8 * meter / second^2`), so there is no juxtaposition
  attachment, no `SI(...)` constructor, and no unit grammar beyond the
  operators above.  Dimensional checking and automatic conversion are
  specified there.  The once-reserved `NxE` measured literal is deferred
  with the precision library (ADR 0026, Decision 9).
- **The pipeline level.**  The `|>` pipe, the operation catalogue
  (`promote`, `flat_map`, `map_bags`, the joins, `split`, `union`) and their
  split-safety obligations are the same sublanguage applied at table type,
  catalogued in the pipeline document.  Filtering is not a primitive: it is
  `flat_map |k, r| if c then r else ()` (ADR 0015).  `|>` appears in the precedence table here because it is one
  language, but its consumers live there.
- **The builtin catalogue per context.**  Exactly which ambient names each
  site admits (`now`, `env`, `lookup`, `prev`, `next`, ...) is fixed per site
  as those sites are specified, not by this document.  What is settled is the
  **initial environment**, which ADR 0031 Decision 8 made small: the seven
  intrinsic base units (`second`, `meter`, `kilogram`, `ampere`, `kelvin`,
  `mole`, `candela`), the reduction primitives `fold` and `map`, `cast`,
  and the pipeline operations.  Nothing else, and in particular no aggregate
  vocabulary: those are const bindings in the `bag` module and must be
  imported, so ADR 0027 Decision 4's "nothing else is in scope that you did
  not import" holds without exception.  Top-level `let` bindings and imported
  module members join the context the same way
  (`11-physical-units.md`, `12-modules-and-imports.md`).  `cast`
  (ADR 0053) is the one word-builtin that is neither a primitive nor a
  pipeline operation.
- **ADR follow-up.**  The authorization examples in
  `docs/decisions/0005-identity-and-authorization.md`, written today as
  `lookup(principal)` and `@auto(auth.id)`, are still to be re-spelled to
  juxtaposition (`lookup principal`, `@auto (auth.id)`).  (The expression
  productions and the named `enum` declaration now live in `04-grammar.md`.)
