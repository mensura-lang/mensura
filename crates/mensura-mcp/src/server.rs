//! The MCP mapping: each tool of [`crate::tools`] as an MCP tool, and the
//! book as resources.

use rmcp::handler::server::router::tool::ToolRouter;
use rmcp::handler::server::wrapper::Parameters;
use rmcp::model::{
    CallToolResult, ContentBlock, Implementation, ListResourcesResult, PaginatedRequestParams,
    ReadResourceRequestParams, ReadResourceResponse, ReadResourceResult, Resource,
    ResourceContents, ServerCapabilities, ServerConfig,
};
use rmcp::schemars::{self, JsonSchema};
use rmcp::service::RequestContext;
use rmcp::{ErrorData, RoleServer, ServerHandler, tool, tool_handler, tool_router};
use serde::Deserialize;

use crate::docs;
use mensura_runtime::batch::Rows;

use crate::tools::{self, Output, Program, Refusal};

/// What a client gives the model when it connects.
pub const INSTRUCTIONS: &str = "\
Mensura is a statically typed language for data, whose types track facts \
such as whether each key's rows are all there.  No model has seen it in \
training, so write it from what this server gives you.

- Read `mensura://reference` (or `docs_read` with path `reference/syntax.md`) \
before writing: it lists every form of the language and links to the pages \
that explain each one.  `docs_search` finds the page for a topic.
- `check` every change, and act on the diagnostics: they say what to write.  \
A pipeline error notes the table its stage received.
- `inspect` the position a diagnostic names: it shows the table the stage \
there receives and gives, and what each name there is.
- `describe` a view to confirm its key, columns, rows per key, and \
completeness; with `stages`, it shows the table after each stage, also for a \
view that does not check.
- `run` a program that checks over a few rows to see its views' values.  \
For data you have as CSV, `scaffold` shows what each file holds; call it \
again with what the file means to get its store.
- A table's key, in `scaffold` or written by hand, is the columns that \
identify what a row is about, all of them and only them.  A position key, or \
`attr*` over a unit with no fields, never catches a duplicated or conflicting \
row; a key missing a column rejects rows that are fine; a key with a column \
that does not identify splits a conflict into two entities, so it is never \
caught.

Give a program as `path`, a file to read, or as `source`, its text.";

#[derive(Debug, Deserialize, JsonSchema)]
pub struct CheckArgs {
    /// A Mensura source file to read.  Give this or `source`.
    pub path: Option<String>,
    /// The program text.  Give this or `path`.
    pub source: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct DescribeArgs {
    /// A Mensura source file to read.  Give this or `source`.
    pub path: Option<String>,
    /// The program text.  Give this or `path`.
    pub source: Option<String>,
    /// The stores, registries, and views to describe; every one when absent.
    pub names: Option<Vec<String>>,
    /// Include each view's stages: the table after each stage.
    pub stages: Option<bool>,
}

/// A CSV table with a header row: a file to read, or its text.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct TableArg {
    /// A CSV file to read.  Give this or `csv`.
    pub path: Option<String>,
    /// The CSV text.  Give this or `path`.
    pub csv: Option<String>,
}

impl TableArg {
    fn into_csv(self, name: &str) -> Result<tools::Csv, Refusal> {
        match (self.path, self.csv) {
            (Some(path), None) => Ok(tools::Csv::Path(path)),
            (None, Some(text)) => Ok(tools::Csv::Text(text)),
            _ => Err(Refusal(format!(
                "`{name}`: give exactly one of `path` (a CSV file) or `csv` (its text)"
            ))),
        }
    }
}

