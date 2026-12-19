//! The `querymt/capabilities` report: what an agent runtime serves, in plain
//! wire types shared by the runtime that builds it and the clients that read it.

use serde::{Deserialize, Serialize};
use typeshare::typeshare;

pub const ELICITATION_RECOVERY_VERSION: u32 = 1;
pub const ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION: &str =
    "querymt/elicitation/recoveryAuthority";
pub const ELICITATION_RECOVERY_LIST_PENDING_METHOD: &str =
    "querymt/elicitation/listPendingSessions";
pub const ELICITATION_RECOVERY_ATTACH_METHOD: &str = "querymt/elicitation/attachSession";

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ControlAgentInfo {
    pub id: String,
    pub display_name: String,
    pub kind: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "baseline debt; split, do not copy"
)]
pub struct ControlTransportInfo {
    pub acp: bool,
    pub stdio: bool,
    pub websocket: bool,
    pub mesh: bool,
    pub mesh_transport: String,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "baseline debt; split, do not copy"
)]
pub struct ControlFeatureInfo {
    pub mesh: bool,
    pub mesh_invites: bool,
    /// `querymt/mesh/leave` honours `forget_peers`: it can remove the saved
    /// sharing of the machines only the left mesh shared.
    #[serde(default)]
    pub mesh_leave_forget: bool,
    pub remote_sessions: bool,
    #[serde(default)]
    pub session_lifecycle: bool,
    #[serde(default)]
    pub session_pins: bool,
    /// `session/list` honours `_meta.querymt.sessionSource` (`local` | `remote`), so clients
    /// can page local and remote sessions independently and in parallel.
    #[serde(default)]
    pub session_source_listing: bool,
    /// `loadWindow` on load/attach, the whole-session `summary`, and `querymt/session/history`.
    #[serde(default)]
    pub session_history_window: bool,
    /// `querymt/session/toolContent` returns complete tool results / arguments.
    #[serde(default)]
    pub session_tool_content: bool,
    /// `session/resume` replaces the client-supplied MCP servers of a running idle session in
    /// place.
    #[serde(default)]
    pub session_mcp_replace: bool,
    pub schedules: bool,
    pub remote_schedules: bool,
    pub profiles: bool,
    pub auth: bool,
    /// `querymt/auth/account` reports plan, usage limits and credits per provider.
    #[serde(default)]
    pub auth_account: bool,
    pub models: bool,
    pub steering: bool,
    /// `querymt/session/discardQueuedInput` also withdraws a steer the active
    /// run accepted and has not applied yet (`SteeringDiscarded`,
    /// `removed_by_user`); without it, only queued inputs are removed.
    #[serde(default)]
    pub steering_discard: bool,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CapabilitiesInfo {
    pub querymt_control_version: u32,
    pub agent: ControlAgentInfo,
    pub transport: ControlTransportInfo,
    pub features: ControlFeatureInfo,
    pub methods: Vec<String>,
    pub notifications: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mesh_access_version: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub elicitation_recovery: Option<ElicitationRecoveryCapability>,
}

/// Advertised only when the agent has the complete recovery implementation enabled.
#[typeshare]
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ElicitationRecoveryCapability {
    pub version: u32,
    pub authority_notification: String,
    pub list_pending_method: String,
    pub attach_method: String,
}

impl Default for ElicitationRecoveryCapability {
    fn default() -> Self {
        Self {
            version: ELICITATION_RECOVERY_VERSION,
            authority_notification: ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION.to_string(),
            list_pending_method: ELICITATION_RECOVERY_LIST_PENDING_METHOD.to_string(),
            attach_method: ELICITATION_RECOVERY_ATTACH_METHOD.to_string(),
        }
    }
}
