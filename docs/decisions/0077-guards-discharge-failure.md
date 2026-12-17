# 0077: A guard that rules out a failure discharges it

## Status

Proposed.  Lifts ADR 0056's deferred alternative 5 (facts following
`if` conditions) and the sentence of its decision 8 that no fact
follows an `if`.  Extends the condition table of `0059-narrowing.md`
from presence to sign facts, and gives its `or` and `and` rows the
facts both sides share.  `formal/` gains one theorem (see "Formal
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
| `p > e`, `e` non-negative           | `p` is `pos`       | none          |
| `p >= e`, `e` non-negative          | `p` is `nn`; `pos` if `e` is | none |
| `p < e`, `e` a constant `<= 0`      | `p` is `nz`        | as `T(p >= e)`|
| `p <= e`, `e` a constant `< 0`      | `p` is `nz`        | as `T(p > e)` |
| `p == e`, `int`                     | `p` has `e`'s facts| `p` is `nz` if `e` is the constant `0` |
| `p != e`, `int`                     | as `F(p == e)`     | as `T(p == e)`|

The rows are read with the operands in either order (`0.0 < p` is
`p > 0.0`), and the `F` column of `<` and `<=` uses the converse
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
error comes from folding.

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

`(p > 0.0) ?? false` carries nothing, for the reason ADR 0059 gives for
presence: the policy a `??` encodes stays where the author wrote it.

### 5.  In scope and out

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

## Consequences

- The z-score above, and every `if x > 0` around a division, a root, or
  a fractional power, is plain without a `!!`.
- `!!` remains the discharge for a default and `is invalid` for a
  route; a guard is the discharge for a branch that cannot fail.
- No program changes type except to lose a `!`, which only widens what
  is accepted.  A `!!` that a guard makes unreachable still typechecks,
  as a `!!` on any value with no `!` does today.

## Formal backing

Decision 3 needs no theorem: the facts are those of a known value, as
for a literal, given that folding and evaluation compute the same
rounded value.  A comparison is exact (it does not round), so decisions
1 and 2 need one statement over an ordered field, and over `ℤ` for the
`int` rows, in the style of `formal/Mensura/Expr/Sign.lean`:

> **Guard soundness.**  Let conditions be the fragment of decisions
> 1 and 2 (comparisons of a path with a term, `not`, `and`, `or`), each
> term carrying the facts of ADR 0056 decision 7.  For every valuation
> of the paths under which each term's facts hold of its value, if a
> condition `c` evaluates to `true` then every fact in `T(c)` holds of
> its path's value, and if it evaluates to `false` every fact in `F(c)`
> does.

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

## Open questions

1. Whether `(p > e) ?? false` should carry its `T` facts after all, as
   a filter idiom, for presence and sign alike.
2. Whether a `!!` on a value with no `!` (now common inside a guard)
   should be rejected as discharging nothing.
3. Whether a `!!` with a literal default on a statistic deserves a
   warning, since it turns an undefined statistic into a number.