fn tables(
    args: std::collections::BTreeMap<String, TableArg>,
) -> Result<std::collections::BTreeMap<String, tools::Csv>, Refusal> {
    args.into_iter()
        .map(|(name, t)| t.into_csv(&name).map(|csv| (name, csv)))
        .collect()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct RunArgs {
    /// A Mensura source file to read.  Give this or `source`.
    pub path: Option<String>,
    /// The program text.  Give this or `path`.
    pub source: Option<String>,
    /// The rows of each store and registry, by its name.
    pub tables: std::collections::BTreeMap<String, TableArg>,
    /// The bindings `scaffold` returned, as TOML text.  Without them, each
    /// field reads the CSV column whose header is its name.
    pub bindings: Option<String>,
    /// The views to return; every view when absent.
    pub views: Option<Vec<String>>,
    /// The most rows returned per view; 100 when absent.
    pub max_rows: Option<usize>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScaffoldArgs {
    /// The tables, each by a file name such as `machines.csv`; the store
    /// is named after it.
    pub tables: std::collections::BTreeMap<String, ScaffoldTableArg>,
}

/// A CSV table to scaffold, and, on the second call, what it means.
#[derive(Debug, Deserialize, JsonSchema)]
pub struct ScaffoldTableArg {
    /// A CSV file to read.  Give this or `csv`.
    pub path: Option<String>,
    /// The CSV text.  Give this or `path`.
    pub csv: Option<String>,
    /// The columns that identify the entity a row is about, all of them
    /// and only them, by field name or header.  A missing column rejects
    /// rows that are fine; a column that does not identify splits a
    /// conflict into two entities, so it is never caught.
    pub key: Option<Vec<String>>,
    /// Key each row by its position in the file instead: each record is a
    /// new entity, as in a log, so a duplicated or conflicting row is never
    /// caught.
    pub by_position: Option<bool>,
    /// How many rows an entity may have: "one" or "several".
    pub rows: Option<RowsArg>,
    /// Whether the file lists every entity there is (a registry).
    pub complete: Option<bool>,
    /// The unit's name; derived from the key when absent.
    pub unit: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum RowsArg {
    One,
    Several,
}

fn scaffold_tables(
    args: std::collections::BTreeMap<String, ScaffoldTableArg>,
) -> Result<std::collections::BTreeMap<String, tools::ScaffoldTable>, Refusal> {
    args.into_iter()
        .map(|(name, t)| {
            let csv = TableArg {
                path: t.path,
                csv: t.csv,
            }
            .into_csv(&name)?;
            let table = tools::ScaffoldTable {
                csv,
                key: t.key,
                by_position: t.by_position.unwrap_or(false),
                rows: t.rows.map(|r| match r {
                    RowsArg::One => Rows::One,
                    RowsArg::Several => Rows::Several,
                }),
                complete: t.complete,
                unit: t.unit,
            };
            Ok((name, table))
        })
        .collect()
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct InspectArgs {
    /// A Mensura source file to read.  Give this or `source`.
    pub path: Option<String>,
    /// The program text.  Give this or `path`.
    pub source: Option<String>,
    /// A 1-based line, with `column`: such as a diagnostic's position.
    pub line: Option<usize>,
    /// A 1-based column, in characters, with `line`.
    pub column: Option<usize>,
    /// Instead of a position: a declaration, a column as `table.column`,
    /// or a member of an imported module as `module.member`.
    pub name: Option<String>,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct SearchArgs {
    /// Words to find, all of them, case ignored.
    pub query: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
pub struct ReadArgs {
    /// A book page, such as `transforming/statistics.md`.
    pub path: String,
    /// A section of the page, by the anchor `docs_search` gives.
    pub section: Option<String>,
}

fn result(out: Result<Output, Refusal>) -> CallToolResult {
    match out {
        Ok(Output { text, data }) => {
            let mut r = CallToolResult::structured(data);
            r.content = vec![ContentBlock::text(text)];
            r
        }
        Err(Refusal(why)) => CallToolResult::error(vec![ContentBlock::text(why)]),
    }
}

/// The server.
#[derive(Debug, Clone)]
pub struct Server {
    tool_router: ToolRouter<Self>,
}

impl Default for Server {
    fn default() -> Self {
        Server::new()
    }
}

#[tool_router]
impl Server {
    pub fn new() -> Server {
        Server {
            tool_router: Self::tool_router(),
        }
    }

    /// Typecheck a Mensura program.  Returns every diagnostic, with its
    /// position and notes, and the diagnostics as `mensura check` prints them.
    #[tool]
    fn check(&self, Parameters(args): Parameters<CheckArgs>) -> CallToolResult {
        result(Program::from_args(args.path, args.source).map(|p| tools::check(&p)))
    }

    /// What the checker knows about each table of a program: its key,
    /// columns, rows per key, whether and how it is complete, and with
    /// `stages`, the table after each stage of each view.  A program that
    /// does not check is described as far as the checker got.
    #[tool]
    fn describe(&self, Parameters(args): Parameters<DescribeArgs>) -> CallToolResult {
        result(Program::from_args(args.path, args.source).and_then(|p| {
            tools::describe(
                &p,
                &args.names.unwrap_or_default(),
                args.stages.unwrap_or(false),
            )
        }))
    }

    /// The facts at a position of a Mensura program, such as a diagnostic's:
    /// the pipeline stage there, with the table it receives and the table it
    /// gives, and what the name there refers to.  Or the facts of a name: a
    /// declaration, a column as `table.column`, or a member of an imported
    /// module as `module.member`.  Works on a program that does not check.
    #[tool]
    fn inspect(&self, Parameters(args): Parameters<InspectArgs>) -> CallToolResult {
        let at = match (args.line, args.column) {
            (Some(l), Some(c)) => Some((l, c)),
            (None, None) => None,
            _ => {
                return result(Err(Refusal("give `line` and `column` together".into())));
            }
        };
        result(
            Program::from_args(args.path, args.source)
                .and_then(|p| tools::inspect(&p, at, args.name)),
        )
    }

    /// Run a program that checks over small tables, in memory: nothing is
    /// written.  Returns each view's rows as CSV text, the load errors, if
    /// any, and the outputs left out because a value could not be computed.
    #[tool]
    fn run(&self, Parameters(args): Parameters<RunArgs>) -> CallToolResult {
        result((|| {
            let program = Program::from_args(args.path, args.source)?;
            tools::run(
                &program,
                tools::RunArgs {
                    tables: tables(args.tables)?,
                    bindings: args.bindings,
                    views: args.views,
                    max_rows: args.max_rows.unwrap_or(100),
                    timeout: std::time::Duration::from_secs(10),
                },
            )
        })())
    }

    /// Write the store declaration for CSV tables, in two calls.  Called
    /// with the tables alone, it says what each holds: per column, its
    /// type, its empty cells, and whether its values repeat.  Called again
    /// with what each table means (its `key`, `rows` per key, and whether
    /// it is `complete`), it checks those answers against the data and
    /// writes the declaration, and the bindings when `run` needs them.
    /// The key is the columns that identify what a row is about, all of
    /// them and only them: a position key never catches a duplicated or
    /// conflicting row, a key missing a column rejects rows that are
    /// fine, and a key with a column that does not identify never catches
    /// a conflict.
    #[tool]
    fn scaffold(&self, Parameters(args): Parameters<ScaffoldArgs>) -> CallToolResult {
        result(scaffold_tables(args.tables).and_then(tools::scaffold))
    }

    /// Search the Mensura book.  Returns the matching sections, each with
    /// its page path, its anchor, and the lines that matched.
    #[tool]
    fn docs_search(&self, Parameters(args): Parameters<SearchArgs>) -> CallToolResult {
        result(Ok(tools::docs_search(&args.query)))
    }

    /// Read a page of the Mensura book, or one section of it, as Markdown
    /// with its examples inlined.  Start with `reference/syntax.md`.
    #[tool]
    fn docs_read(&self, Parameters(args): Parameters<ReadArgs>) -> CallToolResult {
        result(tools::docs_read(&args.path, args.section.as_deref()))
    }
}

/// Every resource: the reference, the error sections, each page, and each
/// worked example.
fn resources() -> Vec<Resource> {
    let mut all = vec![
        Resource::new("mensura://reference", "The syntax reference")
            .with_mime_type("text/markdown"),
        Resource::new("mensura://errors", "Errors and what they mean")
            .with_mime_type("text/markdown"),
    ];
    all.extend(docs::PAGES.iter().map(|p| {
        Resource::new(format!("mensura://book/{}", p.path), p.title).with_mime_type("text/markdown")
    }));
    all.extend(docs::EXAMPLES.iter().map(|(name, _)| {
        Resource::new(format!("mensura://examples/{name}"), *name).with_mime_type("text/plain")
    }));
    all
}

fn read_uri(uri: &str) -> Option<String> {
    let rest = uri.strip_prefix("mensura://")?;
    match rest {
        "reference" => docs::read(docs::REFERENCE, None).map(str::to_string),
        "errors" => Some(docs::errors()),
        _ => {
            if let Some(path) = rest.strip_prefix("book/") {
                docs::read(path, None).map(str::to_string)
            } else {
                docs::example(rest.strip_prefix("examples/")?).map(str::to_string)
            }
        }
    }
}

#[tool_handler(router = self.tool_router)]
impl ServerHandler for Server {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(
            ServerCapabilities::builder()
                .enable_tools()
                .enable_resources()
                .build(),
        )
        .with_server_info(Implementation::new(
            "mensura",
            mensura_types::facts::VERSION,
        ))
        .with_instructions(INSTRUCTIONS)
    }

    async fn list_resources(
        &self,
        _request: Option<PaginatedRequestParams>,
        _context: RequestContext<RoleServer>,
    ) -> Result<ListResourcesResult, ErrorData> {
        Ok(ListResourcesResult::with_all_items(resources()))
    }

    async fn read_resource(
        &self,
        request: ReadResourceRequestParams,
        _context: RequestContext<RoleServer>,
    ) -> Result<ReadResourceResponse, ErrorData> {
        let text = read_uri(&request.uri)
            .ok_or_else(|| ErrorData::resource_not_found(request.uri.clone(), None))?;
        Ok(ReadResourceResult::new(vec![ResourceContents::text(text, request.uri)]).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_resource_reads() {
        for r in resources() {
            assert!(read_uri(&r.uri).is_some(), "{}", r.uri);
        }
        assert!(read_uri("mensura://book/nope.md").is_none());
    }

    #[test]
    fn the_tools_are_listed() {
        let names: Vec<String> = Server::new()
            .tool_router
            .list_all()
            .into_iter()
            .map(|t| t.name.to_string())
            .collect();
        for name in [
            "check",
            "describe",
            "inspect",
            "run",
            "scaffold",
            "docs_search",
            "docs_read",
        ] {
            assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
        }
    }
}
