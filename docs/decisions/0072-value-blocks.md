# 0072: A `{ let ...; e }` block is an expression wherever `e` may stand

## Status

Proposed.  Revises the bracket rule of `06-expressions.md` ("`{ }` is
for blocks and declaration bodies, never a value") and lifts
alternative 3 of `0059-narrowing.md` (a value-level `let`).  Builds on
`0007-single-expression-sublanguage.md`,
`0015-map-row-multiset-and-key-first-lambdas.md`,
`0023-completeness-consumed-by-the-reducer.md`, `0030-const-functions.md`
(decision 5, lowering by substitution), `0043-record-spread.md`,
`0048-reach-and-self-derived-lookups.md`,
`0051-lookup-keys-are-labelled-records.md`,
`0060-undefined-and-unrepresentable.md`, and
`0066-aligned-lookup-key-records.md`.

No grammar change: `block` is already a `primary`
(`docs/language/04-grammar.md`).  Would touch `expr_check` (typing a
block), the record-reading stages in `pipe_check` (`bags.rs`, `rows.rs`,
`join.rs`), `reach.rs` (key reads and carried fields through `let`
names), `lower.rs`, the runtime evaluator (`eval/scalar.rs`,
`eval/rows.rs`, `eval/bags.rs`, `eval/join.rs`, and the hoisting in
`eval/fold.rs`), one parser diagnostic, `06-expressions.md`,
`04-grammar.md`'s prose, `09-typing-reference.md`, and the book.  No
change to `formal/` (see "Formal backing").  On acceptance the index
rows of 0059 and 0030 name this ADR.

## Context

A lambda body that needs one computed value in several places has no way
to name it.  The book's own record `parse` example repeats the parse in
every field:

```mensura
view readings {
  sensors
  |> flat_map |_, r| (
       .value = (reading r.reading).value !! missing,
       .scale = (reading r.reading).scale !! missing,
       .bay = (reading r.reading).bay !! missing
     )
}
```

Writers of Mensura programs reach for the form the syntax reference
lists as an ordinary expression, `{ let a = x; expression }`:

```mensura
|> map_bags |k, b| {
     let n = #b;
     (.count = n, .mean = fold `+` (|x| x) b.celsius / cast[real] n)
   }
```

and get one of three errors, depending on where the block sits:

- "`map_bags`'s lambda must return a record", when the block is a
  `map_bags` body;
- "a `{ ... }` block is not a single value, so it cannot appear inside
  an expression", when it is a `flat_map` body, a lookup key, a field
  value, a fold mapper, or the body of a const function applied in a
  view;
- "`let` is a reserved operator, not a value", when the braces are left
  out (`|k, r| let c = r.celsius; (.f = c)`).

In observed runs this was common (hundreds of errors across well over a
hundred independent programs), and the recovery was always the same: the
shared subexpression copied into every field that needs it.  That is
the outcome a typed data language should least encourage, since the
copies drift.

### Why the restriction exists

It is not a typing reason and not a parsing one.  The parser already
reads a block anywhere a `primary` may stand, including a lambda body.
Three things combine:

1. **A documented rule.**  `06-expressions.md` gives `{ }` to "blocks
   and declaration bodies, never a value".  Blocks were introduced for
   statement positions: a view body (a sequence of table `let`s and a
   result pipeline), a top-level `let name { ... }` (ADR 0027,
   ADR 0030), and an operation's block argument (`assume { complete }`).
   ADR 0059 says it outright: "view expressions have no value-level
   `let`".  The rule was never a decision against value blocks; nothing
   needed them when it was written.
2. **The checker types single values only.**  `type_expr` handles a
   single value, a bag, a row, or a function.  A tuple, a record
   literal, and a block are refused there with the "not a single value"
   message.  Record literals and collections are not values in the
   checker: they are **stage forms**, read syntactically by the stage
   that owns them (`map_bags` in `bag_record_content`, `flat_map` in
   `row_collection` and `single_row_schema`, a lookup in `type_key`),
   each matching `ExprKind::Record` at the top of the lambda body.  A
   block wraps the record, so the match fails.  Only the const
   evaluator (`consts.rs`, `eval_block`) gives a block a meaning, and
   only at compile time.
3. **The runtime matches the same shapes.**  `eval/bags.rs`,
   `eval/rows.rs`, and `eval/join.rs` destructure the record literal at
   the top of the body, and the scalar evaluator has no block case.

So the gap is a missing case, made to look like a rule.  The reference
page is right about what a reader expects; the implementation is not.

## Decision

### 1.  A block is an expression, admitted wherever its tail is

A block

```
{ let x1 = e1; ...; let xn = en; t }
```

is an expression.  It is admitted at exactly the positions where its
final expression `t` (its **tail**) would be admitted, and its value is
`t`'s value with the bindings in scope.  That covers both kinds of
position:

- **Value positions**: a field value, an `if` branch, an operand, a
  fold or `map` mapper body, a `split` predicate, a const
  function's body when the function is applied in a view.  The tail is
  then a single value, typed as any other.
- **Stage-form positions**: a `map_bags` body (a record), a `flat_map`
  body (a record, a value row, a collection of rows, an `if` over rows,
  ADR 0015), and a lookup's key function (a key record, ADR 0051).
  The tail is then the record, collection, or `if` that the stage
  reads.

Blocks nest: a block's tail may itself be a block, an `if` branch inside
a `flat_map` body may be a block, and an item of a `flat_map` collection
may be a block.  Each is read through to its tail.

The grammar is unchanged, and the two other uses of `{ }` keep their
meaning, because the position decides, as it does today: an operation's
block argument (`assume { complete }`) is still the operation's block,
resolved by position and never typed as a value, and a view body is
still the statement block of tables (ADR 0042, ADR 0047).

Example, a `map_bags` body:

```mensura
view summary {
  readings
  |> demote seq
  |> assume { complete }
  |> map_bags |_, b| {
       let n = #b;
       let total = fold `+` (|x| x) b.celsius;
       (.count = n, .mean = total / cast[real] n)
     }
}
```

and a `flat_map` body whose tail is an `if` over rows:

```mensura
view priced {
  orders
  |> flat_map |_, r| {
       let gross = r.price * cast[real] r.quantity;
       if gross <= 0.0 then () else (.gross = gross, .net = gross - r.discount)
     }
}
```

### 2.  Records stay stage forms; the stage reads through the block

Records do not become first-class values.  A stage that reads a record
literal reads the block's tail in its place, with the block's bindings
in the typing context, and every record rule applies to that tail
unchanged: the key-column rule of `map_bags` and `flat_map`, `map_bags`'s
"at least one field" and its rule against mixing aggregates with
window values, the spread rules of ADR 0043, the key record of
ADR 0051 (every key field, labelled), and the field ascriptions.  The
checker learns no new record type; it learns to look one block deeper.

The consequence is that a `let` cannot bind a record literal or a
collection: `let p = (.a = 1, .b = 2)` is rejected (decision 7), since a
record literal is built only where a stage reads one.  A `let` may bind
anything the checker already types as a value, which includes the
record-typed values that exist today: the row `r` or key `k` of a stage,
a unit-reference group (`r.sensor`), the fiber `b`, and the record a
record `parse` returns (ADR 0057).  So the motivating example becomes

```mensura
|> flat_map |_, r| {
     let p = reading r.reading;
     (.value = p.value !! missing, .scale = p.scale !! missing,
      .bay = p.bay !! missing)
   }
```

with one parse per row.

### 3.  Bindings and scope

Each statement before the tail is `let name [: T] = e`.  Scope is
sequential and lexical: `e` sees the lambda's parameters, the
enclosing blocks' bindings, the earlier bindings of its own block, and
the program's top-level names (consts, functions, imported modules).
The bindings are visible in the tail and in every lambda nested in it,
such as a fold mapper.  They end at the block's closing brace.

A binding's type is its value's, and an ascription `: T` is checked as a
record field's ascription is.  A binding may not:

- rebind a name already bound in the same lambda, by a parameter or by
  an earlier `let` of this or an enclosing block (no shadowing inside a
  lambda: a reader never has to ask which `c` a field means, and the
  analyses of decision 5 never meet a shadowed key parameter);
- bind a function (`let f = |x| ...`): only a top-level `let` creates a
  function, the invariant that lets lowering inline every closure
  (ADR 0030, decision 5);
- bind a record literal or a collection (decision 2);
- be a pair pattern: `let (a, b)` destructures a `split`, which only a
  view body has (ADR 0047).

A binding may shadow a top-level name, as a lambda parameter may today.
An `assert` statement is not admitted in a value block (decision 7);
what an assertion means per row is its own question.

The same rules hold in a top-level const block, which is a value block
evaluated at compile time: one rule for every block that yields a value.
The const evaluator's lexical shadowing inside a block is withdrawn with
it (no programs depend on it).

### 4.  Meaning by substitution, evaluation by need

A block **means** its tail with each bound name replaced by its value,
capture-avoiding, exactly as lowering already beta-reduces a const
function (ADR 0030, decision 5).  The expression sublanguage is pure, so
this fixes the value of every block without an evaluation order.

The evaluator need not substitute.  It evaluates each binding **at most
once** per evaluation of the block, at the binding's first use.  By
need, not eagerly, because of ADR 0060: an unrepresentable result
drops the output, and a binding that the tail never demands (unused, or
used only in an `if` branch not taken) must not drop a row its meaning
keeps.  A binding whose value is `invalid` is a value like any other
(ADR 0056) and fails only what reads it.

### 5.  Static analyses see the substituted form; typing sees names

The analyses that read a lambda body syntactically work on the
meaning of decision 4, by following a bound name to its value:

- the key fields a lambda reads (`key_reads`, ADR 0048) include those
  its bindings read, which `walk_block` already over-approximates;
- a lookup key field is carried (`carried_fields`, ADR 0066) when its
  value is the key path `k.f` or a name bound, through any chain of
  bindings, to that path, so `let s = k.sensor; (.sensor = s)` is
  aligned exactly as `(.sensor = k.sensor)` is;
- a spread's operand is a path (ADR 0043) when it is a path or a name
  bound to one, so `let g = r.sensor; (...g, .x = 1.0)` spreads the
  group, and `...p` with `p` bound to a `parse` result is still the
  computed-operand error.

Because no binding can shadow a parameter (decision 3), following a
name never confuses a key parameter with a local.

Typing, in contrast, keeps the names, and that is what makes a binding
narrowable: a bound name is a path in the sense of ADR 0059,
decision 1, so a state test on it narrows the branch it guards:

```mensura
|> flat_map |_, r| {
     let t = parse[real!] "{}" r.raw;
     if t is invalid then () else (.celsius = t)
   }
```

types `.celsius` as `real`, which the substituted form (a computed
expression) could not.  The two views agree, because narrowing only
removes a marker the value cannot carry on that branch.

### 6.  Invariant hoisting reads bindings

A fold or `map` mapper body lifts the subexpressions that apply a
function and do not mention the element (`hoist_invariants`).  A block
inside a mapper takes part:

- a binding whose value contains an application and mentions neither
  the element nor a binding that does is lifted, evaluated once per
  mapper rather than once per element, and the name stands for the
  lifted value;
- a binding that mentions the element (directly or through an earlier
  binding) joins the element's names, so whatever mentions it stays
  per element;
- a lifted binding is marked conditional, under the existing rule for
  `if` branches, unless the tail demands it outside every branch, so a
  failure in a binding no element would have demanded is put back and
  not raised.

So `|x| { let m = stats.mean b.celsius; (x - m) ^ 2 }` computes the mean
once per mapper, as `(x - stats.mean b.celsius) ^ 2` does today.  A
binding outside the mapper (in the `map_bags` body's block) is already
a free name in the mapper and needs no hoisting.

### 7.  Diagnostics for what stays invalid

The messages name the construct and the fix, with no ADR numbers:

| Program | Message |
|---|---|
| `\|k, r\| let c = r.x; (.f = c)` | a `let` inside an expression needs a block: write `{ let c = ...; result }` |
| `{ let c = r.x }` | a block ends in its result expression |
| `{ r.x; r.y }` | only the final expression of a block is its result |
| `{ let p = (.a = 1); p.a }` | a record is built only where a row or a key is expected; bind its fields with separate `let`s |
| `{ let f = \|x\| x + 1.0; f r.x }` | a function is named only at the top level, `let f { \|x\| ... }` |
| `\|k, r\| { let r = r.x; r }` | `r` is already bound in this lambda; choose another name |
| `{ let (a, b) = r.x; a }` | `let (a, b)` destructures a `split`'s pair, which only a view body has |
| `{ assert r.x > 0.0; r.x }` | an `assert` is not allowed inside an expression |
| `map_bags \|_, b\| { let n = #b; n }` | `map_bags`'s lambda must return a record (pointing at the block's result expression `n`) |

The last row is today's message with its span moved to the tail, so the
reader sees which expression was expected to be a record.  The first
row replaces "`let` is a reserved operator, not a value" when the
reserved word is `let` in expression position; `let` stays reserved
there, and the braces stay required, so a binding's `;` can never be
confused with the `;` between a view body's statements.

### 8.  Tests

Following the repository rule, each rule is pinned once, at the layer
that owns it:

- **`mensura-syntax`**: a rejection row for the braceless `let`
  (decision 7, first row).
- **`expr_check`**: rejection rows for every other row of the
  decision 7 table that is not stage-specific; a row for an unknown
  name used before its binding (`{ let a = b; let b = 1; a }`).
- **`pipe_check`**: rows for the `map_bags` tail that is not a record,
  a block tail setting a key column in `map_bags` and in `flat_map`,
  a block tail in a lookup that omits a key field, and a spread of a
  name bound to a computed record.
- **`reach`**: a unit row that `carried_fields` follows a binding to
  `k.f`, and one that a binding to a computed value carries nothing.
- **Corpus (`accept/`)**: a `map_bags` block with a record tail; a
  `flat_map` block whose tail is an `if` over rows and one whose tail
  is a collection; a lookup key built in a block and aligned through
  a binding; a scalar block as a field value; a block inside a fold
  mapper; a narrowed binding; a const function with a block body
  applied in a view (rejected today).
- **Runtime**: a block evaluates as its substituted form on a small
  table; a binding used only in an untaken branch whose evaluation
  would overflow leaves the row in place; a hoisted binding is
  evaluated once per mapper.

### 9.  Documentation, once implemented

- `06-expressions.md`: the `{ }` bullet says a block is a value
  wherever its result expression may stand, with the binding rules of
  decision 3; the "Values" list gains blocks.
- `04-grammar.md`: the prose under the expression grammar drops "a
  `{ }` in expression position is always a block" in favour of the
  position rule of decision 1; no production changes.
- `09-typing-reference.md`: the block typing rule and the stage forms
  reading through a block.
- The book: the syntax reference's "block" row says where a block may
  stand ("anywhere a value, a row, or a key record may"); the `parse`
  page's record example binds the parse once; the `flat_map` page and
  the statistics page each show one block body.

## Formal backing

No `formal/` obligation is affected.  `formal/` models a stage's lambda
as a Lean function (the key lambda `kf : Rec N V -> Rec N V` of
`ReachFields.lean`, for instance), never as syntax, and the expression
sublanguage's surface is not mechanized.  A block denotes the same
function as its substituted form (decision 4), so every theorem about
the function holds unchanged.  What the checker contributes on top is a
syntactic over-approximation of facts those theorems assume (which key
fields a lambda reads, which key-record fields copy the key), and
decision 5 computes them on the substituted form, so the
over-approximation is the one the existing soundness arguments
(`ReachSound.lean`, `ReachFields.lean`) already cover.  Narrowing a
bound name rests on `Expr/Missing.lean`'s facts about values, which do
not care whether the value was named.

## Consequences

- The reference page becomes true as written, and a shared
  subexpression is written once.
- Every stage that reads a record literal gains one case, "read through
  a block", rather than a new record type; ADR 0043's path rule and
  ADR 0066's alignment rule gain one step, "follow a name".
- The runtime gains a block case with by-need bindings, and the
  hoisting pass gains bindings.  Lowering already shadows block `let`s.
- ADR 0059's "no value-level `let`" ends; computed expressions become
  narrowable by naming them.
- Const blocks lose in-block shadowing (decision 3).  No user programs
  exist, so no shim.

## Alternatives considered

1. **Keep the restriction and fix the reference.**  Rejected: the
   form is what readers expect from the page, from other languages, and
   from Mensura's own const blocks, and the workaround (repeating the
   subexpression) is the error-prone one.
