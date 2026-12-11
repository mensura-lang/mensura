# Mensura roadmap

A phased plan for building the Mensura language and its tooling.  The goal is a
language that encodes data-handling, sampling, dependency, and lineage
properties into the type system so that semantic mistakes (data leakage, the
wrong CV strategy for temporal data, biased training sets, broken
split-invariance, unit mismatches) become compile errors.

The plan is aimed at one driving application: a **streaming
predictive-maintenance service over a fleet of devices**.  Reaching it end to
end (dimensional sensor units, device ingestion over the wire, windowed
features, incrementally refreshed views, and a leak-free temporal/grouped
validation pipeline served behind endpoints) is the North Star that orders the
milestones below.

The nearest concrete form of that application, and the first thing to
deploy, is an **integration demonstration**: a Mensura program runs beside
an existing industrial IoT platform that it does not replace, subscribes to
one telemetry topic on the platform's MQTT broker, validates every batch
through the typed intake (units, keys, the lateness contract), keeps the
validated rows in tables Mensura owns, serves the processed views over
HTTP, and publishes a machine-generated self-description of what it serves
in the vocabulary of industrial data spaces.  The platform is proprietary
and is not named here.  What Mensura ships is generic; the program and
configuration specific to the demonstration live beside the platform.

The end point of the plan, past the demonstration, is the **end user's own
agent**.  Once the platform's sensors are served and analyses are exposed,
a director who uses an agentic assistant daily connects it to the Mensura
service over the Model Context Protocol, discovers what is served from the
program's machine-generated self-description, pulls the data, derives new
views in Mensura that the compiler checks before they run, and asks
questions whose answers carry the typed facts (units, keys, whether a
window is final) instead of guesses about them.  M7 below is organized
around the demonstration and ends there.

## Implementation choices (decided)

- **Host language:** Rust.
- **Parser:** hand-written recursive descent over an LL(1) grammar.  No parser
  generator, no backtracking, one token of lookahead.  The grammar in
  `docs/language/04-grammar.md` must be LL(1); any construct that cannot be
  expressed in LL(1) is reworked at the syntax level rather than handled by the
  parser.
- **Backend: storage and processing are split.**  Stores are persisted in
  SQLite (`rusqlite`, in `mensura-runtime`); pipelines and views are evaluated
  by an incremental, DBSP-style processing layer, which is what the streaming
  and `on_change`-refresh targets need.  The split is specified in
  `docs/toolkit/00-storage-backend.md`.
- **CLI shape:** a single `mensura` binary with subcommands, added
  milestone-by-milestone:
  - `mensura check <file>`: typecheck only.
  - `mensura run <file>`: typecheck and execute.
  - `mensura ingest <file> <target>`: typecheck, then decode and append a
    batch of records into a store or registry.
  - `mensura test [<filter>]`: run language and endpoint tests.
  - `mensura fmt <file>`: format.
  - `mensura repl`: interactive REPL.
  - `mensura lsp`: language server (LSP over stdio).
  - `mensura serve --config <serve.toml>`: run a program as a service (ADR
    0045: intake, read, and materializer roles over a database reached by
    address).  The read role gains the MCP projection of M7.6 by
    configuration, not by a separate subcommand.
  - `mensura deploy`: compile a program and a deploy configuration into a
    self-contained bundle for a named target (M7.2).
  - `mensura describe <file>`: emit the self-description of a program's
    stores, registries, and views for a data-space catalog (M7.5; the
    subcommand name is provisional).
  - `mensura migrate <from> <to>`: generate a migration plan between two schema
    revisions.
- **Specs first.**  Every language- or tooling-level feature lands as a design
  document under `docs/` before code.  Code is the encoding of an agreed-upon
  spec, not the place where decisions get made.

## Repository layout

```
mensura/
  ROADMAP.md            -- this file
  deny.toml             -- dependency policy (licenses, advisories, sources),
                           checked in CI by cargo-deny
  docs/
    language/           -- language design documents (one per concept)
    toolkit/            -- design docs for the subcommands and the backend
    examples/           -- worked examples that must compile (validate design)
    decisions/          -- ADR-style notes for non-obvious choices;
                           README.md there indexes them with status
  book/                 -- the Mensura book (mdBook, hosted on GitHub Pages);
                           ```mensura examples are highlighted and check-gated
  crates/
    mensura-syntax/     -- lexer, parser, AST
    mensura-types/      -- name resolution, the resolved Schema, the hooks;
                           bundles the stdlib modules (stdlib/si.mensura)
    mensura-runtime/    -- SQLite storage backend and the processing layer
    mensura-highlight/  -- source classification shared by the LSP and the book
    mensura-lsp/        -- the `mensura lsp` backend
    mensura-mdbook/     -- the `mdbook-mensura` preprocessor (book highlighting)
    mensura-serve/      -- `mensura serve`: configuration, principals, the
                           HTTP projection, and the materializer (ADR 0045)
    mensura-deploy/     -- `mensura deploy`: the deploy configuration and
                           the bundle generator per target (ADR 0046)
    mensura-cli/        -- the `mensura` binary
  Dockerfile            -- the toolchain image `mensura serve` is deployed
                           from (ADR 0046); published from CI
  formal/               -- Lean 4 formalization of the algebra (Mathlib-backed);
                           see decisions/0008
