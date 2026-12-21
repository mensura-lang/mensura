# The MCP server

`mensura mcp` is a Model Context Protocol (MCP) server over stdio.  It
gives an agent what it needs to write Mensura: the language's own
documentation, and the compiler as a tool it can call.  This document
specifies the local server.  A hosted instance of the same server, and
the per-deployment agent projection of `mensura serve`
(`ROADMAP.md`, M7.6), are forward references that build on it.

## Why

No model has seen Mensura in training, and the language changes without
compatibility shims, so an agent writes it only from what it is given in
context.  Two things work: the book, and the compiler's diagnostics,
which are the feedback an agent learns the language from.  The server
packages both, at the version of the binary that serves them.

An agent with a shell can already run `mensura check`.  The server adds
what a shell does not:

- the documentation, searchable and readable a page at a time, so an
  agent pulls the page it needs instead of the whole book;
- structured results: diagnostics with positions, and the type of each
  table, including the facts a program never prints (whether a view is
  complete, its cardinality, its units);
- a run over data given inline, with no files to write;
- the same surface in clients that have no shell at all.

## Principles

1.  **A shell around existing functions.**  The server adds no
    analysis.  Checking is `resolve`, a run is `batch`
    (`08-batch-io.md`), a scaffold is `scaffold`.  What the server owns
    is argument decoding, result encoding, and the protocol, as the
    language server does (`02-lsp.md`).
2.  **One version.**  The documentation is embedded in the binary at
    build time, so the server never describes a language other than the
    one it checks.  Every result names the toolchain version.
3.  **Text in, text out.**  Tools take source text and data text, never
    paths, and read no filesystem, network, clock, or environment.  The
    local server and a hosted one are then the same server, and a call's
    result depends on its arguments only.
4.  **Neutral content.**  The server serves the book and the worked
    examples as they are.  It adds no recipes or prompts of its own, so
    nothing it says is tuned to a task an agent is evaluated on.
5.  **No decision-record numbers in what an agent reads.**  Tool
    descriptions and results follow the rule for user-facing text.

## Architecture

```
crates/mensura-mcp      the server: tools, resources, protocol
  tools                 pure functions: arguments -> result
  docs                  the embedded book and examples, and their index
  server                MCP over stdio, mapping tools and resources
crates/mensura-cli      `mensura mcp` calls mensura_mcp::run_stdio()
```

The tools are plain functions over plain values, kept apart from the
protocol layer, so `mensura serve` can mount the same tools over HTTP in
M7.6 and a test can call them directly.

**Protocol library.**  `rmcp`, the official Rust SDK (Apache-2.0, which
`deny.toml` allows).  It is async, over
`tokio`, which the workspace already uses for `serve`, and it speaks
both stdio and the streamable HTTP transport, so M7.6 and a hosted
instance reuse it.  The alternative, a synchronous JSON-RPC loop like
the language server's, is less code today but would be rewritten for
HTTP.

## Tools

Each tool returns a short text summary for the model and the same
result as structured content, with an output schema.  Positions are
1-based line and column, columns in Unicode scalar values.

### `check`

Typecheck a program.

- Arguments: `source`, the program text.
- Result: `ok`; `diagnostics`, each with `message`, `line`, `column`,
  `end_line`, `end_column`, and `notes` (the same notes `mensura check`
  prints); and `rendered`, the diagnostics as `mensura check` prints
  them, with the source line and caret, since that form is what an agent
  reads best.

This is the tool the loop turns on: write, check, fix.

### `describe`

The type of every table in a program that checks.

- Arguments: `source`; optionally `names`, the tables to describe.
- Result, per store, registry, and view:
  - `kind`: `store`, `registry`, or `view`;
  - `key` and `columns`, each with its type as written in Mensura (a
    dimensioned column as `temperature[real]`, an enum by name) and,
    for an attribute, whether it may be missing;
  - `cardinality`: one row per key, or a bag;
  - `complete`: whether every group at the current key is whole;
  - for a registry, its `lateness` contracts.

The type is what tells an agent why a program checks: that a view is a
bag where it expected one row per key, or is complete only because an
`assume` says so.  It is read off the checker's table type, which
`resolve` computes and then drops: the resolved program keeps a view's
columns and cardinality only.  The first implementation step is to keep
the view's checked table type on the resolved view.  The same export is
the core of M7.5's self-description and M7.6's discovery, so its shape is
fixed here and extended there.

### `run`

Run a program over small tables given inline.

- Arguments: `source`; `tables`, a map from each store or registry
  name to its rows as CSV text with a header; optionally `views`, the
  views to return (all by default), and `max_rows`, per table (default
  100).
- Result: per view, its rows as CSV text, the number of rows, and
  whether the text was cut at `max_rows`; the load errors, if any, each
  naming the table, the row, and the field; and the outputs dropped by
  a value too large or a `lookup_total` with no match, each with its
  reason.

The files are named for their stores and bound by header, as
`mensura run --data` binds them, over the in-memory `batch`
(`08-batch-io.md`), so a run reads and writes nothing.  Limits: the
total input is capped (1 MiB by default), and a run that exceeds a time
limit (10 s by default) is abandoned with an error.  `batch` cannot be
interrupted, so the server runs it on a worker thread and stops waiting
for it; the thread ends when the run does.

### `scaffold`

Draft store declarations from data.

- Arguments: `tables`, a map from a file name to CSV text.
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
change and act on the diagnostics, which say what to write; `describe`
a view to confirm its key, units, and completeness; `run` it on a few
rows before trusting it.  They are written as the book is written, for
anyone learning the language, and name no task.

## Embedding the documentation

A build script reads `book/src/` and `book/src/examples/`, resolves the
`{{#include ...}}` directives the book uses, collects the error
sections, and writes one generated module of page records (path, title,
section anchors, text).  The book is about 600 KiB of source, which the
binary carries without concern.  A test checks that every page in
`book/src/SUMMARY.md` is embedded, so a page added to the book cannot be
missing from the server.

## Testing

- Each tool is a function, tested directly: a program that checks, one
  that does not (with its diagnostic's position), a `describe` of a
  registry and of a view needing completeness, a `run` with a load
  error, a dropped output, and a cut at `max_rows`.
- One protocol test drives the stdio server through `initialize`,
  `tools/list`, a `check` call, and a `resources/read`.
- The examples the server embeds are the book's, which the book build
  already checks, so the server adds no examples of its own to keep
  passing.

## Forward references

- **A hosted instance.**  The same server over streamable HTTP for
  clients that cannot start a local process.  Stateless, with `run`
  sandboxed and rate limited; `check`, `describe`, `scaffold`, and the
  docs are cheap.  Its own design document, with hosting and limits.
- **The agent projection of `mensura serve`** (M7.6).  The read role
  mounts these tools beside the served tables: `describe` over the
  served program, and `run` over served views at a log position instead
  of inline tables.
- **Editing help.**  Formatting, and hover and completion shared with
  the language server, once those exist.

## Open questions

- **Path arguments for the local server.**  A local agent has the
  program in a file, and sending its text costs tokens on every call.
  An optional `path` would read it, at the cost of principle 3 and of a
  difference from the hosted server.
- **How a table is complete.**  `describe` reports whether a table is
  complete, not why: by mechanism (a registry, `closed`, `dense`) or by
  an `assume`.  M7.6 asks for the distinction, so that a report says
  what it assumed; the checker does not track it yet.
- **Which version an agent learned.**  Results name the toolchain
  version.  Whether the book should also say which version each page
  describes, for an agent that read a page in one session and checks in
  the next, is left to the book.
