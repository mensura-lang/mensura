# Mensura: agent notes

Mensura is a statically typed language for data handling whose type system
encodes sampling, dependency, lineage, and content properties so that
semantic mistakes (data leakage, wrong CV strategy on temporal data, biased
training sets, broken split-invariance, physical-unit mismatches) become
compile errors.

The project has completed M4.  Stores and registries are built end to end
(created, ingested into, and read back), and shapes, views, and the core
pipeline algebra are typechecked in the frontend (see Implementation
below).
`ROADMAP.md` has the phased plan and `docs/language/00-overview.md` says what
the language is.

## Source material

- The book's Chapter 5 defines indexed tables, split-invariance, and the
  core algebra.  Authoritative for the mathematical foundations.  Cite as:
  F. A. N. Verri (2026). Data Science Project: An Inductive Learning Approach.
  Version v1.0.0. Victoria, British Columbia, Canada: Leanpub. doi:
  10.5281/zenodo.14498010. url: https://leanpub.com/dsp.
- `proposal.md`: the language vision and the college case study.
  Authoritative for surface syntax intent and the store/collect/auth model.
- `../../postdoc_relatorio_2025/main.tex`: the postdoc report that scopes
  the academic deliverable to ML-validation correctness.

When a design decision conflicts across these, the roadmap and the
`docs/decisions/` ADRs win; the source documents are evidence, not
specification.

## Implementation

The toolchain is a Rust workspace under `crates/`.  The pipeline is
`source -> tokens -> AST -> resolved Schema -> SQLite`:

- `mensura-syntax`: lexer, hand-written recursive-descent LL(1) parser, AST.
  The lexer is **keyword-free** (every word is an `Ident`; the parser matches
  contextual keywords by position).  Identifiers follow UAX#31.  Spans are
  byte offsets carried on every token and AST node.  Grammar lives in
  `docs/language/04-grammar.md`.
- `mensura-types`: name resolution and the resolved `Schema` model, the
  boundary IR (a store flattened to ordered, typed columns tagged as index
  or attribute), plus the expression and pipeline checkers (`expr_check`,
  `pipe_check`) that type view bodies.  `resolve` collects *all* diagnostics
  rather than failing on the first.
- `mensura-runtime`: the `StorageBackend` trait and a `SqliteBackend`
  (rusqlite, `bundled`).  A `Schema` maps to `CREATE TABLE` (index columns as
  the primary key, `enum` as `TEXT CHECK`, `FOREIGN KEY` per `domain` entry,
  enforced under `PRAGMA foreign_keys`).  Also the typed ingestion decoder
  (`ingest`), which maps name-keyed records onto a `Schema` and is
  deliberately independent of any wire format.  Storage mapping and the
  storage-versus-processing (DBSP) split are in
  `docs/toolkit/00-storage-backend.md`; the write path is
  `docs/toolkit/05-ingestion.md`.
- `mensura-cli`: the `mensura` binary.  `mensura lex <file>` dumps tokens;
  `mensura check <file>` typechecks without touching a database;
  `mensura describe <file>` prints each table's facts and each view's
  stages, from `mensura_types::facts` (`docs/toolkit/09-mcp.md`);
  `mensura run <file> [--db <path>]` typechecks and creates the stores
  (`--db` defaults to an in-memory database), or with `--data <dir>` or
  `--load <toml>` runs the program over CSV files with no database
  (`docs/toolkit/08-batch-io.md`), and `mensura scaffold <csv>...` profiles
  files, then declares one given its key, rows per key, and completeness;
  `mensura ingest <file> <target> --data <rows.jsonl>` appends a batch to a
  store or registry; `mensura floor` advances a closure floor;
  `mensura serve --config <toml>` runs a program as a service
  (`docs/toolkit/06-serving.md`); `mensura deploy <deploy.toml>` compiles
  a deploy configuration into a compose bundle, with `mensura token` and
  `mensura health` beside it (`docs/toolkit/07-deploying.md`);
  `mensura lsp` runs the language server over stdio, and `mensura mcp`
  the MCP server.
- `mensura-serve`: the service of ADR 0045: the runtime configuration,
  bearer principals and scopes, the HTTP projection of `append`, `read`,
  `advance_floor`, and `health`, and the materializer, over the runtime's
  positioned writes, write log, and schema guard.  Embedded SQLite in one
  process in the first slice; Postgres later, with tenancy.
- `mensura-deploy`: the deploy configuration of ADR 0046 and the compose
  generator; a pure compiler whose every runtime configuration is
  validated by `serve`'s own loader.  The root `Dockerfile` builds the
  toolchain image CI publishes.
