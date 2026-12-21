# The MCP server

`mensura mcp` is a Model Context Protocol (MCP) server over stdio.  It
gives an agent what it needs to write Mensura: the language's own
documentation, the compiler as a tool it can call, and the facts the
compiler knows about every table and name.  This document specifies the
local server, and the facts layer it shares with the command line and
the language server.  The per-deployment agent projection of
`mensura serve` (`ROADMAP.md`, M7.6) is a forward reference that builds
on it.

## Why

No model has seen Mensura in training, and the language changes without
compatibility shims, so an agent writes it only from what it is given in
context.  Two things work: the book, and the compiler's diagnostics,
which are the feedback an agent learns the language from.  The server
packages both, at the version of the binary that serves them.

The third thing is the type.  A Mensura table's type carries facts the
program never prints: whether a view is complete, how many rows it has
per key, the units of its columns, which split its values depend on.
An agent that cannot see them can only guess why a program was
rejected.

The evidence that this helps is indirect but consistent:

- Prompting a model with the type and typing context a language server
  computes, including in a program that still has errors, reduces broken
  completions, and in an ablation type definitions were the most
  impactful context [1].  Feeding static analysis into decoding raises
  the rate at which generated code compiles, at every model size [2], and
  constraining decoding by the type system cuts compilation errors
  further [3].
- For a language the model has barely seen, the compiler is the
  strongest signal: on Idris, iterating on local compilation errors and
  failed tests solved 54 of 56 exercises against 22 at baseline, well
  above adding an error guide (30) or the reference manual (34) [4].
  The authors trace the gap to errors documentation cannot fix and a
  compiler pinpoints.
- On languages with almost no training data, few-shot examples beat
  retrieved documentation in most configurations and reduced syntax
  errors more [5], which is why the server serves the worked examples,
  not only the prose.

No study we know of isolates hover-style annotations for agents, so the
facts layer below is a design bet the benchmark can measure later.

An agent with a shell can already run `mensura check`.  The server adds
the documentation a page at a time, structured results, the facts, and
the same surface in clients that have no shell at all.

## Principles

1.  **A shell around existing functions.**  The server adds no
    analysis.  Checking is `resolve`, a run is `batch`
    (`08-batch-io.md`), a scaffold is `scaffold`, and the facts are the
    facts layer below.  What the server owns is argument decoding,
    result encoding, and the protocol, as the language server does
    (`02-lsp.md`).
2.  **One version.**  The documentation is embedded in the binary at
    build time, so the server never describes a language other than the
    one it checks.  Every result names the toolchain version.
3.  **Files or text.**  A program, and each table of a run, is given
    either as a `path` the server reads or as text.  A path saves an
    agent from sending its program on every call; text serves an agent
    with no files.  The server reads only the files it is named, and
    uses no network, clock, or environment.
4.  **Neutral content.**  The server serves the book and the worked
    examples as they are.  It adds no recipes or prompts of its own, so
    nothing it says is tuned to a task an agent is evaluated on.
5.  **No decision-record numbers in what an agent reads.**  Tool
    descriptions and results follow the rule for user-facing text.

## The facts layer

One function computes what the compiler knows about a program, and
three surfaces show it: `mensura check` and `mensura describe` on the
command line, hover and inlay hints in the language server, and the
server's `check`, `describe`, and `inspect` tools.  The layer lives in
`mensura-types`, next to the checker it reads.

It works on a program that does **not** check as well as on one that
does (Partway types, below): the program an agent needs facts about is
the one it is fixing.

It reports:

- **Every table** (store, registry, view): its kind; its key and
  columns, each with its type as written in Mensura (a dimensioned
  column as `temperature[real]`, an enum by name) and, for an
  attribute, whether it may be missing; its cardinality (one row per
  key, or a bag); whether it is complete, and how (below); for a
  registry, its `lateness` contracts (a bound on an `instant` in the
  largest of d, h, min, s, and ms that divides it, and in milliseconds,
  with the unit named, in the JSON); for a view, the part of a
  partition it is in, the splits its values depend on, whether its rows
  are final, and what it assumes (below).  A store
  lists its key and columns as declared.  A view lists its key in the
  order its pipeline gives it (its source's key, then each key column
  a stage adds), and its columns by name.  Storage and export put a
  view's key by name as well (`08-batch-io.md`).
