# 0079: `invalid` carries a reason; a surely invalid call is an error

## Status

Accepted.  The boolean folding and the reasoned `invalid` of "Formal
backing" are proved in `formal/Mensura/Expr/BoolFold.lean`.  Amends
`0056-failure-marker.md` decision 9: the `invalid`
literal carries a required reason, `invalid "msg"`.  Builds on
`0075-module-scope-and-exports.md` (private module helpers, call errors
reported at the argument) and `0077-guards-discharge-failure.md` (the
folding of closed expressions, decision 3); this ADR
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

### 1.  `invalid "msg"`: the reason is required

In value position, `invalid` is followed by a string literal, its
**reason**:

```mensura
if r.age >= 0 then r.age else invalid "an age is never negative"
```

A bare `invalid` used as a value is a compile error that asks for a
reason.  The reason is a string literal only: no expression, no const,
no interpolation, so the message is fixed at compile time and can be
shown as written.  `invalid "msg"` types as `invalid` did (ADR 0056
decision 9) and evaluates to the failed value.

In the state test, `x is invalid`, no string follows.  The position
decides which form is meant, so the grammar stays LL(1) with no special
case.  The discharge ADR 0056 rejects as doing nothing, `x !! invalid
"msg"`, stays rejected.

### 2.  Built-in failures carry built-in reasons

Division by zero, a failed cast, a statistic over too few values, and
every other failure the language or a bundled module produces carry a
reason of their own.  So every invalid value has an explanation: none
is "cause unknown", now at compile time and later in run-time
diagnostics.

`missing` takes no reason.  An absent value is not an error: it states
that nothing was recorded, and needs no explanation for that to be
true.  An invalid value states that a computation broke a rule, and
the rule is the explanation.

### 3.  Folding decides booleans

ADR 0077 decision 3 folds an expression built from literals, top-level
consts, units, and operators on them.  This decision adds the boolean
operators to that set: a comparison whose operands both fold, and
`and`, `or`, `not` over operands that fold, fold to `true` or `false`.
A connective folds only when every operand does; a known side does not
decide an unknown one.  The assumption is ADR 0077's: the value the
checker folds is the value evaluation computes, so a comparison of
folded values (which does not round) has the result evaluation has.

### 4.  An `if` whose condition folds takes its branch

Where the condition of an `if` folds, the `if` has the type of the
branch it takes.  If that branch has a `!` and the other does not, the
result is plain.  The branch not taken is still checked; only its
markers do not reach the result.  Where the condition does not fold,
the `if` is typed as today.

This is what makes a domain rule free on the calls that satisfy it.

### 5.  A surely invalid call is a compile error

Every call is checked by substituting its arguments into the body (ADR
0030 decision 4).  If, at a call, folding decides that the value is
invalid, the call is a compile error whose message is the reason,
written or built-in.  It is reported where ADR 0075 decision 6 reports
a call error: at the argument whose value decided it, phrased for the
function the user called, never inside the body or naming a private
helper.  When no single argument decided it, the error is at the call.
An expression written directly in a view, not reached through a call,
is reported at the condition or the failing operation.

A top-level const that folds to an invalid value is the const failure
ADR 0056 decision 5 already rejects, now with the reason as its
message.  So the outcomes at a call are three:

| Folding of the deciding condition | Result |
|---|---|
| selects the value branch | the value branch's type, plain if it is |
| selects an invalid value | compile error, the reason, at the argument |
| does not fold | `T!`, as today |

### 6.  Reasons are compile-time only, for now

A failed value at run time carries no reason.  ADR 0056 decision 1 (a
failure carries no payload) and its alternative 4 stand for values: the
reason belongs to the source text, and the checker reads it there.
Carrying reasons into run-time diagnostics or storage is a separate
decision (see "Future work"); decision 2 ensures that, when it comes,
every failure has one.

### 7.  The worked example: `stats.quantile`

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
alternative 6) needs no primitive: it is a two-line function.

## Formal backing

Decision 3 extends a premise ADR 0077 already makes, and decision 5
needs that `invalid "msg"` is an ordinary failure.  One small statement
covers both:

> **Boolean folding.**  For the boolean operators (comparisons, `and`,
> `or`, `not`), if every operand folds to the value it evaluates to,
> the expression folds to the value it evaluates to.  `invalid "msg"`
> evaluates to the failed value, whatever its reason.

With ADR 0059's `narrowIf_eq` (the branch taken is the branch typed),
decision 4 follows.  No table rule or qualifier changes.

## Consequences

- A function with a domain rule on a parameter states it once, with
  its message, and every literal misuse is a compile error at the
  user's argument.  Calls that satisfy it pay nothing.
- `stats.quantile` rejects `90.0` and no longer clamps a computed `p`.
- Every failure has a reason, so a program that surely fails is
  rejected with an explanation, never with a bare "invalid".
- Every bare `invalid` used as a value in the bundled modules, the
  corpus, `docs/examples`, and the book gains a reason at
  implementation.  A one-time cleanup: nothing is in production.

## Alternatives considered

1. **`fail "msg"`.**  Suggests aborting the run, while the result is an
   ordinary `T!` per row.
2. **`error "msg"` or `reject "msg"`.**  The same objection as `fail`.
3. **`undefined "msg"`.**  A second name for the state `invalid`
   already names, in `T!` and `is invalid`.
4. **`invalid because "msg"`.**  Wordy, for something every failing
   library function writes.
5. **An optional reason.**  Keeps a parse edge case (`invalid` then a
   string argument) and splits failures into reasoned and plain, with
   only the first reported when folding reaches it.
6. **A built-in `ensure c "msg" e`.**  Pure sugar over this decision,
   and writable as a library helper (`fraction` is one).
7. **A `require c else "msg"` or `assert c else "msg"` statement.**
   Statement-only: it does not compose as an expression, so it cannot
   sit in a branch or a helper.  `assert` also stays reserved, with no
   accepted use (ADR 0063).
8. **An infix `e ensuring c else "msg"`.**  A new precedence level for
   no added power.
9. **A special case keyed on `stats.quantile`.**  A one-off hook that
   serves no other function.
10. **A dedicated `[0, 1]` range fact and a primitive to check it.**
    Hard-wired to one range, and less general than folding the rule the
    author wrote.

## Future work

- Carrying a reason to run time: a run-time diagnostic, or a stored
  explanation of why a row was routed away.
- Folding a connective from one known side, `false and e`, where `e` is
  total and free of `!`.
