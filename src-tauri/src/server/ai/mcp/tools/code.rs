//! Tools on the user's code: where things are, what uses what.

use rmcp::{handler::server::wrapper::Parameters, model::CallToolResult, schemars, tool, tool_router, ErrorData as McpError};
use serde::Deserialize;

use crate::server::ai::code;
use crate::server::ai::mcp::answer::result;
use crate::server::ai::mcp::Conduit;

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct CodeFindArgs {
    /// A name (`parseCron`, `Store.open`), words for what it does, or a place (`src/a.rs:120`).
    q: String,
    /// The folder, by its name or path; left out when the user added one only.
    folder: Option<String>,
    /// At most this many. Default 10, at most 30.
    limit: Option<usize>,
}

#[derive(Debug, Deserialize, schemars::JsonSchema)]
struct CodeMapArgs {
    /// What the work is about: the files that bear on it. Left out: what the whole code leans on.
    q: Option<String>,
    /// The folder, by its name or path; left out when the user added one only.
    folder: Option<String>,
}

#[tool_router(router = code_router, vis = "pub(crate)")]
impl Conduit {
    #[tool(description = "Find a function, type or component in the user's code, by name or by what it does: file and lines, its head, its comment; one named exactly comes with every place that uses it and what it uses. Ask this before searching file after file; then read only those lines. By names, not by types: a call through a trait or an interface may be missing.")]
    async fn code_find(&self, Parameters(a): Parameters<CodeFindArgs>) -> Result<CallToolResult, McpError> {
        let r = tokio::task::spawn_blocking(move || code::find(&a.folder.unwrap_or_default(), &a.q, a.limit.unwrap_or(10).clamp(1, 30)));
        result(r.await.unwrap_or_else(|e| Err(e.to_string())))
    }

    #[tool(description = "How the user's code is laid out: the files that matter most, with their main definitions and line numbers; with `q`, those that bear on it. For a first look at code you do not know.")]
    async fn code_map(&self, Parameters(a): Parameters<CodeMapArgs>) -> Result<CallToolResult, McpError> {
        let r = tokio::task::spawn_blocking(move || code::overview(&a.folder.unwrap_or_default(), &a.q.unwrap_or_default(), 6000));
        result(r.await.unwrap_or_else(|e| Err(e.to_string())))
    }
}
