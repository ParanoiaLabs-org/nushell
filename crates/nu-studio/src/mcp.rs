//! `nu-studio mcp`: the notebook kernel as MCP tools on stdio.
//!
//! These are the same requests the UI sends, so an agent works the way a
//! person does: run a cell, look at a table's shape and a page of rows,
//! drill in, and get back code it can put in a cell. Results stay in the
//! kernel behind handles, so a million-row table costs the agent a schema
//! and a page, not the whole table.

use nu_studio_kernel::{Client, KernelOptions, Session};
use nu_studio_protocol::{Display, PathMember, Request, Response};
use rmcp::{
    ServerHandler, ServiceExt,
    handler::server::{tool::ToolRouter, wrapper::Parameters},
    model::{Implementation, ServerCapabilities, ServerConfig},
    tool, tool_handler, tool_router,
    transport::stdio,
};
use schemars::JsonSchema;
use serde::Deserialize;
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

/// Rows sent with a table result so the agent needn't ask for a first page.
const FIRST_PAGE: u32 = 20;
/// Most rows one `rows` call returns to an agent.
const MAX_AGENT_ROWS: u32 = 200;

pub struct StudioMcp {
    #[allow(dead_code)]
    tool_router: ToolRouter<Self>,
    session: Arc<Session>,
    cells: AtomicU32,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RunCellArgs {
    #[schemars(description = "Nushell source to run as a new notebook cell")]
    source: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct SourceArgs {
    #[schemars(description = "Nushell source to parse and type-check")]
    source: String,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct HandleArgs {
    #[schemars(description = "A handle returned by run_cell or follow")]
    handle: u64,
}

#[derive(Debug, Deserialize, JsonSchema)]
struct RowsArgs {
    #[schemars(description = "A handle returned by run_cell or follow")]
    handle: u64,
    #[schemars(description = "Index of the first row")]
    start: u64,
    #[schemars(description = "How many rows, at most 200")]
    count: u32,
}

#[derive(Debug, Deserialize, JsonSchema)]
#[serde(untagged)]
enum PathStep {
    Index(u64),
    Name(String),
}

#[derive(Debug, Deserialize, JsonSchema)]
struct FollowArgs {
    #[schemars(description = "A handle returned by run_cell or follow")]
    handle: u64,
    #[schemars(
        description = "Cell path steps: row indexes as numbers, columns or fields as strings, e.g. [42, \"files\"]"
    )]
    path: Vec<PathStep>,
}

fn to_json(resp: &Response) -> Result<String, String> {
    match resp {
        Response::Error(e) => Err(format!("{:?}: {}", e.kind, e.message)),
        other => serde_json::to_string_pretty(other).map_err(|e| e.to_string()),
    }
}

#[tool_router]
impl StudioMcp {
    pub fn new(session: Session) -> Self {
        StudioMcp {
            tool_router: Self::tool_router(),
            session: Arc::new(session),
            cells: AtomicU32::new(0),
        }
    }

    async fn call(&self, request: Request) -> Response {
        let session = self.session.clone();
        tokio::task::spawn_blocking(move || session.call(request))
            .await
            .unwrap_or_else(|e| {
                Response::error(
                    nu_studio_protocol::ErrorKind::Internal,
                    format!("kernel task failed: {e}"),
                )
            })
    }