- `mensura-mcp`: the MCP server for agents (`docs/toolkit/09-mcp.md`):
  `check`, `describe`, `inspect`, `run`, `scaffold`, and the book
  (embedded at build time) as tools and resources, over the facts layer
  `mensura_types::facts` and the in-memory `batch` run.
- `mensura-lsp`, `mensura-highlight`, `mensura-mdbook`: the language server
  backend, the shared source-classification layer for highlighting, and the
  mdBook preprocessor that highlights and check-gates the `book/` code
  blocks (`docs/toolkit/03-book-highlighting.md`).

Current scope: basic and compound units (a compound key flattens to dotted
columns, and a store of a compound unit resolves each unit-reference field
in its `domain` block, ADR 0032); stores and registries with primitive
attributes (`text`, `int`, `real`, `bool`, `date`, named `enum` types
whose variants are string literals, dimensioned `D[real]` quantities, and
unit references resolved through `domain`); shapes with `Unit`/`text`
parameters; views hosting the core pipeline algebra over the expression
sublanguage, including the Tier B completeness discharge (ADR 0017), and
reading other views with every qualifier intact, checked and
materialized in dependency order (ADR 0042), naming the sides of
a `split` with `let (a, b)` (ADR 0047), tracking each table's reach,
which splits its values depend on (ADR 0048), declaring two-part
`partition`s with a flow between their parts and placing a view in a
part (`view f in P.p`, or inferred from its rows) so that it is confined
to the part and has no rows outside it (ADR 0050), and
completing a window
grid with `dense` over a population keyed directly or reached through a
unit reference (ADR 0038, ADR 0049); and
typed ingestion through `mensura ingest` (ADR 0034).  A `registry`
(ADR 0033) shares the store's grammar and resolved model exactly, differing
in one `kind` field: its table is `Complete` by mechanism at its own
declared key, so a reducer at that key needs no `assume { complete }`.
The fact is about the current key and does not survive a genuinely
coarsening `demote` (ADR 0035): the key moves re-derive it from the
ADR 0024 gradings, and a reducer over a demoted bag discharges its
obligation after the `demote`.  Key moves on flattened compound
components and unit-typed shape attributes remain deferred and are
rejected with "not yet supported" diagnostics.  Worked examples live in
`docs/examples/*.mensura`.

## Style guide

- **Double spaces after a period in documentation files** (`.md`, `.tex`).
  This matches the existing prose in the source material.
  Single space inside code, identifiers, and inline code spans.
- **Avoid em-dashes** (`—` in Markdown, `---` in LaTeX).  Use a comma,
  colon, parentheses, or a new sentence instead.
- Wrap prose at ~78 columns in `.md` and `.tex` files.
- One concept per design doc.  Cross-link rather than duplicate.
- No emojis in docs or code.
- **No ADR numbers in user-facing text**: error messages, CLI help, the
  `book/`, and Cargo descriptions.  Put the pointer in a code comment beside
  the message instead.

## Working on this repo

- Every language- or tooling-level feature lands as a design document under
  `docs/` *before* any code.  Code is the encoding of an agreed-upon spec.
- Doc numbering is **per-folder**, not a global sequence.  `docs/language/`
  and `docs/toolkit/` each carry their own 2-digit reading order starting at
  `00`; the same number in two folders is fine because the path
  disambiguates.  `docs/decisions/` is the exception: a 4-digit, append-only
  ADR series that is never renumbered (a superseded ADR keeps its number).
  `docs/decisions/README.md` indexes every ADR with its status, its main
  point, and what amends or supersedes it; read it before looking for a
  decision, add a line when adding an ADR, and update both entries when
  one ADR amends another.
  Cite docs by path or name, never by bare number.
- Do not create new top-level files without a clear place for them in the
  repository layout described in `ROADMAP.md`.
- Before each commit, run `cargo fmt --all`, `cargo test --workspace`, and
  `cargo clippy --workspace --all-targets -- -D warnings`.  CI enforces all
  three on every pull request (`cargo fmt --all -- --check`, the tests, and
  clippy with warnings denied), so a commit that skips any of them will
  fail CI.
- **Tests pin spec rules, once, at the layer that owns them.**  New
  rejections are rows in the module's `(src, needle)` table; accept-only
  programs go in the corpus.  No exact-text or `Debug` assertions.
- **Merge pull requests by squash**: `gh pr merge <number> --squash`, so
  that `main` carries one commit per pull request.
