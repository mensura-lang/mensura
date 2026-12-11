# 0054: Strings are NFC

## Status

Accepted.  Touches the ingestion decoder (`crates/mensura-runtime`,
`ingest`), the lexer's string literals (`crates/mensura-syntax`),
`docs/toolkit/05-ingestion.md`, `docs/language/02-stores.md`, and
`docs/language/04-grammar.md`.  No `formal/` work.  Amended: the type is
named `text` (see "Amendment: the type is `text`" below); the decisions
keep the old name as written.  Amended again: identifiers are NFC (see
"Amendment 2: identifiers are NFC").

## Context

A composed `"é"` (one code point) and a decomposed `"é"` (`e` plus a
combining accent) render identically and compare unequal.  As keys they
silently fail to join, and every count of characters differs between
them.  For a language whose point is catching silent data mistakes this
is a hole in equality, keys, and `lookup`, not only in string length.

Today the decoder stores a `string` value exactly as the payload spells
it (`ingest.rs` maps `Scalar::Text` straight to `Value::String`), and an
enum value must match a declared variant byte for byte.

Swift compares strings by canonical equivalence; most databases and
Python compare code points and leave normalization to the user.  Mensura
takes neither route: it normalizes once, where data enters, so plain
code-point equality is canonical equality everywhere inside.

## Decision

### 1.  The decoder normalizes every string to NFC

Every `string` value, and every value naming an `enum` variant, is
converted to NFC (the composed Unicode form) by the ingestion decoder
before it is typed or stored.  Normalization is not an error: two
payloads that differ only in normalization decode to the same row.
Inside the language every string is NFC, so equality, keys, `lookup`,
and character counts are well defined.

### 2.  Source literals are normalized, not rejected

The lexer converts string literals and enum variant spellings to NFC.
Editors produce either form invisibly, so a diagnostic would name a
difference the author cannot see.  Two variants of one `enum` that are
equal after normalization are a duplicate-variant error.

### 3.  Produced strings stay NFC

The concatenation of two NFC strings, or a case mapping of one, need not
be NFC.  Every operation that returns a `string` (`format`, `++`, case
mapping, and any later one) normalizes its result, and its design doc
says so.  An implementation may skip the step where it is provably a
no-op.

### 4.  The Unicode version is pinned by the toolchain

The normalization tables come from one Unicode version fixed by the
toolchain release.  No store records a version: Unicode's normalization
stability policy guarantees that text normalized under one version stays
normalized under every later one for characters assigned in that
version, so an upgrade is a release note, not a migration.

### 5.  Stores written before this lands are not migrated

There is no normalize-on-read path; it would put the guarantee in a
second place.  A store ingested by an earlier toolchain is re-ingested
if it holds non-NFC text; the toolchain is pre-1.0, and a one-off
re-ingest is cheaper than a permanent second code path.

### 6.  Unassigned code points are rejected

The stability policy of decision 4 covers only characters assigned in
the pinned version; a code point assigned later may normalize
differently, so a string holding one would not keep its meaning across
an upgrade.  The decoder rejects a string value containing a code point
unassigned in the pinned version (general category `Cn`, which includes
the noncharacters), naming the field and the code point, and the lexer
rejects such a literal the same way.  Private-use code points are
assigned (`Co`) and are accepted.

## Consequences

- `mensura-runtime` and `mensura-syntax` gain a normalization
  dependency (the `unicode-normalization` crate) and a general-category
  table for the same pinned version.
- Round-trip encoding of a decoded row returns NFC, which may differ
  byte for byte from the original payload.
- The text module and `format`/`parse` (issues #112 and #111) build on
  the invariant instead of restating it.

## Amendment: the type is `text`

Issue #122.  The decisions above make `string` more than a sequence of
symbols, and its name should say what it guarantees.

### Definition

A value of the type is an element of the quotient Σ*/≡, where Σ is the
set of Unicode scalar values assigned in the pinned version (decisions 4
and 6) and ≡ is canonical equivalence.  Each class is represented by
its NFC member (decisions 1 and 2), so equality of values is equality
of code points.  Concatenation is `a ++ b = nfc(a · b)`, since two NFC
strings concatenated need not be NFC (decision 3).  This is not the
free monoid Σ* that "string" names in formal-language theory, where the
alphabet is unspecified and a byte sequence is a string too.

### The name

The primitive is `text`, with no alias.  Writing `string` where a type
is named (a field, an attribute, a shape parameter, a `cast` target) is
an error that names `text`, as the retired `to_real` names `cast[real]`
(ADR 0053, decision 6).  `string` stays reserved: no dimension alias may
take it, so the hint is never shadowed.

Precedents pair a text type with a raw one: Haskell `Text` and
`ByteString`, Python `str` and `bytes`, Postgres `TEXT` and `BYTEA`,
SQLite's `TEXT` and `BLOB` storage classes.  Swift's `String`, whose
equality is canonical equivalence, has the closest semantics.

### What does not change

- **String literals keep their name.**  `"in-progress"` is a string
  literal, a lexical form, as in every language with a text type; it
  denotes a `text` value or an enum variant.
- **Storage is unchanged.**  The column was `TEXT` already.  A schema
  fingerprint renders the type as `text`, so a store created under the
  old name fails the schema guard once; nothing was deployed when the
  rename landed.
- **Earlier ADRs keep `string`.**  They record what was decided when
  they were written; read `string` in them as `text`.

### Names kept free

`bytes` is kept free for a raw-data type, which stays unspecified; the
checker does not reserve it yet.  A bundled module never takes the name of a type, existing or reserved,
because a type in expression position (`cast[real]` already puts one
there) would make `text.lower` ambiguous; the text operations of #112
take another module name.

## Amendment 2: identifiers are NFC

Field names become column names and the keys ingested records are
matched by, so they need the same canonical equality as text.  The lexer
converts every identifier, and every `{param}` in a name template, to
NFC; a rendered template name is normalized after interpolation.  The
ingestion decoder normalizes record field names before matching them;
two names equal after normalization are an error.

Which characters may form an identifier is UAX#31 at the version of the
`unicode-xid` tables, which may trail the pinned version of decision 4.
A character newly assigned there is accepted in text and rejected in an
identifier; an upgrade of the tables only admits more identifiers, since
`XID_Start` and `XID_Continue` are stable.  Both versions are recorded in
`docs/toolkit/05-ingestion.md`.
