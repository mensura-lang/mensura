# 0064: A repeated key is a load error unless the binding collapses it

## Status

Accepted and implemented.  Issue #160.  Amends decision 4 of
`0058-batch-load-and-export.md`.  Touches
`docs/toolkit/08-batch-io.md`, the batch loader, and the book.

## Context

ADR 0058 decision 4 loads a key repeated with identical attributes, in a
store with one row per key, as one row.  The rule exists for one case:
several bindings entries naming one wide file, where the columns of a
store repeat on every row of the file (a department's columns on each of
its employees).

Everywhere else the rule hides faulty input.  A file meant to list each
country once loads silently when a line is duplicated, and the program
cannot ask for the stricter reading: by the time a view runs, the
repeat is gone.  A benchmark (#160) asked for exactly that refusal and
found no way to state it.

## Decision

### 1.  A repeated key is an error by default

In a store or registry with one row per key, a key that repeats in its
input is a load error, whether or not the rows agree.  The error names
the store, the key, and both records.

### 2.  A bindings entry may collapse identical repeats

A `[[load]]` entry with `collapse = true` loads a key repeated with
identical attributes as one row; a key repeated with different
attributes is still an error.  This is the wide-file case, which always
has a bindings file.  `collapse` on a store that keeps every row
(`attr*`) is an error, since nothing collapses there.

### 3.  The service is unchanged

A row appended to the service that is already stored identically is
still a no-op (ADR 0045 decision 11): that rule makes a retried delivery
idempotent, which is about transport, not about the content of a file.

## Consequences

- A duplicated line in a file is reported, not absorbed.
- A wide file that feeds several stores says so in each entry that
  projects a repeating store.

## Alternatives considered

1. **Keep collapsing, with an opt-in strict mode.**  Rejected: the
   lenient reading hides a fault silently, so it should be the one
   asked for.
2. **Collapse whenever a file feeds several entries.**  Rejected: an
   implicit rule, and a file that feeds several stores can still repeat
   a line by mistake.