2. **Blocks only as a lambda's whole body.**  Smaller on paper, but it
   is a position rule with no reason behind it: the same need arises in
   a field value, an `if` branch, a fold mapper, and a const function.
   "A block stands wherever its result may" is one rule.
3. **First-class records.**  Let a record literal be a value, bound by
   `let`, passed to functions, compared.  Larger than the problem: it
   needs record types in the checker's value domain, a story for
   records in columns (ADR 0031, decision 10 keeps nested values out),
   and a runtime record value.  Nothing in the observed failures needs
   a record to travel; they need a scalar or a `parse` result named
   once.  Additive later if a consumer appears.
4. **A `where` or `let ... in` form.**  `(.a = c) where c = ...` or
   `let c = ... in (.a = c)` adds a production and a reserved word (`in`
   is already the membership operator), and duplicates the block that
   the grammar already has.
5. **A braceless `let` in a lambda body.**  `|k, r| let c = e; body`
   would let the lambda's `;` swallow the next statement of the view
   body that hosts it, the error `let` was reserved in expressions to
   prevent.  The braces delimit the bindings at no cost.
6. **Desugar blocks by substitution before evaluation.**  Simple, and
   the meaning of decision 4, but it evaluates a shared subexpression
   once per use, the cost readers bind it to avoid, and it would make
   hoisting see the duplicates instead of the name.
7. **Eager evaluation of bindings.**  Simpler than by need, but an
   unused binding that overflows would drop its row (ADR 0060), so the
   result would depend on a value nothing reads.
8. **Lexical shadowing inside a lambda**, as const blocks allowed.
   Rejected for readability and because a `let k = ...` shadowing a key
   parameter would make `.f = k.f` look like a carried key field.

## Open questions

1. **Unused bindings.**  Accepted silently here.  A lint would catch a
   typo, but the checker has no warning channel yet.
2. **Local records.**  Whether `let p = (.a = ..., .b = ...)` followed
   by `(...p, .c = ...)` is worth admitting as a block-local record (a
   name for a record literal, read through like a binding) without
   making records first-class.  No observed program needs it.
3. **`assert` in a value block.**  What a failed per-row assertion
   does (drop the output as ADR 0060 does, or fail the view) is left
   for when a consumer asks.