- **Every view's stages**: the table type after each stage of its
  pipeline, with the stage's span, and what changed from the stage
  before: a column added or dropped, the key moved, a fact gained or
  lost.  A `group_by` stage also names the moves it stands for, as
  `demote a |> promote b`.  This is the view's equivalent of a proof
  state, read stage by stage.  It answers the question a rejection
  raises, "where did completeness go?", by pointing at the `demote`
  that cleared it.
- **How a table is complete.**  Read off the stages, not tracked by the
  checker.  Walking back from a view's result, the stage at which the
  fact last became true is its origin: a stage whose input lacked it, or
  a source.  A source that is a view continues into that view's own
  stages, so the origin is named where it is, in whichever view.  The
  origin is one of: one row per key (a store with one row per key, or a
  stage that leaves one row per key); a registry at its own key, by
  mechanism; `closed`; `dense`; or an `assume`, with its span.  After
  the origin come the steps that kept the fact while changing what it
  is about: a `dense` that completed the grid, and each key move, with
  what it moved over (the completed grid, an exhaustive axis, one row
  per key, or a fact at a coarser key).  A key move over a coarser key
  carries back a fact recorded where the table was last complete, so
  the walk goes on from there to that fact's origin.  A view that is
  not complete has no origin.  A reducing `map_bags` leaves one row per
  key, but its rows are only as good as the bags it folded, so the walk
  passes it and names where those bags became complete.
- **Whether a view's rows are final**: a rerun after more data arrives
  adds rows and changes none.  `closed` establishes it (closed windows
  are final) when the rows it closes only grow: a registry's, or a
  final view's, through stages that place or regroup rows without
  reading another table (`window`, `demote`, `promote`, `filter`,
  `flat_map`, `assume`).  It is kept by the stages that compute each
  row from a settled bag or row of the same key, `filter`, `flat_map`,
  `map_bags`, `promote`, and `assume`, and by `dense`, whose filled rows
  are stable under append for the same population.  Anything else ends
  it: a coarsening `demote` merges settled bags into one that still
  grows, and a `lookup` reads a table that may change.  The answer
  names the `closed` stage, or says the rows are not known to be final.
- **What a view assumes**: every `assume` in its stages and in the
  views it reads, through a source or a `lookup`, each with its claim
  and its position.  A report can then say what it assumed, whether or
  not the claim is the origin of the view's completeness.
- **Every name at a position**: what it refers to, where it is
  declared, and its type with the facts above.  A top-level name (a
  unit, store, registry, shape, enum, view, partition, import, or
  constant) is found among the program's declarations; a field after a
  `.` inside a stage, among the columns of the table the stage receives
  or gives.  A local binding (a lambda parameter, a `let` in a block) is
  not covered yet: that needs the resolver to record, for each name it
  resolves, the declaration it found, and the language server's
  go-to-definition will read the same index.

In the JSON, a table's `complete_by` is the list of steps, origin
first, each an object with `by` (`"one row per key"`, `"registry"`,
`"closed"`, `"dense"`, `"assume"`, `"key move"`, or `"stage"` for any
other stage); a step at a stage has the stage's `text`, its `view`, and
its position, a step at a source has its `table`, and a key move has
`over` (`"grid"`, `"exhaustive axis"`, `"one row per key"`, `"coarser
key"`) when it moved over something.  The list is empty when the table
is not complete.  A view also has `final`, a boolean, with `final_by`,
the `closed` step or `null`, and `assumes`, a list of steps.

`resolve` computes the table types today and keeps only a view's columns
and cardinality.  The layer's first step is to keep each view's checked
type and its stage types on the resolved view.  The table part of this
export is also the core of M7.5's self-description and M7.6's
discovery, so its shape is fixed here and extended there.

## Partway types

A pipeline is checked stage by stage, and today the first stage that
fails ends the view: its error is reported, and every type computed
before it is thrown away.  Those types are what the author of the
pipeline needs most, human or agent.  A "needs completeness" error says
what is missing; the type that reached the failing stage says what the
table was, and the stages before it say where the fact was lost.  The
checker therefore keeps them.

1.  **The checker records a trace as it goes.**  Each stage appends its
    span and its output type to the view's trace, so a view that fails
    at stage *n* still has the types after stages 1 to *n - 1*.  The
    trace is kept on success and on failure alike.
