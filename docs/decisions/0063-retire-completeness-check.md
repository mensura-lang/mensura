# 0063: Retire `completeness_check`

## Status

Accepted and implemented.  Issue #160.  Supersedes decision 1 of
`0017-completeness-establish-consume.md`; its `assume { complete }` and
the consumers stand.  Touches `07-pipelines.md`, `09-typing-reference.md`,
`10-views.md`, the other language docs that list the stage, the
checker, the lowering, the evaluator, and the book.

## Context

ADR 0017 gave completeness two establishing stages: `assume { complete }`,
a claim by fiat, and `completeness_check { assert <bool>; ... }`, meant to
witness the claim.  The witness never could.  Each `assert` is typed
against the key context, so it is a predicate over the keys that are
present; completeness is a fact about the keys that are *absent*, and no
predicate over present rows can show that none is missing.  The
cross-table form that could (`row_count open_offerings == 0`) was
deferred for want of cross-table aggregates.

So the stage established `Complete` exactly as `assume` does, while
reading like a proof.  The runtime treated it as an identity, so
`completeness_check { assert false }` checked, ran, and changed nothing.
A benchmark run (#160) found agents writing it as a data assertion and
trusting it.

Completeness now has real sources: a `registry` (ADR 0033), closedness
and the enumerated grid (ADR 0037, ADR 0038), and `assume` for the rest.

## Decision

### 1.  The stage is removed

`completeness_check` is no longer a pipeline operation.  A program that
names it gets the diagnostic of any unknown operation.  No message, doc,
or book page mentions it.

### 2.  `assume { complete }` is the only stated claim

Where no mechanism establishes completeness, the program says so with
`assume { complete }`, visibly and by fiat.  The diagnostics that ask for
completeness name `assume { complete }` and the mechanisms.

### 3.  A witness returns only as a checked one

If a witness form comes back, it is evaluated, and a false witness fails
the run; it needs cross-table aggregates and its own ADR.

## Consequences

- No construct establishes a fact it does not check, beyond `assume`,
  whose name says it.
- The `assert` statement keeps its grammar and has no accepted use: in a
  view body or a const block it is rejected as not yet supported.

## Alternatives considered

1. **Evaluate the asserts at runtime.**  Rejected: a true assert over the
   present keys still proves nothing about absent ones, so the stage
   would remain an `assume` dressed as a check.
2. **Reject it as not yet supported until a sound witness exists.**
   Rejected: there is no design for that witness, and keeping the name
   reserved keeps it in the documentation.
