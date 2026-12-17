# 0079: `invalid` may carry a reason; a surely invalid call is an error

## Status

Proposed.  Amends `0056-failure-marker.md` decision 9: the `invalid`
literal may carry a reason, `invalid "msg"`.  Builds on
`0075-module-scope-and-exports.md` (private module helpers, call errors
reported at the argument) and `0077-guards-discharge-failure.md` (the
folding of closed expressions, decision 3), both Proposed; this ADR
extends that folding to booleans and qualifies its "no new error comes
from folding".  Relies on `0030-const-functions.md` decision 4 (each
call checked by substitution).  Implementation touches
`docs/language/04-grammar.md`, `06-expressions.md`,
`09-typing-reference.md`, the `stats` module, and the book's statistics
page.  One small `formal/` statement (see "Formal backing").  Issue
#193.

## Context

`stats.quantile 90.0 b.x` is accepted and returns the maximum.  Writing
a percentile where a fraction is expected is a common habit from other
tools, and the result is a plausible number with no warning.  The
clamping was never written as code: it falls out of `map_ranked`, where
a rank past the end selects the largest value.

Issue #193 asks for two things.  A literal `p` outside `[0, 1]` should
be a compile error that names the range.  A computed `p` outside it
should make the result invalid, as other undefined results are (ADR
0056 decision 8), not clamp.

The second needs nothing new: `if p >= 0.0 and p <= 1.0 then ... else
invalid`.  The first needs two pieces the language lacks.  The checker
must see that, at this call, the `else` branch is the one taken, and it
must have something to say beyond "invalid".  A module author knows the
rule and its usual violation; the checker does not.  Both pieces are
general: any function with a domain rule on a parameter has the same
need, and a library hook for one function would not serve the next.

## Decision

### 1.  `invalid "msg"`: a reason, fixed at compile time

`invalid` may be followed by a string literal, its **reason**:

```mensura
if r.age >= 0 then r.age else invalid "an age is never negative"
```

The reason is a string literal only: no expression, no const, no
interpolation.  The message is then fixed at compile time and can be
shown as written.  A reasoned `invalid` types exactly as a plain one
(ADR 0056 decision 9), and evaluates to the same failed value.  Plain
`invalid` stays.  The discharges ADR 0056 rejects as doing nothing,
`x !! invalid`, stay rejected with a reason.

Today `invalid` followed by a string is an error, so the form takes no
accepted program away, and the parser decides it with one token of
lookahead.  To pass a plain `invalid` and then a text as two arguments,
the first is parenthesized, `(invalid)`.

### 2.  Folding decides booleans

ADR 0077 decision 3 folds an expression built from literals, top-level
consts, units, and operators on them.  This decision adds the boolean
operators to that set: a comparison whose operands both fold, and
`and`, `or`, `not` over operands that fold, fold to `true` or `false`.
A connective folds only when every operand does; a known side does not
decide an unknown one.  The assumption is ADR 0077's: the value the
checker folds is the value evaluation computes, so a comparison of
folded values (which does not round) has the result evaluation has.

### 3.  An `if` whose condition folds takes its branch

Where the condition of an `if` folds, the `if` has the type of the
branch it takes.  If that branch has a `!` and the other does not, the
result is plain.  The branch not taken is still checked; only its
markers do not reach the result.  Where the condition does not fold,
the `if` is typed as today.

This is what makes a domain rule free on the calls that satisfy it.

### 4.  A call that is surely invalid with a reason is a compile error

Every call is checked by substituting its arguments into the body (ADR
0030 decision 4).  If, at a call, folding decides that the value is a
reasoned `invalid`, the call is a compile error whose message is the
reason.  It is reported where ADR 0075 decision 6 reports a call error:
at the argument whose value decided it, phrased for the function the
user called, never inside the body or naming a private helper.  When no
single argument decided it, the error is at the call.  An expression
written directly in a view, not reached through a call, is reported at
the condition.