```

## Status: where we are

- **Design.**  `docs/language/00-overview` through `09-typing-reference`, ADRs
  0001-0011, and `docs/toolkit/00-storage-backend.md` exist.  The core is
  specified: units, stores, shapes, the LL(1) grammar, naming, the expression
  sublanguage, the pipeline primitives, and lineage/disjointness.  The table
  type is `Table<Qs, C>` (a row of qualifiers plus content); sampling,
  dependency, and lineage are standard-library qualifiers, not language slots
  (ADR 0004).
- **Calculus.**  The data-handling algebra is mechanized in Lean 4 under
  `formal/`: split-safety and its composition, completeness, the split-safe
  `pivotAttr` with its reversibility, the `union` disjointness lemma, and
  (ADR 0029's Stage 1) the monoid-parameterized bag fold with its shard and
  presence lemmas, which is the gate `fold` ships behind, and (Stage 2) the
  arranged structure over the row multiset, which is the gate `scan`,
  `prescan`, `desc`, and the `series` module ship behind: an arrangement stated
  as a relation (so existence needs no hypothesis and uniqueness is the tier 1
  determinism theorem), the two scans as slices of one list scan, their
  coherence with the fold, the prefix decomposition, and split-safety
  inherited from the fiber transform.
- **Implementation.**  The pipeline `source -> tokens -> AST -> resolved Schema
  -> SQLite` is built for the "basic" subset: scalar-key units, stores with
  primitive and `enum` attributes, shapes, and named enums.  The expression
  sublanguage and the full Tier A / Tier B pipeline algebra (the eight
  primitives, with cardinality, completeness, and tag-based disjointness) are
  implemented and checked by `mensura check` (M1).  Batch view materialization
  runs end to end (M2).  **M3 is complete**: dimensioned types (`D[real]` over
  the seven SI base dimensions), top-level `let` bindings, bundled imports,
  and the `si` standard library are implemented (ADRs 0026-0028).  **M4 is
  complete**: compound (multi-entity) units and foreign-key (`domain`)
  resolution (ADR 0032: units flatten to dotted columns, `domain` entries
  resolve into `singletons` tabulations, both acyclicity checks run);
  `registry` declarations whose tables are `Complete` by mechanism at
  their own declared key (ADR 0033 as amended by ADR 0035: a `kind` on
  the resolved schema, so the runtime, backend, and tooling carry them
  for free); and typed ingestion (ADR 0034: a
  delta-shaped backend `apply`, a format-agnostic decoder from name-keyed
  records, `mensura ingest` over JSON Lines, and `PRAGMA foreign_keys` on,
  which makes ADR 0032's clauses enforced).  Precision
  and measure semantics are **out of scope**: dropped from the roadmap, not
  deferred to a milestone.  **Const functions** (ADR
  0030) and the **fold half of the aggregate family** (ADR 0031) are
  implemented on top of M3's module machinery: lambdas and partial application
  as compile-time values, `fold` and `map` as curried builtins over a closed
  combiner table, the fiber (`b`) as a bag of rows with `b.x` as projection
  sugar, `#` as cardinality, and the six reductions as const bindings in a
  bundled `bag` module rather than intrinsics.  The **ordered half** landed on
  the same footing: `scan` and `prescan` as curried builtins over the same
  combiner table (its ordered-only rows now reachable), the `desc` order
  marker, and the window vocabulary as const bindings in a bundled `series`
  module, behind ADR 0029's Stage 2.
  **M5's window slice is complete** (ADRs 0036-0041): the `instant` point
  domain and its torsor arithmetic (ADR 0036); missing-aware expressions
  and the partial precedence order the `??` slot forced (ADRs 0039, 0040);
  `window` on the stride grid with the grading extension (ADR 0037
  decisions 1-3); the `lateness` intake contract enforced per grain, with
  the effective watermark as `max(observed, floor)` and `mensura floor`
  advancing the stored half (ADR 0037 decision 4, ADR 0041); the `closed`
  stage, which converts that bounded contract into the absolute
  completeness a reducer demands and buys finality
  (`closedWindow_stable`); completeness demanded per combiner rather than
  per shape under `scan` (decision 5); `last` (so named by ADR 0044) as
  an attribute-only reduction (decision 7); and `dense`, which completes the window grid
  from a given population and per-entity lower bound, fills from the
  combiner's identity where one exists and pushes the rest onto the value
  axis, and establishes the completeness that survives `demote w`
  (ADR 0038).  What remains of M5 is the *refresh* half.
  **Serving's first slice is implemented** (ADR 0045, accepted;
  `docs/toolkit/06-serving.md`): positioned writes and the write log,
  the identity check for re-sent rows, views materialized at a position
  by compare-and-set, the schema guard, and `mensura serve` with its
  configuration, bearer principals, and HTTP projection, over embedded
  SQLite in one process.  The ADR pulls this slice of M7
  ahead of M5's refresh half and M6; the execution order below records
  that.