2.  **Every stage error carries the type that reached it.**  The first
    error of a failing stage gains a note, at the stage that produced its
    input, with that table's key, columns, cardinality, and completeness;
    when the stage lacks completeness, the note says where the table
    stopped having it, or a second note points there when that is
    further back, and names the key columns that stage moved out of the
    key when that is how it lost the fact:

    ```
    error: a reducing `map_bags` needs completeness over the current key ...
      --> counts.mensura:13:15
    note: `map_bags` receives this table: key (machine_id: text), columns
          (temperature: real, taken_at: instant), a bag per key, not
          complete; it stopped being complete at this stage: `demote`
          moved `taken_at` out of the key, ...
      --> counts.mensura:12:15
    ```

    This is the default in `mensura check`, not an option: the note is
    short, and it is the part of the error that says where to look.
3.  **A failed obligation does not end the trace.**  When a stage fails
    only because its input lacks a fact (completeness for a reducer,
    tie-freedom for an order), its output type is still determined: it
    is the output the stage has when the fact is granted.  On a failure,
    the checker checks the stage again with each fact its input lacks
    granted, the fewest first; if one passes, it reports the original
    error and continues with that output, the stage marked as resting on
    the unmet facts, so the stages after it keep their types and further
    errors.  A stage no granted fact lets through (an unknown column, a
    type mismatch) ends the trace, and its later stages are recorded as
    not checked.  This follows the principle of a language server that
    always has a meaningful partial program to report on [1].
4.  **Every surface shows the trace.**  `mensura describe --stages` and
    the `describe` tool print it for each view, a failed view included,
    marked at the failing stage; `inspect` at a position inside a
    pipeline gives the type at that stage; the language server shows the
    type after each stage as an inlay hint beside its `|>`.

Reporting each stage as what changed from the one before keeps the trace
short; the full type at a stage is one `inspect` away.

## The command line

- **`mensura check <file>`** adds the note of Partway types (2) to every
  stage error.  `--json` prints the diagnostics as JSON, each with its
  message, its start and end as line and column, and its notes.  The
  trace of a failing view is `describe`'s, not repeated per diagnostic.
- **`mensura describe <file> [name...]`** prints the facts of every
  table, or of the named ones, as text.  `--stages` adds each view's
  trace, and `--json` prints the same data as JSON.  It describes a
  program that does not check as far as the checker got, and exits
  nonzero with the diagnostics.

## Architecture

```
crates/mensura-types    the facts layer (with the checker)
crates/mensura-mcp      the server: tools, resources, protocol
  tools                 functions: arguments -> result
  docs                  the embedded book and examples, and their index
  server                MCP over stdio, mapping tools and resources
crates/mensura-cli      `mensura mcp` calls mensura_mcp::run_stdio();
                        `check --json` and `describe` call the facts layer
```

The tools are plain functions over plain values, kept apart from the
protocol layer, so `mensura serve` can mount the same tools in M7.6 and
a test can call them directly.

**Protocol library.**  `rmcp`, the official Rust SDK (Apache-2.0, which
`deny.toml` allows).  It is async, over `tokio`, which the workspace
already uses for `serve`, and it speaks both stdio and HTTP, so M7.6
mounts the same server.  The alternative, a synchronous JSON-RPC loop
like the language server's, is less code today but would be rewritten
for HTTP.

## Tools