A plain `invalid` that folding reaches stays a `T!` value: the author
gave no rule to report, and a failure that is a value (ADR 0056) is not
promoted to an error behind the author's back.  A top-level const that
folds to a reasoned `invalid` is the const failure ADR 0056 decision 5
already rejects, now with the reason as its message.

So the outcomes at a call are three:

| Folding of the deciding condition | Result |
|---|---|
| selects the value branch | the value branch's type, plain if it is |
| selects a reasoned `invalid` | compile error, the reason, at the argument |
| does not fold | `T!`, as today |

### 5.  Reasons are compile-time only

A failed value at run time carries no reason.  ADR 0056 decision 1 (a
failure carries no payload) and its alternative 4 stand for values: the
reason belongs to the source text of the literal, and the checker reads
it there.  Carrying a reason into run-time diagnostics or storage is a
separate decision (see "Future work").

### 6.  The worked example: `stats.quantile`

The `stats` module gains a private helper (ADR 0075 decision 3), and
both quantiles wrap their unchanged bodies in it:

```mensura
let fraction { |p| |v|
  if p >= 0.0 and p <= 1.0 then v
  else invalid "`p` is a fraction in [0, 1]; for the 90th percentile write 0.9"
}

export let quantile { ...; |p| |xs| fraction p (...) }
```

`quantile_w` is wrapped likewise, and its existing data-dependent
`else invalid` gains the reason "the weights must be non-negative, with
a positive total".  The results:

| Call | Result |
|---|---|
| `stats.quantile 0.9 b.x` | `real`, plain |
| `stats.quantile 90.0 b.x` | compile error at `90.0`, with the reason |
| `stats.quantile r.p b.x`, a computed `p` | `real!`; invalid where `p` is outside `[0, 1]` |
| `stats.quantile_w 0.9 (\|r\| r.x) (\|r\| r.count) b` | `real!`, from the weights rule |

The clamping goes, with the sentence documenting it in the module
source and the book, and the runtime tests that pin it.  `fraction`
also shows that a checked precondition (the built-in `ensure` of
alternative 2) needs no primitive: it is a two-line function.

## Formal backing

Decision 2 extends a premise ADR 0077 already makes, and decision 4
needs that a reasoned `invalid` is an ordinary failure.  One small
statement covers both:

> **Boolean folding.**  For the boolean operators (comparisons, `and`,
> `or`, `not`), if every operand folds to the value it evaluates to,
> the expression folds to the value it evaluates to.  A reasoned
> `invalid` evaluates to the failed value, as `invalid` does.

With ADR 0059's `narrowIf_eq` (the branch taken is the branch typed),
decision 3 follows.  No table rule or qualifier changes.

## Consequences

- A function with a domain rule on a parameter states it once, with
  its message, and every literal misuse is a compile error at the
  user's argument.  Calls that satisfy it pay nothing.
- `stats.quantile` rejects `90.0` and no longer clamps a computed `p`.
- One new error can come from folding, and only where an author wrote
  a reason.  Folding failures elsewhere stay silent, as ADR 0077
  decision 3 says.

## Alternatives considered

1. **A `require c else "msg"` or `assert c else "msg"` statement.**
   Statement-only: it does not compose as an expression, so it cannot
   sit in a branch or a helper.  `assert` also stays reserved, with no
   accepted use (ADR 0063).
2. **A built-in `ensure c "msg" e`.**  Pure sugar over this decision,
   and writable as a library helper (`fraction` is one).
3. **An infix `e ensuring c else "msg"`.**  A new precedence level for
   no added power.
4. **A special case keyed on `stats.quantile`.**  A one-off hook that
   serves no other function.
5. **A dedicated `[0, 1]` range fact and a primitive to check it.**
   Hard-wired to one range, and less general than folding the rule the
   author wrote.

## Future work

- Carrying a reason to run time: a run-time diagnostic, or a stored
  explanation of why a row was routed away.
- Folding a connective from one known side, `false and e`, where `e` is
  total and free of `!`.
