//! The Mensura MCP server (`docs/toolkit/09-mcp.md`): the book, the
//! checker, and the facts it knows about a program, for agents, over
//! stdio.  `mensura mcp` runs it.

pub mod docs;
pub mod server;
pub mod tools;

use rmcp::ServiceExt;

/// Serve over stdin and stdout until the client disconnects.
pub fn run_stdio() -> Result<(), Box<dyn std::error::Error>> {
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?;
    runtime.block_on(async {
        let service = server::Server::new()
            .serve(rmcp::transport::stdio())
            .await?;
        service.waiting().await?;
        Ok(())
    })
}