Each tool returns a short text summary for the model and the same
result as structured content.  The structured content has no declared
output schema yet: it is the facts layer's JSON, which `mensura
describe --json` prints too, and a schema waits until that shape
settles with the agent projection of M7.6.  Positions are
1-based line and column, columns in Unicode scalar values.  A program
argument is `path` or `source`, exactly one.

### `check`

Typecheck a program.

- Arguments: the program.
- Result: `ok`; `diagnostics`, as `mensura check --json` gives them,
  each stage error with the type that reached it and its view's trace;
  and `rendered`, the diagnostics as `mensura check` prints them, with
  the source line, caret, and notes, since that form is what an agent
  reads best.

This is the tool the loop turns on: write, check, fix.

### `describe`

The facts of every table in a program, as far as the checker got.

- Arguments: the program; optionally `names`, the tables to describe,
  and `stages`, whether to include each view's stages.
- Result: the tables part of the facts layer, as
  `mensura describe --json` gives it.

### `inspect`

The facts of one name.

- Arguments: the program, and either a `line` and `column` or a
  `name` (a declaration, `table.column`, or `module.member` of an
  imported module).
- Result: what the name refers to, where it is declared (with the
  declaration's line), and its type and facts.  A member of a bundled
  module comes with its definition and the first sentence of its
  comment.  At a position inside a pipeline, the result also gives the
  table type entering and leaving the enclosing stage, in a view that
  fails as well as one that checks.  A label in a record literal names
  a column the stage gives, not one it receives.

`inspect` is what an agent calls on a diagnostic's position: the
diagnostic says what is wrong, and `inspect` shows the facts at that
point.

### `run`

Run a program over small tables.

- Arguments: the program; `tables`, a map from each store or registry
  name to its rows, each a `path` to a CSV file or CSV text with a
  header; optionally `bindings`, the text of a bindings file such as
  `scaffold` returns; optionally `views`, the views to return (all by
  default), and `max_rows`, per table (default 100).
- Result: per view, its rows as CSV text, the number of rows, and
  whether the text was cut at `max_rows`; the load errors, if any, each
  naming the table, the row, and the field; and the outputs dropped by a
  value too large or a `lookup_total` with no match, each with its
  reason.

Without `bindings`, the tables are bound by header, as `mensura run
--data` binds them; with them, as `mensura run --load` does, except
that each store reads the rows `tables` gives for it whatever file its
entry names, as `--bind` rebinds one.  A store the bindings load must
have rows in `tables`, a header alone if it is empty.  The bindings are
needed when `scaffold` says so: for a store keyed by the record's
position, or a header that does not name its field.  The run is over
the in-memory `batch` (`08-batch-io.md`), so it writes nothing.  A
program that does not check is not run: the result is its
diagnostics, as `check` gives them.
A run that exceeds a time limit (10 s by default) is abandoned with an
error.  `batch` cannot be interrupted, so the server runs it on a worker
thread and stops waiting for it; the thread ends when the run does.

### `scaffold`

Store declarations from data, in the two steps of `mensura scaffold`
(`08-batch-io.md`, "Scaffolding a program").

- Arguments: `tables`, a map from a file name to a `path` or CSV text,
  each with, on the second call, what the file means: `key` (columns)
  or `by_position`, `rows` (`"one"` or `"several"`), `complete`, and
  optionally `unit`.
- Result, without the decisions: each file's profile, and the
  decisions to give.  Each column of the structured profile carries
  its `field` and its `header` as the file spells it.  With them, for
  every table: the declarations, and the bindings when `run` needs them
  (a position key, a header that does not name its field).  A table
  with some decisions but not all, or an answer the data refutes, is
  refused with the reason.
- The description and the decisions it asks for say what each wrong
  key loses, as `mensura scaffold` does (`08-batch-io.md`, "The
  decisions"): a position key never catches a duplicated or
  conflicting row, a key missing a column rejects fine rows, and a key
  with a column that does not identify never catches a conflict.

A first version drafted every store keyed by position, with no
decisions.  On ten DABench questions with Haiku and five runs each, 39
of 50 programs kept that key, none declared `attr*` or a `registry`,
and 17 changed their output silently when a key or a record was
repeated; the same questions with the documentation in the prompt and
no `scaffold` gave 8 `attr*` stores and a registry.  The tool now asks.

### `docs_search` and `docs_read`

The book, a page at a time.

- `docs_search`: a query; returns the matching pages and sections, each
  with its path, its title, and the lines that matched.
- `docs_read`: a page path, optionally with a section anchor; returns
  the page as Markdown, with every included example inlined.

Search is a plain word match over the embedded pages, ranked by headings
first.  The book is small enough that nothing more is needed, and a
plain match is predictable.

Docs are tools as well as resources (below), because many clients show
resources to the user but not to the model.

## Resources

| URI | Content |
| --- | --- |
| `mensura://reference` | `book/src/reference/syntax.md`, examples inlined |
| `mensura://book/<path>` | a book page, examples inlined |
| `mensura://examples/<name>` | a worked example from `book/src/examples/` |
| `mensura://errors` | the book's error sections, in one page |

The reference is the page to read first: it lists every form of the
language and links to the pages that explain each one.  The errors page
is collected at build time from the sections headed "Errors you may
see" or "Reading the errors", so it grows with the book and needs no
separate upkeep.  Four pages have one today (missing values, lookups,
partitions, finality); a diagnostics section on every page that emits
errors is a book gap the server makes more visible, not one it fills.

## Instructions