- **Deploying's first slice is implemented** (ADR 0046, accepted;
  `docs/toolkit/07-deploying.md`): `mensura deploy` compiles a deploy
  configuration and a program into a compose bundle (one runtime
  configuration per instance, a service with a memory limit, a named
  data volume, and a readiness check), with `mensura token` and
  `mensura health` beside it, and CI publishes the toolchain image.
- **The bridged demonstration's Mensura side is implemented** (M7.3,
  ADR 0049, accepted): the stand-in program
  `docs/examples/press-monitoring.mensura` and its deploy configuration,
  `dense` over a population reached through a unit reference (amending
  ADR 0038), and an end-to-end test that replays a seeded generator
  through the HTTP projection and asserts each item of the criterion.
  What remains of 7.3 is on the platform's side: the bridge, the replay
  of its exports, and the rehearsal on its development stack.
- **A batch run over CSV files is implemented** (ADR 0058, accepted;
  `docs/toolkit/08-batch-io.md`): `mensura run --data` or `--load` is a
  pure function from files to exported tables, the shape a local user,
  an agent harness, and a playground share.  Column templates wait for
  ADR 0057's `parse`.
- **The failure marker is implemented** (ADR 0056, accepted): `T!`,
  `!!`, `is invalid`, and the literals `missing` and `invalid`.  The
  exact cast fails, and so do `/` and `^` where the non-zero and
  non-negative facts (proved in `formal/`) cannot rule it out; the
  `stats` module's sample statistics are `real!`.  A state test narrows
  the branch it guards (ADR 0059).  An unrepresentable result (an
  overflow) is caught by `try`, or else its output is dropped and
  reported: a service stays live and flags the degraded views, and a
  batch run stops unless `--keep-going` (ADR 0060).
- **Scalar functions** (ADR 0061): the `math` module (`abs`, `sqrt`,
  `exp`, `ln`, `div`, `mod`, `sign`, closeness), with `stats` rewritten
  on it; `calendar` (date parts, weekday, day and month arithmetic, the
  civil date in a zone from the bundled IANA database); and `unicode`
  (locale-free case mapping, trimming, substring tests, and counts in
  named units).  Every `+` over
  `real` is exact and rounded once, so a sum does not depend on order or
  split (ADR 0062).
- **Design docs still to write** (each ahead of its milestone, per specs
  first): incremental refresh (`on_change`, the changelog, the plan IR,
  and the DBSP lowering) and the sampling qualifier that per-window
  sampling inference needs; ML signatures and validation; the MQTT
  projection of the intake and
  the provenance it records (M7.4), the self-description with its
  data-space export (M7.5) and its agent projection over MCP together
  with the ephemeral view evaluation that rests on (M7.6), and the
  tenancy model (one namespace per participant);
  and the toolkit docs for the CLI, diagnostics, and LSP.  (No `device`
  document: ADR 0005 eliminated the construct; devices are authenticated
  principals, not declarations.)

The original design-only phase is essentially complete for the core; what
remains is captured per milestone below.

## M0 - Calculus and spec freeze

Output: a versioned typing-rule reference collecting the rules from the design
docs into one place, detailed enough that two people implementing independently
would build compatible compilers.

Status: a first freeze candidate exists at `docs/language/09-typing-reference.md`.
It makes the four tracked properties explicit in `Table<Qs, C>` (cardinality and
totality in the content `C`; completeness and disjointness, the latter via a
lineage tag hierarchy, in a concrete closed `Qs`) and freezes the pipeline
algebra with Tier A / Tier B and split-invariance.  It defers the extensible
qualifier meta-calculus (ADR 0004), the sampling and dependency qualifiers, and
`08-lineage.md`'s predicate-region elaboration of disjointness.  This narrows the
meta-calculus scope ADR 0004 anticipated for M0; reconciling that ADR is a
follow-up.  The companion LL(1) grammar proof remains the open M0 item.

- Core grammar in EBNF, proven LL(1) (no left recursion, disjoint FIRST sets,
  FIRST/FOLLOW disjoint at every nullable production), including the expression
  productions.  The freeze is contingent on this proof.
- The `Table<Qs, C>` type and the qualifier framework (ADR 0004): the
  propagation combinators and the constraint-hook interface.
- Typing rules for the pipeline primitives (`flat_map`, `map_bags`,
  `promote`/`demote`, `lookup`/`lookup_total`, `split`/`union`,
  `unpivot`/`pivot`), with their cardinality and completeness effects.
- The disjointness constraint hook over the lineage qualifier
  (`docs/language/08-lineage.md`).
- A must-accept / must-reject test suite derived from the book's Chapter 5 and
  the worked examples.

The algebra underpinning the freeze is mechanized in Lean 4 (done; see
`docs/decisions/0008-formalize-algebra-in-lean.md`); the split-safety results
are proved there before the calculus is declared stable.

## M1 - Frontend for the core language

Output: `mensura check file.mensura` accepts or rejects programs over the whole
core language, with span-based diagnostics.

