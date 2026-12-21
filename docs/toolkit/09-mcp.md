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
rejected.  The evidence that this helps is indirect but consistent:
giving a model the types and typing context a language server computes
improves what it writes (Blinn et al., "Statically Contextualizing Large
Language Models with Typed Holes", OOPSLA 2024; Agrawal et al.,
"Monitor-Guided Decoding of Code LMs with Static Analysis of Repository
Context", NeurIPS 2023), and for a language a model has not seen,
compiler feedback with a manual of its errors is what moves results
(Li and Krishnamachari, "Compiler-Guided Inference-Time Adaptation:
Improving GPT-5 Programming Performance in Idris", 2026).  No study we
know of isolates hover-style annotations for agents, so this is a
design bet the benchmark can measure later.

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

One function computes what the compiler knows about a checked program,
and three surfaces show it: `mensura describe` and `mensura check
--json` on the command line, hover in the language server, and the
server's `describe` and `inspect` tools.  The layer lives in
`mensura-types`, next to the checker it reads.

It reports, for a program that checks:

- **Every table** (store, registry, view): its kind; its key and
  columns, each with its type as written in Mensura (a dimensioned
  column as `temperature[real]`, an enum by name) and, for an
  attribute, whether it may be missing; its cardinality (one row per
  key, or a bag); whether it is complete, and how (below); for a
  registry, its `lateness` contracts; for a view, the part of a
  partition it is in, and the splits its values depend on.
- **Every view's stages**: the table type after each stage of its
  pipeline, with the stage's span, and what changed from the stage
  before: a column added or dropped, the key moved, a fact gained or
  lost.  This is the view's equivalent of a proof state, read stage by
  stage.  It answers the question a rejection raises, "where did
  completeness go?", by pointing at the `demote` that cleared it.
- **How a table is complete.**  Read off the stages, not tracked by the
  checker: the stage at which the fact last became true is its origin.
  The answer is one of: one row per key; a registry at its own key; an
  `assume`, with its span; `closed`; a completed grid or an exhaustive
  axis; or a claim at a coarser key carried back to it.  A report can
  then say what it assumed.
- **Every name at a position**: what it refers to (a unit, store,
  registry, view, column, enum, function, or local binding), where it is
  declared, and its type with the facts above.  This needs the resolver
  to record, for each name it resolves, the declaration it found; the
  language server's go-to-definition will read the same index.

`resolve` computes the table types today and keeps only a view's columns
and cardinality.  The layer's first step is to keep each view's checked
type and its stage types on the resolved view.  The table part of this
export is also the core of M7.5's self-description and M7.6's
discovery, so its shape is fixed here and extended there.

## The command line

- **`mensura check <file> --json`** prints the diagnostics as JSON, each
  with its message, its start and end as line and column, and its
  notes.  Without `--json`, nothing changes.
- **`mensura describe <file> [name...]`** prints the facts of every
  table, or of the named ones, as text.  `--stages` adds each view's
  stages, and `--json` prints the same data as JSON.  It exits nonzero,
  with the diagnostics, when the program does not check.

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
result as structured content, with an output schema.  Positions are
1-based line and column, columns in Unicode scalar values.  A program
argument is `path` or `source`, exactly one.

### `check`

Typecheck a program.

- Arguments: the program.
- Result: `ok`; `diagnostics`, as `mensura check --json` gives them;
  and `rendered`, the diagnostics as `mensura check` prints them, with
  the source line and caret, since that form is what an agent reads
  best.

This is the tool the loop turns on: write, check, fix.

### `describe`

The facts of every table in a program that checks.

- Arguments: the program; optionally `names`, the tables to describe,
  and `stages`, whether to include each view's stages.
- Result: the tables part of the facts layer, as
  `mensura describe --json` gives it.

### `inspect`

The facts of one name.

- Arguments: the program, and either a `line` and `column` or a
  `name` (a table, or `table.column`).
- Result: what the name refers to, where it is declared (with the
  declaration's line), and its type and facts.  At a position inside a
  view, the result also gives the table type after the enclosing stage.

`inspect` is what an agent calls on a diagnostic's position: the
diagnostic says what is wrong, and `inspect` shows the facts at that
point.

### `run`

Run a program over small tables.

- Arguments: the program; `tables`, a map from each store or registry
  name to its rows, each a `path` to a CSV file or CSV text with a
  header; optionally `views`, the views to return (all by default), and
  `max_rows`, per table (default 100).
- Result: per view, its rows as CSV text, the number of rows, and
  whether the text was cut at `max_rows`; the load errors, if any, each
  naming the table, the row, and the field; and the outputs dropped by a
  value too large or a `lookup_total` with no match, each with its
  reason.

The tables are bound by header, as `mensura run --data` binds them,
over the in-memory `batch` (`08-batch-io.md`), so a run writes nothing.
A run that exceeds a time limit (10 s by default) is abandoned with an
error.  `batch` cannot be interrupted, so the server runs it on a worker
thread and stops waiting for it; the thread ends when the run does.

### `scaffold`

Draft store declarations from data.

- Arguments: `tables`, a map from a file name to a `path` or CSV text.
- Result: the program text `mensura scaffold` prints for those files.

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
separate upkeep.  Three pages have one today (missing values, lookups,
partitions); a diagnostics section on every page that emits errors is a
book gap the server makes more visible, not one it fills.

## Instructions

The server's `instructions`, which a client gives the model when it
connects, say how to work with it, in a few lines: read
`mensura://reference` (or `docs_read` it) before writing; `check` every
change and act on the diagnostics, which say what to write; `inspect`
the position a diagnostic names; `describe` a view to confirm its key,
units, and completeness; `run` it on a few rows before trusting it.
They are written as the book is written, for anyone learning the
language, and name no task.

## Embedding the documentation

A build script reads `book/src/` and `book/src/examples/`, resolves the
`{{#include ...}}` directives the book uses, collects the error
sections, and writes one generated module of page records (path, title,
section anchors, text).  The book is about 600 KiB of source, which the
binary carries without concern.  A test checks that every page in
`book/src/SUMMARY.md` is embedded, so a page added to the book cannot be
missing from the server.

## Order of work

1.  Keep each view's checked type and stage types on the resolved view.
2.  The facts layer's tables part, `mensura describe`, and
    `mensura check --json`.
3.  `mensura-mcp` with `check`, `describe`, the docs, and the resources.
4.  The resolver's name index, `inspect`, and language-server hover on
    it.
5.  `run` and `scaffold`.

Each step is usable on its own, and the first two help a person at the
command line as much as an agent.

## Testing

- The facts layer is tested where the checker is: a stage that clears
  completeness shows the loss at that stage, and each origin of
  completeness is reported as itself.  Rows in the module's
  `(src, needle)` style, over the text output.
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

- **The size of a stage trace.**  A long view has many stages, and most
  change little.  Reporting only what changed at each stage keeps it
  short; whether the full type at each stage is ever needed is left to
  use.
- **Facts of a program that does not check.**  The facts layer needs a
  checked program.  A view that fails at one stage still has types up to
  that stage, which is exactly what an agent fixing it wants; reporting
  them needs the checker to keep the stages it reached.
