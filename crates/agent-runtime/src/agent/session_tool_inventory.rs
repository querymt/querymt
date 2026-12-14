//! The answer of `querymt/session/tools` (design D6): the session's
//! [`ToolInventory`] plus one row per MCP server.

use crate::agent::agent_config::KernelContext;
use crate::agent::core::{SessionRuntime, ToolConfig};
use crate::agent::mcp::get_mcp_server_name;
use crate::control::tool_inventory::{
    InventoryServer, InventoryTool, ServerOrigin, ServerStatus, ToolInventoryResponse,
};

/// What a local turn of the session would offer now, where it comes from,
/// what is left out and why, and the state of each MCP server.
///
/// `provider` is the session's model provider (it declares provider tools);
/// `None` when it cannot be built. The turn offers tools through the same
/// [`KernelContext::tool_inventory`], with the same `tool_config` and tool set.
pub(crate) fn session_tool_inventory(
    config: &KernelContext,
    runtime: &SessionRuntime,
    tool_config: &ToolConfig,
    session_id: &str,
    provider: Option<&dyn querymt::LLMProvider>,
) -> ToolInventoryResponse {
    let tool_set = crate::agent::execution::turn::TurnEnv::build_tool_set(
        config,
        runtime,
        session_id,
        tool_config,
    );
    let inventory = config.tool_inventory(provider, Some(runtime), Some(tool_config), &tool_set);
    ToolInventoryResponse {
        session_id: session_id.to_string(),
        tools: inventory
            .offered
            .into_iter()
            .map(|offered| InventoryTool {
                name: offered.tool.function.name,
                description: offered.tool.function.description,
                source: offered.source,
            })
            .collect(),
        left_out: inventory.left_out,
        servers: server_rows(runtime),
    }
}

/// One row per MCP server: the session's effective list in session order,
/// then servers that only the tool state knows (preconnected peers).
///
/// The rows carry names, counts and the (already scrubbed) skip error only:
/// never a server's arguments, URL, environment values or header values.
fn server_rows(runtime: &SessionRuntime) -> Vec<InventoryServer> {
    let client = runtime.mcp_servers.client_names();
    let skipped = runtime.mcp_tool_state.skipped_servers();
    let snapshot = runtime.mcp_tool_state.load();

    let mut names: Vec<String> = runtime
        .mcp_servers
        .effective()
        .iter()
        .map(|server| get_mcp_server_name(server).to_string())
        .collect();
    for entry in &snapshot.servers {
        if !names.contains(&entry.name) {
            names.push(entry.name.clone());
        }
    }

    names
        .into_iter()
        .map(|name| {
            let skip = skipped.iter().find(|skip| skip.server_name == name);
            let status = if skip.is_some() {
                ServerStatus::Skipped
            } else if runtime.mcp_servers.is_closed(&name) == Some(true) {
                ServerStatus::Disconnected
            } else {
                ServerStatus::Connected
            };
            InventoryServer {
                origin: if client.contains(&name) {
                    ServerOrigin::Client
                } else {
                    ServerOrigin::Agent
                },
                status,
                tool_count: snapshot
                    .server_tools(&name)
                    .map_or(0, |tools| tools.len() as u32),
                skip_kind: skip.map(|skip| skip.kind),
                error: skip.and_then(|skip| skip.error.clone()),
                name,
            }
        })
        .collect()
}
