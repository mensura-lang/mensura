# Diagnostics

The compiler's diagnostics are the feedback a person or an agent learns
the language from (`09-mcp.md`), so a diagnostic is worth the most when
it says how to fix the mistake and when one mistake does not hide the
others.  This document is the home of the error model (`ROADMAP.md`,
cross-cutting concerns).  It starts with one part of it: parse errors
that let checking continue.

## Parse errors that let checking continue

The parser stops at its first error: past a missing `}` or a stray
token there is no tree to check.  Resolve, by contrast, collects every
diagnostic of a program.  So a parse error hides every type error in
the file until it is fixed, and each round trip finds one more mistake.

One kind of parse error leaves the tree intact and is recovered from.

### Which errors are recovered

Only the operator meetings of
`docs/decisions/0040-partial-operator-precedence.md`: two operators
with no relative rank written next to each other without parentheses.
They are `and` with `or`, and a glue operator (`??`, `!!`, `<<`, `>>`,
`<:`, `:>`) with a comparison or `is`, with `and` or `or`, or with a
different glue operator.

A meeting is a well-formed expression with its grouping left open, so
the parser can record the error, pick a grouping, and go on.  Every
other parse error still stops the parse; it is reported after the
meetings found before it.

### The program is still rejected

A recovered meeting is an error like any other.  The program is never
accepted with one: `mensura check` fails, its JSON says `ok: false`,
`mensura run`, `ingest`, and `serve` refuse the program, the book's
check-gate fails the block, and the strict parser entry that the
runtime and the tests use returns the meeting as its error.  Only the
entries that report diagnostics (the command line, the facts layer
behind `describe` and the MCP server, the language server, `serve`'s
loader) parse past it, and each of them reports the meetings first,
then checking's diagnostics, and fails.

### The grouping used to keep checking

To build a tree the parser groups each meeting one way:

- `and` tighter than `or`: `a and b or c` as `(a and b) or c`;
- glue tighter than comparisons, `is`, and the logic words:
  `x ?? d > 1` as `(x ?? d) > 1`;
- two glue operators left to right: `a ?? b !! c` as `(a ?? b) !! c`,
  each run keeping its own associativity.

The grouping exists only so that the rest of the program can be
checked.  It is not a precedence: the language still has none between
these operators, nothing downstream can run or describe the program as
accepted, and no diagnostic about it is shown (below).

### The two readings

The message shows the two ways to parenthesize the expression at the
meeting, in the author's own text (one line, wrapped here):

```text
error: mixing `and` with `or` needs parentheses: write
  `(r.x > 1 and r.x < 5) or r.x == 0` or `r.x > 1 and (r.x < 5 or r.x == 0)`
```

For a chain of one logic word meeting the other, the readings group
at the meeting point: `(a and b and c) or d` and `a and b and (c or d)`;
for a glue chain meeting a comparison, `(r.y !! 0.0) > 1.0` and
`r.y !! (0.0 > 1.0)`.  Neither reading is preferred: they mean different
things, and choosing is the author's call.  In an expression with one
meeting, each reading parses.

The parser sees only tokens, so it records each reading as the byte
offsets where `(` and `)` go; one helper in `mensura-syntax` renders it
against the source, and every caller uses it.  The text between the
parentheses is the source's own slice, so spacing and spelling are the
author's; a line break inside it shows as one space.

### Suppression

Checking the chosen grouping could report errors the author never
wrote: `x ?? d > 1` grouped as `(x ?? d) > 1` is a type error when `x`
is a `bool?` and `d` an `int`, though the author may have meant
`x ?? (d > 1)`.  So each recovered meeting records the span of the
expression it is in, and a checking diagnostic whose span lies inside
it is dropped.  Diagnostics elsewhere in the same view, and in every
other view, are kept.  When a dropped error fails its stage, the
existing cascade rule (a failed stage fails its readers silently) keeps
the rest of the view quiet, so the view reports no more than the
meeting, as before recovery.