- `mensura-syntax`: extend the parser past the declaration subset to the
  expression sublanguage and the pipeline primitives (record literals,
  statement blocks, `|>`, `|x|` lambdas), per `04-grammar.md`.
- `mensura-types`: type-check expressions and pipelines over `Table<Qs, C>`,
  including cardinality, completeness, and disjointness.  Disjointness is
  tracked by the **tag-based lineage hierarchy** (`09` section 9), with
  `completeness_check` / `assume` discharging the Tier B completeness
  obligation.  The symbolic predicate-region fragment (linear arithmetic over
  numeric key fields, `08-lineage.md`) is **deferred** to M6, where the
  learning operations first consume disjointness.
- `mensura-cli`: the `check` subcommand.
- Diagnostics with source spans and suggested fixes where possible.

Validation: the M0 suite classifies every example correctly.

## M2 - Processing runtime and the first pipeline

Output: `mensura run` materializes a Tier A view from stores, end to end
(non-streaming first).

- `mensura-runtime`: the DBSP-style processing layer over the SQLite storage
  backend (`docs/toolkit/00-storage-backend.md`).
- Implement the Tier A primitives at runtime (`flat_map`/`filter`/`map_bags`/
  `lookup`/...), reading from and writing to stores.
- Disjointness and completeness proven at compile time, then trusted at
  runtime.

This is the "first working language" milestone; narrow on purpose.

## M3 - Physical units and modules (complete)

Output: dimensional quantities are first-class, and unit mismatch is a compile
error.  Delivered.

- Design docs first (ADR 0026 dimensions, 0027 modules, 0028 the `si` stdlib;
  the language docs `11-physical-units.md` and `12-modules-and-imports.md`
  on top).
- Dimensions as the free abelian group over the seven SI base dimensions,
  formally backed (ADR 0026); a dimensioned type is `D[real]`; unit checking
  and automatic (linear) conversion, with affine units (Celsius) handled at
  ingestion.
- Units are ordinary dimensioned constants (`9.8 * meter / second^2`),
  shipped by a small module system (ADR 0027: top-level const bindings +
  imports with bundled resolution) and a bundled `si` standard library
  consistent with the mechanized group (ADR 0028, as amended: hand-written
  with an oracle test until the table grows enough to earn a generator).
  The third-party package layer (manifest, hashes, `pin`) is provisional
  and deferred until it has a consumer; finalizing it (the marked import
  form, the manifest schema, the check artifact) is a later,
  post-M3 roadmap item of its own (ADR 0027, Decision 7).
