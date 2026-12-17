# 0077: A guard that rules out a failure discharges it

## Status

Accepted.  Guard soundness is proved as `Cond.guard_sound` in
`formal/Mensura/Expr/Guard.lean`.  Lifts ADR 0056's deferred
alternative 5 (facts following `if` conditions) and the sentence of its
decision 8 that no fact follows an `if`, and generalizes its rejection
of `x !! invalid` to every `!!` or `??` with nothing to remove.  Extends
the condition table of `0059-narrowing.md` from presence to sign facts,
gives its `or` and `and` rows the facts both sides share, and reverses
its rule that `(c) ?? false` carries no facts (decision 2 and
alternative 1 there).  `formal/` gains one theorem (see "Formal
backing").  Issue #186.

## Context

ADR 0056 makes `a / b` plain only where the checker knows `b` is
non-zero, and `a ^ b`, `math.sqrt`, `math.ln`, and the other partial
operations plain only under the matching sign facts.  Those facts come
from the shape of an expression: a literal, a unit, a count `#b`, a
sum of non-negatives.  A test the program writes does not count:

```mensura
(.z = if r.sd > 0.0 then (r.x - r.mean) / r.sd else 0.0)
```

is `real!`, although the division runs only where `r.sd` is positive.
Programs answer with `!! 0.0` on the division, a default the data can
never reach, and readers learn to put literal defaults after anything
partial, including a statistic whose failure is real.

Two further gaps were reported with the issue:

- `x / si.hour` is plain, but `x / (60.0 * si.minute)` is `real!`: a
  top-level const has the facts of its folded value, while the same
  product written in a view goes through the `*` rule, and non-zero
  does not survive `*`.
- `#b` is non-zero inside the `map_bags` that computes it; stored as a
  column `n` and read in a later stage, `r.n` has no fact.

ADR 0059 established the mechanism this needs: values are immutable and
an `if` evaluates only the branch it takes, so a fact the condition
establishes holds throughout that branch.

## Decision

### 1.  A comparison carries sign facts on a path

A comparison between a **path** (ADR 0059 decision 1; a `let`-bound
name is one, ADR 0072) and another expression `e` carries facts about
the path's value, joined to the presence facts of ADR 0059.  Write
`pos` for non-zero and non-negative, `nn` for non-negative, and `nz` for
non-zero:

| `c`                                 | `T(c)`             | `F(c)`        |
|-------------------------------------|--------------------|---------------|
| `p > e`, `e` non-negative           | `p` is `pos`       | as `T(p <= e)`|
| `p >= e`, `e` non-negative          | `p` is `nn`; `pos` if `e` is | as `T(p < e)` |
| `p < e`, `e` a constant `<= 0`      | `p` is `nz`        | as `T(p >= e)`|
| `p <= e`, `e` a constant `< 0`      | `p` is `nz`        | as `T(p > e)` |
| `p == e`, `int`                     | `p` has `e`'s facts| `p` is `nz` if `e` is the constant `0` |
| `p != e`, `int`                     | as `F(p == e)`     | as `T(p == e)`|

The rows are read with the operands in either order (`0.0 < p` is
`p > 0.0`), and the `F` column of every ordering uses the converse
comparison, since the orderings are total on present values (a `real` is
always finite).  `e`'s facts are the ones decision 7 of ADR 0056 already
computes; a **constant** is a closed expression whose value the checker
knows (decision 3).  Orderings apply to `int`, `real`, and `D[real]`;
`==` and `!=` only to `int`, since a `real` has no equality.  A
dimensioned path is compared against a dimensioned zero, such as
`0.0 * si.meter`.

A path's facts accumulate: `p != 0 and p >= 0` makes an `int` path
positive, and a fact already known of the path (a name bound to `#b`)
is kept.

### 2.  Connectives, branches, and scope

`not`, `and`, `or`, and parentheses combine facts as in ADR 0059's
table, which this decision completes for both kinds of fact:
`T(a or b)` and `F(a and b)` are the facts common to both sides (one
side holds, so what both establish holds), where ADR 0059 had none.
So `r.sd < 0.0 or r.sd > 0.0` makes `r.sd` non-zero.

`and` and `or` stay strict (ADR 0039): `b` is typed without `a`'s facts.
This is required, not a convenience: both operands are evaluated and a
failure wins, so in `r.n > 0 and r.x / r.n > 1.0` the division fails on
the rows where the guard is false and the condition is not total.  The
guard is written as an enclosing `if`.

In `if c then a else b`, `a` is typed under `T(c)` and `b` under `F(c)`,
in every `if`: a value expression and the row-level `if` of a `flat_map`
body alike.  A fact lives in its branch and nowhere else:

- A binding made before the guard keeps the type it was given there;
  `let inv = 1.0 / r.sd;` stays `real!` under a later `if r.sd > 0.0`.
  A binding made inside the branch sees the fact.
- No fact reaches a table.  A column carries no sign facts (the table
  model of ADR 0056 decision 5 is unchanged), so a row forwarded from a
  guarded branch outputs its columns as before.
- A computed expression is not a path and gains nothing; name it with
  a block, `{ let d = r.a - r.b; if d > 0.0 then x / d else 0.0 }`.

### 3.  A closed expression has the facts of its value

An expression built only from literals, top-level consts, units, and
operators on them has the sign facts of the value it folds to, as a
top-level const already does.  So `60.0 * si.minute` is positive and
`x / (60.0 * si.minute)` is plain.  Folding uses the evaluator's own
rounding and source order (ADR 0060 decision 4), so the value the
checker sees is the value the row sees.  Where folding fails or does
not apply, the rules of ADR 0056 decision 7 are used as today; no new
error comes from folding.  ADR 0079 extends this folding to booleans
and qualifies the last clause: a closed expression that folds to a
failure, such as a literal division by zero, is now an error with the
failure's reason.

### 4.  Missing and failed operands

The condition of an `if` must be total and free of `!` (ADR 0039, ADR
0056 decision 5), so a comparison on a `real?` or `real!` path is not a
condition and carries nothing.  The path is narrowed first, and the
facts then hold of its present value:

```mensura
if r.sd is missing then missing
else if r.sd > 0.0 then (r.x - r.mean) / r.sd
else 0.0
```

or the comparison is defaulted (decision 5), where a missing `r.sd`
should take the `else` branch.

### 5.  A defaulted condition gives the facts of its sure branch

`(c) ?? false` is true only where `c` is present and true, and `c` is
present only where every path it tests is (ADR 0039: operators lift,
and `and` and `or` are strict).  So in its `T` branch every path `c`
tests is known present and `T(c)` holds; its `F` branch gets nothing,
since false comes from `c` false or from a missing operand.  The other
three forms are the same argument:

| `c'`              | `T(c')`                         | `F(c')`                         |
|-------------------|---------------------------------|---------------------------------|
| `(c) ?? false`    | `c`'s paths have no `?`; `T(c)` | none                            |
| `(c) ?? true`     | none                            | `c`'s paths have no `?`; `F(c)` |
| `(c) !! false`    | `c`'s paths have no `!`; `T(c)` | none                            |
| `(c) !! true`     | none                            | `c`'s paths have no `!`; `F(c)` |

So `if (r.sd > 0.0) ?? false then (r.x - r.mean) / r.sd else 0.0` is
plain where `r.sd` is `real?`.  ADR 0059 kept the policy of a `??` where
the author wrote it and offered the nested `is missing` branch instead;
the defaulted form keeps appearing in real programs, the nested one is
verbose, and the facts follow from the value alone.

### 6.  A discharge with nothing to remove is an error

A `!!` on a value with no `!`, or a `??` on a value with no `?`, is
rejected: "`!!` has nothing to remove: this value cannot be invalid",
and "`??` has nothing to remove: this value cannot be missing".  This
generalizes ADR 0056's rejection of `x !! invalid` and `x ?? missing`.
Once guards discharge, a `!!` left inside one tells a reader a failure
is possible where it is not; the error tells the writer to delete it.

The rule is not checked inside a function body (a const function or the
binding of a bundled module): the body is checked per call, and a
discharge one call needs is dead in another.

### 7.  In scope and out

| Case | Decision |
|---|---|
| A comparison guarding `/`, `^`, `math.sqrt`, `math.ln`, `math.div`, `math.mod` on a path | In scope: decisions 1 and 2 |
| A literal times a unit or const (`60.0 * si.minute`) | In scope: decision 3 |
| A count stored as a column and read later (`r.n`) | Out: no column fact.  The guard covers it, `if r.n > 0 then r.x / r.n else ...` |
| A statistic's own failure (`stats.std_samp`, `stats.corr`) | Out: see below |

A statistic fails on a condition that lives inside its body: a sample
of one, or a constant column for `corr`.  No comparison on the
statistic's argument names that condition, so `if #b >= 2 then
stats.std_samp b.x` stays `real!`.  The discharges already exist: bind
the statistic and route or narrow on `is invalid` (ADR 0059, ADR 0072),
or write `!! missing`, which keeps "undefined" distinct from a number.
Once narrowed, the statistic's value is a path, and a guard on it
discharges a division by it.

A literal default on a statistic (`stats.corr b.x b.y !! 0.0`) gets no
warning.  Mensura reports errors only, and warnings would be a design
of their own; the book teaches `!! missing` instead.

## Consequences

- The z-score above, and every `if x > 0` around a division, a root, or
  a fractional power, is plain without a `!!`.
- `!!` remains the discharge for a default and `is invalid` for a
  route; a guard is the discharge for a branch that cannot fail.
- No program changes type except to lose a `!` or a `?`.  A program
  with a `!!` or `??` that removes nothing, including one a guard has
  made unreachable, is now rejected and must delete it.

## Formal backing

Decision 3 needs no theorem: the facts are those of a known value, as
for a literal, given that folding and evaluation compute the same
rounded value.  A comparison is exact (it does not round), so decisions
1, 2, and 5 need one statement over an ordered field, and over `ℤ` for
the `int` rows, in the style of `formal/Mensura/Expr/Sign.lean`:

> **Guard soundness.**  Let conditions be the fragment of decisions
> 1, 2, and 5 (comparisons of a path with a term, `not`, `and`, `or`,
> and `(c) ?? b` and `(c) !! b` with `b` a boolean literal), each term
> carrying the facts of ADR 0056 decision 7.  For every valuation of
> the paths, possibly missing or failed, under which each present term's
> facts hold of its value, if a condition `c` evaluates to `true` then
> every fact in `T(c)` holds, and if it evaluates to `false` every fact
> in `F(c)` does; a presence or validity fact holds when the path's
> value is present or not failed.

With ADR 0059's `narrowIf_eq` (the branch taken is the branch typed),
this gives that a partial operation in the branch does not fail.

## Alternatives considered

1. **Keep `!!` as the only discharge** (ADR 0056 decision 8).  It asks
   for a default the data cannot reach and trains literal defaults
   after partial operations.
2. **Facts through `and` (short-circuit typing).**  Unsound under
   strict evaluation (decision 2).
3. **Sign facts on stored columns,** so `r.n` stays positive across
   stages.  A new axis in the table model, with a propagation rule and
   a proof for every stage; the guard covers the observed case.
4. **Preconditions on bundled functions,** so `#b >= 2` discharges
   `stats.std_samp`.  A contract language for one module; the
   existing discharges are adequate.
5. **Facts on any expression, not only paths.**  Needs expression
   equality to find the guarded subterm again; a block names it.
6. **Range facts (intervals) instead of two signs.**  More precise, but
   no failure of today's operations depends on more than a sign.
7. **Keep `(c) ?? false` fact-free** (ADR 0059).  Leaves the common
   form needing a nested `is missing` branch for no soundness gain.
8. **Accept a `!!` or `??` that removes nothing.**  It misleads the
   reader about what can fail.
9. **A warning for a literal default on a statistic.**  Mensura has
   no warnings; the book teaches `!! missing`.