The server's `instructions`, which a client gives the model when it
connects, say how to work with it, in a few lines: read
`mensura://reference` (or `docs_read` it) before writing; `check` every
change and act on the diagnostics, which say what to write; `inspect`
the position a diagnostic names; `describe` a view to confirm its key,
units, and completeness; `run` it on a few rows before trusting it.
They also say what a table's key gives up when it is wrong, since an
agent may declare a table by hand without calling `scaffold`: a
position key or a keyless bag (an `attr*` table of a unit with no
fields) never catches a duplicated or conflicting row.  They are
written as the book is written, for anyone learning the language, and
name no task.

## Embedding the documentation

A build script reads `book/src/` and `book/src/examples/`, resolves the
`{{#include ...}}` directives the book uses, collects the error
sections, and writes one generated module of page records (path, title,
section anchors, text).  The book is about 600 KiB of source, which the
binary carries without concern.  A test checks that every page in
`book/src/SUMMARY.md` is embedded, so a page added to the book cannot be
missing from the server.

## Order of work

1.  The stage trace in the checker, kept on success and failure, and
    the note on every stage error (Partway types, 1 and 2).
2.  Continuing past a failed obligation (Partway types, 3).
3.  The facts layer's tables part, `mensura describe`, and
    `mensura check --json`.
4.  `mensura-mcp` with `check`, `describe`, the docs, and the resources.
5.  `inspect`, and the language server's hover and inlay hints on it.
    The resolver's name index, for local bindings and go-to-definition,
    follows.
6.  `run` and `scaffold`.

Each step is usable on its own, and the first three help a person at the
command line as much as an agent.

## Testing

- The facts layer is tested where the checker is: a stage that clears
  completeness shows the loss at that stage, each origin of completeness
  is reported as itself, a failing view keeps the types before its
  failing stage, and a failed obligation leaves the stages after it
  typed.  Rows in the module's `(src, needle)` style, over the text
  output.
- Each tool is a function, tested directly: a program that checks, one
  that does not (with its diagnostic's position), an `inspect` of a
  column and of a view, a `run` with a load error, a dropped output, and
  a cut at `max_rows`, and a `path` and a `source` giving the same
  result.
- One protocol test drives the stdio server through `initialize`,
  `tools/list`, a `check` call, and a `resources/read`.
- The examples the server embeds are the book's, which the book build
  already checks, so the server adds no examples of its own to keep
  passing.

## Forward references

- **The agent projection of `mensura serve`** (M7.6).  The read role
  mounts these tools beside the served tables: `describe` over the
  served program, and `run` over served views at a log position instead
  of given tables.
- **A hosted instance** for clients that cannot start a local process.
  Not designed here; it would take text only, since it has no files of
  the agent's to read.
- **Editing help.**  Completion and formatting, shared with the language
  server, once those exist.

## Open questions

- **A view that reads a failing view.**  Its sources then have a type
  resting on an unmet obligation.  Checking it against that type
  reports its own errors too, at the cost of errors that may vanish once
  the first is fixed; whether to show them or only point at the source
  is left to use.

## References

1.  A. Blinn, X. Li, J. H. Kim, and C. Omar.  Statically contextualizing
    large language models with typed holes.  *Proceedings of the ACM on
    Programming Languages* 8(OOPSLA2), article 288, 2024.
    doi: 10.1145/3689728.
2.  L. A. Agrawal, A. Kanade, N. Goyal, S. K. Lahiri, and S. K.
    Rajamani.  Monitor-guided decoding of code LMs with static analysis
    of repository context.  In *Advances in Neural Information
    Processing Systems 36 (NeurIPS 2023)*, 2023.
    doi: 10.52202/075280-1401.  arXiv: 2306.10763.
3.  N. Mündler, J. He, H. Wang, K. Sen, D. Song, and M. Vechev.
    Type-constrained code generation with language models.
    *Proceedings of the ACM on Programming Languages* 9(PLDI), 2025.
    doi: 10.1145/3729274.
4.  M. Li and B. Krishnamachari.  Compiler-guided inference-time
    adaptation: improving GPT-5 programming performance in Idris.  In
    *IEEE SoutheastCon 2026*, 2026.
    doi: 10.1109/SoutheastCon63549.2026.11476670.  arXiv: 2602.11481.
5.  A. Giagnorio, A. Martin-Lopez, and G. Bavota.  No resource, no
    benchmarks, no problem?  Evaluating and improving LLMs for code
    generation in no-resource languages.  *IEEE Transactions on Software
    Engineering*, 2026.  doi: 10.1109/TSE.2026.3703553.
    arXiv: 2606.16827.