    #[tool(
        description = "Run Nushell source as the next notebook cell. Results are bound to $outN (the `var` field) for later cells. Big results come back as a handle with their shape; tables include their first 20 rows. Errors come back as a diagnostic with line and column inside the cell."
    )]
    async fn run_cell(
        &self,
        Parameters(RunCellArgs { source }): Parameters<RunCellArgs>,
    ) -> Result<String, String> {
        let n = self.cells.fetch_add(1, Ordering::Relaxed) + 1;
        let resp = self
            .call(Request::RunCell {
                cell: format!("agent-{n}"),
                source,
            })
            .await;
        let Response::CellDone(result) = &resp else {
            return to_json(&resp);
        };
        let mut value = serde_json::to_value(result).map_err(|e| e.to_string())?;
        if let Display::Table { handle, .. } | Display::List { handle, .. } = &result.display {
            let page = self
                .call(Request::Rows {
                    handle: *handle,
                    start: 0,
                    count: FIRST_PAGE,
                })
                .await;
            if let Response::Rows(page) = page {
                value["first_rows"] = serde_json::to_value(page.rows).map_err(|e| e.to_string())?;
            }
        }
        serde_json::to_string_pretty(&value).map_err(|e| e.to_string())
    }

    #[tool(
        description = "Parse and type-check Nushell source without running it. Returns ok, diagnostics with positions, and the output type the parser expects. Use it to check a pipeline before proposing it."
    )]
    async fn check(
        &self,
        Parameters(SourceArgs { source }): Parameters<SourceArgs>,
    ) -> Result<String, String> {
        to_json(&self.call(Request::Check { source }).await)
    }

    #[tool(
        description = "The shape of a held value: kind, Nushell type, columns with their types, and length."
    )]
    async fn schema(
        &self,
        Parameters(HandleArgs { handle }): Parameters<HandleArgs>,
    ) -> Result<String, String> {
        to_json(
            &self
                .call(Request::Schema {
                    handle: nu_studio_protocol::HandleId(handle),
                })
                .await,
        )
    }

    #[tool(description = "A page of rows from a held table or list, or fields from a held record.")]
    async fn rows(
        &self,
        Parameters(RowsArgs {
            handle,
            start,
            count,
        }): Parameters<RowsArgs>,
    ) -> Result<String, String> {
        to_json(
            &self
                .call(Request::Rows {
                    handle: nu_studio_protocol::HandleId(handle),
                    start,
                    count: count.min(MAX_AGENT_ROWS),
                })
                .await,
        )
    }

    #[tool(
        description = "Drill into a held value by cell path. Returns the value's display, a new handle when it is big, and `code`: the Nushell pipeline that yields it (like `$out3 | get 41.files`), ready to run or show as a cell."
    )]
    async fn follow(
        &self,
        Parameters(FollowArgs { handle, path }): Parameters<FollowArgs>,
    ) -> Result<String, String> {
        let path = path
            .into_iter()
            .map(|s| match s {
                PathStep::Index(i) => PathMember::Index(i),
                PathStep::Name(n) => PathMember::Name(n),
            })
            .collect();
        to_json(
            &self
                .call(Request::Follow {
                    handle: nu_studio_protocol::HandleId(handle),
                    path,
                })
                .await,
        )
    }

    #[tool(
        description = "The cells run so far: id, bound variable, handle, and whether each succeeded."
    )]
    async fn list_cells(&self) -> Result<String, String> {
        to_json(&self.call(Request::ListCells).await)
    }

    #[tool(description = "Interrupt the running cell. What it collected so far is kept.")]
    async fn cancel(&self) -> Result<String, String> {
        to_json(&self.session.call(Request::Cancel))
    }
}

#[tool_handler]
impl ServerHandler for StudioMcp {
    fn get_info(&self) -> ServerConfig {
        ServerConfig::new(ServerCapabilities::builder().enable_tools().build())
            .with_server_info(
                Implementation::new("nu-studio", env!("CARGO_PKG_VERSION"))
                    .with_title("Nushell notebook kernel"),
            )
            .with_instructions(
                "A Nushell notebook kernel. Run code with run_cell; each result is bound to $outN \
                 for later cells. Big results stay in the kernel: use schema and rows to look at \
                 them and follow to drill in. follow returns code that reproduces the value, so \
                 prefer turning what you find into cells over describing it. Use check before \
                 proposing code to the user.",
            )
    }
}

pub fn serve() -> Result<(), String> {
    let session = Session::spawn(KernelOptions {
        non_interactive: true,
        ..KernelOptions::default()
    })?;
    let runtime = tokio::runtime::Runtime::new().map_err(|e| format!("tokio: {e}"))?;
    runtime.block_on(async {
        StudioMcp::new(session)
            .serve(stdio())
            .await
            .map_err(|e| format!("serving: {e}"))?
            .waiting()
            .await
            .map_err(|e| format!("serving: {e}"))?;
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn exposes_the_notebook_tools() {
        let router = StudioMcp::tool_router();
        let mut names: Vec<_> = router
            .list_all()
            .iter()
            .map(|t| t.name.to_string())
            .collect();
        names.sort();
        assert_eq!(
            names,
            vec![
                "cancel",
                "check",
                "follow",
                "list_cells",
                "rows",
                "run_cell",
                "schema"
            ]
        );
    }
}