- Precision (the `NxE` significand/exponent idea) and measure semantics are
  **out of scope**: both were originally scoped here and have been dropped
  from the roadmap.  If either ever returns, precision is a library
  extension of `real`, and measure semantics is an annotation over the
  combiner table (ADR 0029's reframing), not a taxonomy of columns.

Status: complete.  Dimensions, modules, and the `si` stdlib are implemented
and checked (ADRs 0026-0028, `11-physical-units.md`,
`12-modules-and-imports.md`).

## M4 - Registry and ingestion (complete)

Output: device readings land in stores under a typed ingestion path.
Delivered.

- Design docs first (ADR 0032 compound keys, 0033 registries, 0034 typed
  ingestion; the language doc `13-registries.md` and the toolkit doc
  `05-ingestion.md` on top).
- Compound (multi-entity) units and foreign-key (`domain`) resolution
  (ADR 0032): a reading keyed by several entities, and `domain` blocks
  resolving a column to another store's key.  Units flatten to dotted
  columns; `domain` targets must be `singletons` tabulations; the unit
  key-reference graph and the store `domain` graph are both checked
  acyclic.
- `registry` declarations (ADR 0033): a store with an append-only intake,
  whose table is `Complete` by mechanism (overview pillar 7) at its
  declared boundary, trivially on a `singletons` registry and
  contentfully on an `attr*` one.  A registry is a `Schema` with a
  `kind`, so the runtime, backend, and tooling carry it for free.  There
  is no `device` declaration: ADR 0005 eliminated the construct (devices
  are authenticated principals under roles and `auth {}`, whose surface
  document is scheduled with M7's serving work).
- Store ingestion via the CLI or as a library (ADR 0034): a delta-shaped
  `apply` on the storage backend, a **format-agnostic** typed decoder
  from name-keyed records to rows, and `mensura ingest` over JSON Lines.
  `PRAGMA foreign_keys` is on, so the `FOREIGN KEY` clauses ADR 0032
  emitted are now enforced.  The over-the-wire transport is wired in M7,
  where each transport becomes a caller of the same decoder.
- The ingestion surface is **not** the `insert`/`update`/`set`/`where`/
  `case` forms this roadmap originally listed.  ADR 0034 Decision 1
  drops them: `case` and `where` duplicate the single expression
  sublanguage (ADR 0007) that ADR 0015 already pruned `filter` from,
  `set` and `update` pre-empt the mutability model ADR 0019 deferred,
  and `insert` is an effect in a pure lazy pipeline language.  Ingestion
  is a typed API and a CLI subcommand instead, which is what the line
  below this one always said.

## M5 - Streaming and reactive

Output: windowed, incrementally refreshed views over device streams.

- Design docs first: streaming windows (done: ADRs 0036-0041) and refresh
  (still to write).
- **The window half has landed.**  One `window` operation rather than a
  sliding/tumbling pair (tumbling is `stride == size`), `last`,
  window-closedness against a per-grain effective watermark, and `dense`
  over the window grid, so an interval in which an entity reported nothing
  is a row rather than an absence.  The ordered primitives these rest on
  (**`scan` and `prescan`**, the `desc` marker, and the bundled `series`
  module) landed earlier still, with ADR 0029's Stage 2 `formal/` work,
  since M5's window rollups needed something concrete to refer to.
- What remains: `on_change` / incremental refresh through the processing
  layer (the changelog, the plan IR, and the DBSP lowering,
  `docs/toolkit/04-processing-layer.md`), and with it the honest exit for
  the frontier window that ADR 0037 records as an open question.
  Refresh now waits behind M7's first slices: ADR 0045's write log is the
  changelog it will consume, prefix consistency is its correctness
  oracle, and a served workload is what measures whether full recompute
  is too slow, which is the evidence the refresh design has lacked.
- Per-window sampling inference (Exhaustive when the fleet is fully covered,
  Biased or Representative otherwise).  Waits on the sampling-qualifier ADR
  whose slot `docs/language/09-typing-reference.md` section 13 holds.
- The temporal and dependency typing rules, and temporal referential integrity
  (the "outlives" constraint), extending `docs/language/08-lineage.md`.

  The tie model's **tier 1 and tier 3 are enforced**: a scan demands a
  tie-free order key, discharged from a grading where the shape allows it (a
  key projected out of the key, ADR 0024's fact surviving `demote`) and by
  `assume { arranged }` otherwise, the way a reducing `map_bags` demands
  completeness.  One gap is recorded rather than closed: lexicographic
  **tuple keys** (tier 2) need a value-tuple type the checker does not have,
  and adding one collides with ADR 0030 Decision 2's tupled-lambda
  convention; scalar keys cover the whole shipped vocabulary, and when tier 2
  lands the grading lookup must extend to a tuple's whole component set.

## M6 - ML strategies and validation

Output: the type system catches the full bug-class catalogue the project
promises to prevent, and the leak-free predictive-maintenance pipeline
computes.

- Design doc first: ML signatures and validation.
- Taken ahead of order: destructuring a split pair so a side can be
  named (ADR 0047, accepted and implemented), and the reach
  fact (accepted and implemented) that separates
  confinement from disjointness, under which a lookup against a table's
  own statistic is leak-free exactly on splits aligned with the lookup
  key (ADR 0048, backed by `formal/Mensura/SelfLookup.lean`, and
  proved sound for every pipeline in `formal/Mensura/ReachSound.lean`,
  with the field-level part mechanized over named fields in
  `formal/Mensura/ReachFields.lean` for every operator, a `dense`
  population reached through a unit reference aside).  The
  learning operations consume it; their typing is still this
  milestone's design doc.  Its first consumer, named partitions whose
  declared flow every view in a part must respect, landed ahead of them
  (ADR 0050).
- Model signatures (`fit`, `predict`, `evaluate`) as typed primitives
  (`random_forest`, `arima`, `mixed_effects`, ...), each with its structural
  input requirements.
- Validation strategies (k-fold, stratified, temporal, grouped), each with a
  disjointness proof; feature/label separation via shapes and lineage;
  censoring via `is missing`.
- A showcase suite in which leakage, the wrong CV on temporal data, unit
  mismatch, and group leak are each a compile error.

## M7 - Serving, transport, and the integration demonstration (the North Star)

Output: a Mensura program runs as a service beside an existing industrial
IoT platform, consuming its telemetry and serving typed views, and the
end user's agent reaches those views, and derives new ones, over MCP; the
streaming predictive-maintenance service of the North Star runs on the
same footing once M5's refresh half and M6 land.

Design settled ahead of implementation:
`docs/decisions/0005-identity-and-authorization.md` (federated identity, a
unified `auth {}`, RBAC plus bounded ABAC),
`docs/decisions/0006-transport-agnostic-surface.md` (the core stays
wire-agnostic; deploy config owns transport selection), and
`docs/decisions/0045-serving-a-program.md` (accepted: what `mensura serve`
is).  Naming and wire translation are in
`docs/language/05-naming-and-casing.md`.

The milestone is cut into slices, each its own ADR, in the order a
deployment needs them.  Slices 7.1 to 7.3 are the **minimal functional
demonstration**; 7.4 to 7.6 extend it, and 7.6 is where the plan ends:
the service in the hands of the end user's agent.

- **7.1 Serve (ADR 0045).**  `mensura serve` runs `intake`, `read`, and
  `materializer` roles over a database reached by address, with every
  write serialized through a numbered log, views materialized at a log
  position (prefix consistency: a served view holds exactly what
  `mensura run` computes over writes `1..N`), reads that report their
  position and can wait for one, an HTTP projection (`POST /<name>` with
  JSON Lines, `GET /<name>`), static bearer tokens carrying ADR 0005
  identities and scopes, a Postgres backend beside embedded SQLite, and a
  schema guard that refuses a program its namespace was not created for.
  No language change.  Implemented over embedded SQLite in one process
  (`docs/toolkit/06-serving.md`), and that is what the first deployment
  runs on: the platform's broker host is a small virtual machine with
  no room for a database server, and a single instance over a file on
  its own volume fits beside the broker with margin.  The Postgres
  backend, with the roles separable across instances, is deferred until
  tenancy by namespace needs it (one namespace per participant, after
  7.3), together with a **backend-to-backend copy** from the SQLite file
  into Postgres: a copy at the storage level, never a re-ingestion
  through the intake, since the old rows sit below the closure floor and
  would be refused.
- **7.2 Deploy configuration and bundle (ADR 0046).**  The
  user-authored deploy configuration of ADR 0006 names a target and the
  surfaces each transport exposes; `mensura deploy` compiles it and the
  program into a self-contained folder (one serve configuration per
  role group, and a script that brings the system up).  A compose
  target first, and it is the one the demonstration deploys with: on a
  host shared with the platform's broker, the bundle must give each
  service a memory limit,
  so that memory pressure stops Mensura before the broker, and put the
  database file on its own volume, so that it cannot crowd out the
  broker's queue.  One cheap cloud target (a managed container runtime
  with a managed Postgres) comes later, with the Postgres backend.
  The compose target is implemented (`docs/toolkit/07-deploying.md`),
  with the toolchain image published from CI.
  Retention is the open question the first host forces: a reading per
  sensor per second fills a small disk in months, and Mensura has no
  mechanism yet for dropping rows below the closure floor (ADR 0045
  leaves even log retention open); the design belongs beside the copy
  tool of 7.1, before the deployment runs for long.  Typed schema migrations,
  guarded by the fingerprint 7.1 records, are the slice after the first
  deploy, so that a store change becomes a generated migration rather
  than a refusal.
- **7.3 The bridged demonstration.**  The platform side runs a thin
  bridge: a subscriber on one topic family of its broker that maps each
  payload to a name-keyed record and posts batches to 7.1's intake.  No
  Mensura transport work is needed, and that is the point: the
  demonstration exercises serve and deploy as shipped.  The program
  declares the device population as a store, the readings as a registry
  with dimensioned columns and a `lateness` contract matching the
  platform's documented delivery bound, and views the platform cannot
  compute honestly today: closed windows in which a device reported
  nothing, as final rows (`window`, `closed`, `dense`); per-window peaks;
  and a rate of change between consecutive readings.  The demonstration
  criterion:
  1. batches from live or replayed telemetry land, and the intake's
     rejections (a unit, a duplicate key, a late row) each name a real
     defect in the platform's data;
  2. the silent-window view is stable across re-reads and reruns, and a
     device removed from the replay appears in it rather than vanishing;
  3. editing a view redeploys with no migration, and editing the readings
     table is refused by the schema guard with a diagnostic naming the
     table.
  Designed in `docs/decisions/0049-the-bridged-demonstration.md`
  (accepted, Mensura side implemented), which restates the unit item of the first criterion: the
  bridge converts to base units, so the intake catches a wrong unit
  only once the payload contract declares one per column (7.4).
- **7.4 MQTT intake and provenance.**  The MQTT projection of `append`
  (ADR 0006's ingest direction): a `serve` instance subscribes to a
  broker itself and the topic-to-table mapping moves into the deploy
  configuration, retiring the bridge.  With it, the facts a row's lineage
  records about where it came from: MQTT does not tell a subscriber who
  published, so a row from a topic carries **channel provenance** under a
  `connector` identity (ADR 0005), and only a signed payload verified
  against a trust bundle earns a `device` identity.  This is also where
  ADR 0005's JWT and X.509/SVID verification replaces 7.1's static
  tokens; what was built on them survives, since a static token is the
  bundled-issuer case of the same identity.
- **7.5 The data-space projection.**  A data space standardizes how data
  is shared between organizations (a catalog, a contract negotiation with
  usage policies, a transfer, and verifiable participant identity) and
  says almost nothing checkable about *what* is shared: the asset's
  self-description is metadata someone typed.  Mensura's resolved schema
  already is a machine-checked self-description (units, key columns, the
  lateness contract, completeness by mechanism, lineage with
  device-versus-connector provenance), so the slice is an **export**, not
  a protocol implementation: `mensura describe` emits, from the resolved
  schema, an Asset Administration Shell submodel template (the shop-floor
  data model industrial data spaces have settled on, with semantic IDs
  and units per property) and a DCAT dataset entry per served table, with
  Mensura's facts attached where the target vocabulary has a slot and in
  the catalog entry where it does not.  The connector that speaks the
  Dataspace Protocol stays outside Mensura, in front of the `read` role,
  since connectors are heavy and the read projection is already the
  operation they call.  Tenancy is by deployment: one namespace per
  participant, which ADR 0045's namespaces give for free.  The credential
  kind this needs (a verifiable presentation under the Decentralized
  Claims Protocol) is one more issuer shape for ADR 0005's verifier.

  Background.  The data-space programme and its weighting of sovereignty
  and trust over pricing are documented in Otto and Jarke (2019),
  *Electronic Markets* 29(4), doi:10.1007/s12525-019-00362-x, framed as
  alliance-driven ecosystems in Jarke, Otto, and Ram (2019), *Business &
  Information Systems Engineering* 61(5),
  doi:10.1007/s12599-019-00614-2, and brought up to date for industry in
  Möller et al. (2024), *Industrial data ecosystems and data spaces*,
  *Electronic Markets*, doi:10.1007/s12525-024-00724-0; the design and
  deployment survey is Curry, Scerri, and Tuikka, eds. (2022), *Data
  Spaces: Design, Deployment and Future Directions*, Springer,
  doi:10.1007/978-3-030-98636-0.  What practitioners find hard is
  recorded in Hellmeier et al. (2023), *Implementing Data Sovereignty:
  Requirements and Challenges from Practice*, ARES,
  doi:10.1145/3600160.3604995; the connector landscape is in Gieß et al.
  (2024), *What Does it Take to Connect?*, HICSS,
  doi:10.24251/hicss.2024.511, and Dam et al. (2023), *A Survey of
  Dataspace Connector Implementations*, arXiv:2309.11282, which together
  are the evidence for keeping the connector outside Mensura.  The
  architecture the export targets, the Asset Administration Shell as
  data model beside a dataspace connector and OPC UA, is Neubauer et al.
  (2023), *Architecture for Manufacturing-X*, *Manufacturing Letters*,
  doi:10.1016/j.mfglet.2023.05.002; the semantic lifting of the AAS and
  its feasibility on constrained devices is Bader and Maleshkova (2019),
  *The Semantic Asset Administration Shell*, LNCS 11702,
  doi:10.1007/978-3-030-33220-4_12; and the slot the export fills for
  units is the IDTA data specification template for measurement units,
  *Specification of the Asset Administration Shell, Part 3b*,
  doi:10.62628/idta.01003-b-3.0.  That semantics is the gap a data space
  leaves open is Auer (2022), *Semantic Integration and
  Interoperability*, in *Designing Data Spaces*, Springer,
  doi:10.1007/978-3-030-93975-5_12.  Graded trust in what is shared,
  which 7.4's channel-versus-signed provenance maps onto, is Zimmer,
  Haber, and Kaneko (2025), *Levels of Assurance for Data
  Trustworthiness*, SCITEPRESS, doi:10.5220/0013461800003967.  An
  AAS-based predictive-maintenance model, the shape the North Star's
  output takes in that vocabulary, is Cavalieri and Salafia (2020),
  *Sensors* 20(21), doi:10.3390/s20216028.  The type-theoretic treatment
  of units, the property the export carries into the self-description,
  is Kennedy (1997), *Relational parametricity and units of measure*,
  POPL, doi:10.1145/263699.263761.  The Dataspace Protocol and the
  Decentralized Claims Protocol are Eclipse Dataspace Working Group
  specifications in the ISO/IEC PAS process as of late 2025, not yet
  approved standards; the export targets their published versions and
  tracks them.
- **7.6 The agent projection.**  The end user of the demonstration is
  not a dashboard but an agent: the director's assistant, connected to
  `mensura serve` over the Model Context Protocol (MCP).  ADR 0006 makes
  this one more projection of the one logical surface, with no language
  change: the `read` role gains an MCP endpoint, selected and bound in
  the deploy configuration, under the same bearer principals and
  `read:<name>` scopes as HTTP.  Nothing on the write or floor side is
  reachable through it.  The slice has two halves.

  The **thin half** is discovery and access.  The MCP exposes the
  program's self-description, the same resolved-schema export 7.5 feeds
  into AAS and DCAT, so the two slices share one core and the export
  gains an access section (DCAT's distribution) for free: what is
  served; each table's columns with their units, key, `kind`, lateness
  contract, and completeness facts; and, per live transport, how to
  fetch it.  Small views are read inline.  Large ones the agent
  downloads itself over `GET` into a file and analyses locally, which is
  why the MCP tells it how rather than paging rows through the protocol.
  Two items on the serve side are prerequisites: content negotiation on
  `read` (JSON Lines today; CSV, then Parquet, whose file metadata can
  carry the self-description so that a downloaded file describes
  itself), and a read at a fixed log position, so that several downloads
  the agent cross-references reflect one prefix of the log.  Tool and
  resource descriptions are generated from the schema, never from rows:
  data is untrusted input to the agent.

  The **derive half** is where the type system meets the agent.  A tool
  takes one `view` declaration in Mensura whose sources are served
  names, resolves it against the program, and either returns diagnostics
  with spans or evaluates it ephemerally at a position and returns the
  rows together with the resulting `Table<Qs, C>`: whether the view is
  complete, by mechanism or by assumption, its cardinality, its units.
  An `assume` is allowed and surfaced, so that a report says what it
  assumed.  Nothing is written; the evaluation runs on the `read` role
  under a timeout and a row bound, and a derived view may only read
  names its principal can.  This rests on an ephemeral evaluation path
  in the runtime (`eval_view` is already pure over in-memory sources;
  what is new is reaching a served view's evaluated table rather than
  its materialized rows, ADR 0042 decision 3), which `mensura repl`
  shares.  A derived view the user keeps becomes an edit to the program,
  which redeploys without migration (7.3's third criterion):
  exploration and service are the same text.  The MCP ships a condensed
  language reference and the worked examples as resources, since
  diagnostics are the feedback the agent learns the language from.

  The criterion: the director's agent, given a reader token and nothing
  else, lists what the service serves; explains a view's columns with
  their units and says whether the view is final; answers a question
  that needs a view the program does not declare by deriving it; and is
  refused by the compiler, with a diagnostic it can act on, when the
  derived view mixes units or reduces over an incomplete window without
  saying so.

  The thin half needs only 7.1 and a program with views, so it can start
  as soon as the demonstration runs; the execution order below places
  the slice last because it is where the plan ends, not because it waits
  on 7.4 and 7.5.

Still in M7, after the slices above: change-control annotations
(`@audited`, `@versioned`, `@auto`, `@allowcreate`), compile-time
permission-flow analysis and the `auth {}` surface, live views with
`on_change` refresh (after M5's refresh half), subscriptions and the
GraphQL projection, and `mensura test` over language and endpoint tests.

## Cross-cutting (continuous)

- **Tooling.**  `mensura lsp` (hover reveals the full `Table<Qs, C>` type:
  every qualifier and the content), `mensura fmt`, `mensura repl`, and
  `mensura migrate` (schema diffs first, data-migration scaffolding later).
  The LSP runs in parallel from about M1; typed feedback in an editor is the
  language's main user-facing claim, not a polish item.
- **Examples discipline.**  Worked examples live in `docs/examples/`, grow
  incrementally (one milestone's features at a time), and are kept compiling:
  each is exercised by a resolve/run test (as `committed_example_resolves` does
  for `college-stores.mensura`), so a milestone that breaks an example fails
  CI.  A college case study and a streaming fleet example are the running
  integration tests.
- **Diagnostics** are a feature, not polish; the error model gets its own
  toolkit design doc.
- **Benchmarks** against pandas/Polars/tidyverse on equivalent workloads, to
  feed the eventual paper.
- **Decision log.**  ADRs under `docs/decisions/` for any non-obvious choice
  made during implementation.

## Suggested execution order

```
M0 ──► M1 ──► M2 ──► M3 ──► M4 ──► M5 (windows) ──► M7.1 ──► M7.2 ──► M7.3
              │                                                          │
              └──► tooling (LSP, fmt, repl) in parallel from ~M1         │
                                                                         │
                     ┌───────────────────────────────────────────────────┘
                     ├──► M7.4 ──► M7.5 ──► M7.6
                     └──► M5 (refresh) ──► M6 ──► rest of M7
```

Units (M3) precede streaming (M5) because a window rollup is a rollup of
dimensioned quantities.  Serving (M7.1 to M7.3) moved ahead of M5's
refresh half and M6 when ADR 0045 was accepted: a deployment is what the
driving application needs next, incremental refresh is an optimization
nobody has measured, and a served workload is what will measure it.
Streaming precedes ML validation (M6) because the features are windowed;
M6 and the rest of M7 then put the whole typed pipeline behind endpoints.
The agent projection (M7.6) closes the demonstration chain: it is what
the served views are for, and its thin half may be pulled ahead of 7.4
and 7.5 the moment a program with views is running.

## Validation criterion

Every example in the book's Chapter 5 and the worked case studies in
`docs/examples/` transcribes to Mensura, and the docs say unambiguously whether
each type-checks.  The per-milestone must-accept / must-reject suite classifies
them correctly, and every `docs/examples/` file compiles.

## Open questions

1. **`assume` only, or also an `exploratory` mode?**  Recommendation: only
   `assume`, no mode.  Every relaxation is local, visible, and auditable.
2. **How much of the serving surface forks into a companion project?**  ADR
   0045 answers it for `serve`: a new crate in this workspace
   hosts the server, keeping `mensura-runtime` free of an HTTP stack, and
   the language stays usable without it.  The data-space connector (M7.5)
   is settled the same way: it never lives here.  Mensura exports a
   self-description, and the connector is a separate service.  The MCP
   projection (M7.6) follows `serve`: a crate of its own beside
   `mensura-serve`, so that the runtime stays free of both protocols.
3. **Decidability bounds of the qualifier hooks.**  The disjointness hook has a
   decidable fragment with an `assume` fallback (`08-lineage.md`); whether
   other `std` qualifiers stay inside a decidable fragment is open (ADR 0004).

The earlier open question on split-invariance for binary operations is closed
by the Lean formalization: `union` is total and split-safe, and the Tier A / Tier
B boundary is proved.
