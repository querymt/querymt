//! Payload types of `querymt/session/tools` and `querymt/session/toolsChanged`.
//!
//! The response lists the tools a local turn of the session would offer the
//! model now, the tools a source provides but the session does not offer, and
//! the session's MCP servers. It never carries a server's arguments, URL,
//! environment values or header values. Field names are camelCase on the wire.

use querymt_agent_core::events::SkippedMcpKind;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// Params of the `querymt/session/toolsChanged` notification: a hint to read
/// `querymt/session/tools` again. It may repeat for one change.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ToolsChangedNotification {
    pub session_id: String,
}

/// Where a tool comes from.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolSourceKind {
    Builtin,
    Provider,
    Mcp,
}

/// The source of a tool: `builtin`, `provider`, or `mcp` with the server name.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolSource {
    pub kind: ToolSourceKind,
    /// The serving MCP server; only for `mcp`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub server: Option<String>,
}

impl ToolSource {
    pub fn builtin() -> Self {
        Self {
            kind: ToolSourceKind::Builtin,
            server: None,
        }
    }

    pub fn provider() -> Self {
        Self {
            kind: ToolSourceKind::Provider,
            server: None,
        }
    }

    pub fn mcp(server: &str) -> Self {
        Self {
            kind: ToolSourceKind::Mcp,
            server: Some(server.to_string()),
        }
    }
}

/// A tool the session offers the model.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryTool {
    pub name: String,
    pub description: String,
    pub source: ToolSource,
}

/// Why a tool that a source provides is not offered.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum LeftOutReason {
    /// The tool policy (allow or deny list, or an excluded source) leaves it out.
    Denied,
    /// An earlier source already claimed the name (`shadowedBy`).
    Shadowed,
}

/// A tool a source provides that the session does not offer.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct LeftOutTool {
    pub name: String,
    pub source: ToolSource,
    pub reason: LeftOutReason,
    /// The source that claimed the name; only for `shadowed`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shadowed_by: Option<ToolSource>,
}

/// Whether an MCP server comes from the agent or from the client.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerOrigin {
    Agent,
    Client,
}

/// What the agent knows about a server's connection.
#[typeshare]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ServerStatus {
    Connected,
    /// Left out of the session (`skipKind`, `error`).
    Skipped,
    /// The connection ended after it was connected.
    Disconnected,
}

/// One MCP server of the session.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct InventoryServer {
    pub name: String,
    pub origin: ServerOrigin,
    pub status: ServerStatus,
    /// The number of tools the server provides, including ones another
    /// source hides.
    pub tool_count: u32,
    /// Why the server was skipped; only for `skipped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub skip_kind: Option<SkippedMcpKind>,
    /// The (scrubbed) error text; only for `skipped`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Response of `querymt/session/tools`.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ToolInventoryResponse {
    pub session_id: String,
    /// The tools the next turn offers, in the order it offers them.
    pub tools: Vec<InventoryTool>,
    pub left_out: Vec<LeftOutTool>,
    pub servers: Vec<InventoryServer>,
}
