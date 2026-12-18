use querymt_agent_protocol_types::capabilities::{
    ControlAgentInfo, ControlFeatureInfo, ControlTransportInfo, ElicitationRecoveryCapability,
};

/// What the extensions fill of the `querymt/capabilities` report (design
/// D4): the agent description, the transport description, the feature flags
/// and the optional fields. `methods` and `notifications` are not here: the
/// report lists what the router lists.
///
/// It starts as the kernel's own answer (a local agent that speaks ACP over
/// stdio, no feature present), and each extension's contribution
/// ([`AgentRuntimeBuilder::report`](super::AgentRuntimeBuilder::report)) sets
/// what it owns, in contribution order.
/// Kernel contract, design D2 (methods and reports).
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ReportParts {
    /// The agent description.
    pub agent: ControlAgentInfo,
    /// The transports the runtime serves.
    pub transport: ControlTransportInfo,
    /// The feature flags.
    pub features: ControlFeatureInfo,
    /// The version of the mesh access methods, when a mesh access store exists.
    pub mesh_access_version: Option<u32>,
    /// The elicitation recovery description, when recovery is enabled.
    pub elicitation_recovery: Option<ElicitationRecoveryCapability>,
    /// What the extensions add to the `_meta` of the ACP `initialize`
    /// response, in contribution order (the delegation targets, and the
    /// worktree extension's `querymt.workspace` entry when it holds a
    /// workspace service). The kernel takes the `querymt` entry out, adds
    /// `profiles` to its workspace entry when it has a profile host (or builds
    /// the entry from a profile's baseline when none was contributed), and
    /// inserts it last.
    pub initialize_meta: serde_json::Map<String, serde_json::Value>,
}

impl ReportParts {
    pub(super) fn kernel() -> Self {
        Self {
            agent: ControlAgentInfo {
                id: "local-agent".to_string(),
                display_name: "QueryMT Agent".to_string(),
                kind: "local".to_string(),
                version: Some(env!("CARGO_PKG_VERSION").to_string()),
            },
            transport: ControlTransportInfo {
                acp: true,
                stdio: true,
                websocket: false,
                mesh: false,
                mesh_transport: "none".to_string(),
            },
            features: ControlFeatureInfo {
                mesh: false,
                mesh_invites: false,
                mesh_leave_forget: false,
                remote_sessions: false,
                session_lifecycle: false,
                session_pins: false,
                session_source_listing: false,
                session_history_window: false,
                session_tool_content: false,
                session_mcp_replace: false,
                schedules: false,
                remote_schedules: false,
                profiles: false,
                auth: false,
                auth_account: false,
                models: false,
                steering: false,
                steering_discard: false,
            },
            mesh_access_version: None,
            elicitation_recovery: None,
            initialize_meta: serde_json::Map::new(),
        }
    }
}
