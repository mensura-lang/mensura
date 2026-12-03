# 0055: Ordered enums

## Status

Accepted.  Touches `04-grammar.md` (`enum_decl`), `06-expressions.md`
("Enumerated values"), `09-typing-reference.md` section 5.7,
`ColumnType::Enum` and `ColumnType::is_orderable` in
`crates/mensura-types/src/model.rs`, the runtime's comparison of enum
values, and the store fingerprint (`fingerprint.rs`).  The SQLite
mapping is unchanged.  No `formal/` work.

## Context

Ordinal categories (Likert scales, severities, education levels) are
common in tabular and ML data.  An `enum` today is equatable, key-eligible,
and enumerable but not orderable, so such a column is either an `enum`
that cannot be compared with `<` or reduced with `bag.max`, or an `int`
code that loses the variant check.  Enum values are stored as `TEXT` with
a `CHECK` on the variant set, and text order is not the intended order
(`"high" < "low" < "medium"`).

## Decision

### 1.  `ordered` marks the declaration

```
enum Severity ordered { "low" "medium" "high" }
```

The grammar becomes
`enum_decl = "enum" ident [ "ordered" ] "{" string { string } "}"`.
`ordered` is a contextual keyword at that position only: after the enum
name the next token is either `{` or the word `ordered`, so one token
decides and the lexer stays keyword-free.  A marker on the declaration,
not an annotation, because the order is part of the type, not metadata.

### 2.  The order is declaration order

The first variant is least.  An ordered enum is orderable: `< <= > >=`,
`` `<<` ``/`` `>>` ``, `bag.min`/`bag.max`, `desc`, and use as a `scan`
order key.  It stays equatable, key-eligible, and enumerable.  Both
operands must be the same enum type; a string literal operand is
checked against the variants, as `==` is today, so
`r.severity >= "medium"` typechecks and `>= "meduim"` does not.

### 3.  An unordered enum keeps today's rules

Comparing one with `<` (or reducing it with `bag.max`) is an error
whose diagnostic suggests adding `ordered` to the declaration.

### 4.  The runtime compares by position, never by text

Storage stays `TEXT CHECK (...)`.  Every comparison, reducer, and sort
over an ordered enum uses the variant's declaration index; SQLite's text
collation is never consulted for ordering.

### 5.  Reordering is a schema change

The store fingerprint already renders an enum's variants in declaration
order; it now also renders `ordered`.  Reordering the variants of an
ordered enum, or adding or removing the marker, changes the fingerprint
of every store that uses it, so the schema guard refuses it as it
refuses any store edit: a changed order would silently change the
meaning of every comparison over data already stored.

### 6.  No arithmetic and no conversion to `int`

An ordered enum has no `+`, no `sum`, and no ordinal accessor,
consistent with `bool` having no `int` conversion; `cast` does not cover
enums.  A distance between levels is not meaningful on an ordinal scale,
and a user who wants one writes the mapping out with `if`.

## Consequences

- `ColumnType::Enum` gains an `ordered` flag; `is_orderable` admits an
  ordered enum, and every orderable-domain rule (`<<`, `desc`, `scan`
  keys, `bag.min`/`bag.max`) follows from that one predicate.
- The runtime's comparison of `Value::Enum` takes the variant index from
  the column type; this is the one place that must not fall back to
  string comparison.
- Corpus cases: an accept case comparing and reducing an ordered enum
  with a literal operand, and reject cases for `<` on an unordered enum,
  a misspelled literal under `>=`, and a comparison across two enum
  types.
