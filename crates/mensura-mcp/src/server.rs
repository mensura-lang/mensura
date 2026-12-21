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
    /// Instead of a position: a table, or a column as `table.column`.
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
    /// table, or a column as `table.column`.  Works on a program that does
    /// not check.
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
        for name in ["check", "describe", "inspect", "docs_search", "docs_read"] {
            assert!(names.iter().any(|n| n == name), "{name}: {names:?}");
        }
    }
}
