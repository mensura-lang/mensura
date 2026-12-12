# 0072: A `{ let ...; e }` block is an expression wherever `e` may stand

## Status

Accepted and implemented.  Revises the bracket rule of
`06-expressions.md` ("`{ }` is for blocks and declaration bodies, never
a value") and lifts alternative 3 of `0059-narrowing.md` (a value-level
`let`).  No grammar change.  No `formal/` obligation (see "Formal
backing").

Amendments from the implementation:

- The no-rebinding rule of decision 3 covers every name bound inside a
  lambda's reach, including the parameters and bindings of an enclosing
  lambda, not only the innermost one.  Following a name to its value is
  then safe across nested lambdas too.
- A binding's ascription names a scalar type or an enum; a dimensioned
  type is not accepted there yet.
- Each binding is evaluated once, when its block is entered.  A failure
  is a value, so a binding read only in a branch not taken still
  changes no result (decision 5).
- The single-fold recognition that lets `dense` fill a column from a
  combiner's identity reads the field as written: a fold bound by a
  `let` and then used as a field is not recognized as one.

## Context

A lambda body that needs one computed value in several places cannot
name it.  The syntax reference lists `{ let a = x; expression }` as an
ordinary expression, so programs write

```mensura
|> map_bags |_, b| {
     let n = #b;
     (.count = n, .mean = fold `+` (|x| x) b.celsius / cast[real] n)
   }
```

and are told that `map_bags`'s lambda must return a record, that a
block is not a single value, or (without the braces) that `let` is a
reserved operator.  In fact a block is refused in every runtime
expression, scalar ones included; only a top-level const evaluates one.
The recovery is to copy the shared subexpression into every field,
which the book's own record `parse` example also does.

The restriction is neither a parsing nor a typing necessity.  Blocks
were introduced for statement positions (view bodies, top-level
consts, `assume { ... }`), the expression page then called `{ }` "never
a value", and record literals are not values in the checker but forms
read by the stage that owns them, so a block around one was never
looked into.

## Decision

### 1.  A block stands wherever its result may

A block `{ let x1 = e1; ...; let xn = en; t }` is an expression,
admitted exactly where its final expression `t` (its **result**) is
admitted, with the value of `t`.  That covers value positions (a field,
an `if` branch, an operand, a mapper, a const function applied in a
view) and the positions where a stage reads a record: a `map_bags`
body, a `flat_map` row, collection, or `if` over rows, and a lookup's
key record.  Blocks nest, and a result may itself be a block.

An operation's block argument (`assume { complete }`) and a view body
keep their meaning: the position decides, as today.

```mensura
|> flat_map |_, r| {
     let gross = r.price * cast[real] r.quantity;
     if gross <= 0.0 then () else (.gross = gross, .net = gross - r.discount)
   }
```

### 2.  Record rules apply to the result, unchanged

Records do not become values.  Where a stage reads a record, it reads
the block's result, with the bindings in scope, and every record rule
applies to that result as written: no key column set by `map_bags` or
`flat_map`, at least one `map_bags` field, no mix of aggregates and
window values, the spread rules, the full labelled key record of a
lookup.  The analyses that read a lambda's text (which key fields it
reads, which key-record fields copy the key, whether a spread operand
is a path) follow a bound name to its value, so
`let s = k.sensor; (.sensor = s)` is aligned as `(.sensor = k.sensor)`
is.

### 3.  Bindings

Each statement before the result is `let name [: T] = e`.  Scope is
sequential and lexical: a binding sees the lambda's parameters, earlier
bindings, enclosing blocks, and top-level names, and is visible in the
result and in lambdas nested in it.  A binding may hold any value the
checker types, including a row, a unit-reference group, the fiber, and
the record a record `parse` returns.  It may not:

- rebind a name already bound in the same lambda (a parameter or an
  earlier binding);
- bind a function, which only a top-level `let` creates;
- bind a record literal or a collection, which only a stage reads;
- be a `let (a, b)` pattern, which only a view body has;
- go unread.

`assert` is not admitted in a value block.  A bound name is a path for
narrowing, so `let t = parse[real!] "{}" r.raw;` followed by
`if t is invalid then () else (.celsius = t)` types `.celsius` as
`real`.

### 4.  Every `let` is read

A `let` whose name is never read is an error in every block: value
blocks, top-level const blocks, and view bodies alike, with the message
"`x` is bound but never read; remove the `let` or use it".  An unused
binding is either a typo or dead work, and one rule for every block
keeps blocks uniform.

### 5.  Meaning

A block means its result with each binding substituted, as a const
function application already means its substituted body.  The
language is pure, so this fixes every value; the implementation may
evaluate each binding once, but a binding read only in an `if` branch
that is not taken affects nothing.

### 6.  New diagnostics

Besides decision 4: a `let` in an expression without braces asks for
a block (`{ let c = ...; result }`); a block must end in its result
expression; a rebound name, a bound function, a bound record, and a
bound pair are each named as such; and "must return a record" points
at the block's result.

The book's syntax reference, the `parse`, `flat_map`, and statistics
pages, and the language docs follow when this is implemented.

## Consequences

- The syntax reference becomes true as written, and a shared value is
  written once.
- Records gain no type; each stage that reads one looks one block
  deeper.
- ADR 0059's "no value-level `let`" ends: a computed value becomes
  narrowable by naming it.
- Unused `let`s, including in const blocks and view bodies, become
  errors.  No user programs exist, so no shim.

## Formal backing

None affected.  `formal/` models a stage's lambda as a function, not
as syntax, and a block denotes the same function as its substituted
form.  The checker's syntactic facts (key reads, carried key fields)
are computed through bindings, which is the substituted form, so the
existing reach soundness proofs cover them unchanged.

## Alternatives considered

1. **Fix the reference instead.**  Leaves the copy-the-subexpression
   workaround as the only way.
2. **Blocks only as a whole lambda body.**  A position rule with no
   reason; the same need arises in fields, branches, and mappers.
3. **First-class records.**  Larger than the problem: no observed
   program needs a record to travel, only a value named once.
4. **`where` or `let ... in`.**  A new production and a clash with the
   `in` operator, for what the block already gives.
5. **A braceless `let` in a lambda.**  Its `;` would swallow the next
   statement of the enclosing view body.
6. **Shadowing inside a lambda.**  Hurts reading, and `let k = ...`
   would make `.f = k.f` look like a copied key field.
7. **Unused bindings accepted.**  Hides typos and dead work.

## Open questions

1. **Block-local records.**  Whether `let p = (.a = ...)` then
   `(...p, .b = ...)` is worth admitting without making records values.
2. **`assert` in a value block.**  What a failed per-row assertion
   does is left until something needs it.
