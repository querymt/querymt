use serde::{Deserialize, Serialize};
use typeshare::typeshare;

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
pub struct ControlTransportInfo {
    pub acp: bool,
    pub stdio: bool,
    pub websocket: bool,
    pub mesh: bool,
    pub mesh_transport: String,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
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
    pub elicitation_recovery:
        Option<crate::control::elicitation_recovery::ElicitationRecoveryCapability>,
}

pub fn get_capabilities(agent: &crate::LocalAgentHandle) -> CapabilitiesInfo {
    #[cfg(feature = "remote")]
    let mesh = agent.mesh();
    #[cfg(not(feature = "remote"))]
    let mesh: Option<()> = None;
    let mesh_enabled = mesh.is_some();
    #[cfg(feature = "remote")]
    let mesh_transport = match mesh.as_ref().map(|mesh| mesh.transport_mode()) {
        Some(crate::agent::remote::MeshTransportMode::Lan) => "lan".to_string(),
        Some(crate::agent::remote::MeshTransportMode::Iroh) => "iroh".to_string(),
        Some(crate::agent::remote::MeshTransportMode::Composite) => "multi".to_string(),
        None => "none".to_string(),
    };
    #[cfg(not(feature = "remote"))]
    let mesh_transport = "none".to_string();
    let mesh_invites = {
        #[cfg(feature = "remote")]
        {
            mesh.as_ref().is_some_and(|mesh| {
                mesh.invite_store().is_some() && mesh.is_iroh_transport_internal()
            })
        }
        #[cfg(not(feature = "remote"))]
        {
            false
        }
    };

    let mut methods = vec![
        "querymt/capabilities".to_string(),
        "querymt/models".to_string(),
        "querymt/refreshModels".to_string(),
        "querymt/modelInfo".to_string(),
        "querymt/recipes/preview".to_string(),
        "querymt/recipes/add".to_string(),
        "querymt/recipes/remove".to_string(),
        "querymt/recipes/get".to_string(),
        "querymt/recipes/trustProvider".to_string(),
        "querymt/recipes/download".to_string(),
        "querymt/recipes/cancelDownload".to_string(),
        "querymt/auth/status".to_string(),
        "querymt/auth/start".to_string(),
        "querymt/auth/complete".to_string(),
        "querymt/auth/logout".to_string(),
        "querymt/auth/setApiToken".to_string(),
        "querymt/auth/clearApiToken".to_string(),
        "querymt/auth/setMethod".to_string(),
        "querymt/auth/account".to_string(),
        "querymt/session/steer".to_string(),
        "querymt/session/queue".to_string(),
        "querymt/session/discardQueuedInput".to_string(),
        "querymt/session/runtimeState".to_string(),
        "querymt/session/tools".to_string(),
        "querymt/session/undo".to_string(),
        "querymt/session/redo".to_string(),
        "querymt/session/undoStack".to_string(),
        "querymt/session/history".to_string(),
        querymt_agent_protocol_types::session::reference::LOOKUP_METHOD.to_string(),
        "querymt/session/toolContent".to_string(),
        "querymt/schedules/create".to_string(),
        "querymt/schedules/list".to_string(),
        "querymt/schedules/get".to_string(),
        "querymt/schedules/pause".to_string(),
        "querymt/schedules/resume".to_string(),
        "querymt/schedules/trigger".to_string(),
        "querymt/schedules/delete".to_string(),
        "querymt/agents/list".to_string(),
        "querymt/agents/add".to_string(),
        "querymt/agents/remove".to_string(),
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_LIST_PENDING_METHOD.to_string(),
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_ATTACH_METHOD.to_string(),
    ];

    if agent.supports_session_lifecycle_contract() {
        methods.extend([
            "querymt/session/getLifecycle".to_string(),
            "querymt/session/setLifecycle".to_string(),
        ]);
    }
    let session_pins = agent
        .config
        .provider
        .history_store()
        .supports_session_pins();
    if session_pins {
        methods.push("querymt/session/setPinned".to_string());
    }
    if agent
        .config
        .provider
        .history_store()
        .supports_session_naming()
    {
        methods.push("querymt/session/setTitle".to_string());
    }

    if agent.config.workspace_service().is_some() {
        methods.extend([
            "querymt/worktree/handoff".to_string(),
            "querymt/worktree/merge".to_string(),
        ]);
    }

    if agent.profiles().is_some() {
        methods.extend([
            "querymt/profile/agents".to_string(),
            "querymt/profile/setActive".to_string(),
        ]);
    }
    if agent.profiles().is_some() || mesh_enabled {
        methods.extend([
            "querymt/profiles".to_string(),
            "querymt/session/setDelegateModel".to_string(),
            "querymt/session/delegateModels".to_string(),
        ]);
    }

    #[cfg(feature = "remote")]
    {
        methods.extend([
            "querymt/mesh/status".to_string(),
            "querymt/mesh/join".to_string(),
            "querymt/mesh/inspectInvite".to_string(),
            "querymt/mesh/leave".to_string(),
            "querymt/mesh/nodes".to_string(),
            "querymt/mesh/createInvite".to_string(),
            "querymt/mesh/listInvites".to_string(),
            "querymt/mesh/revokeInvite".to_string(),
            "querymt/remote/sessions".to_string(),
            "querymt/remote/createSession".to_string(),
            "querymt/remote/attachSession".to_string(),
            "querymt/remote/dismissSession".to_string(),
        ]);
    }

    let mut notifications = vec![
        "querymt/mesh/nodesChanged".to_string(),
        "querymt/mesh/joined".to_string(),
        crate::acp::shared::QMT_NOTIFICATION_MESH_LEFT.to_string(),
        "querymt/mesh/peerExpired".to_string(),
        "querymt/models/changed".to_string(),
        crate::agent::recipe_downloads::DOWNLOAD_PROGRESS_METHOD.to_string(),
        "querymt/schedules/changed".to_string(),
        crate::acp::shared::QMT_NOTIFICATION_AGENTS_CHANGED.to_string(),
        crate::acp::shared::QMT_NOTIFICATION_DELEGATION_UPDATE.to_string(),
        crate::acp::shared::QMT_NOTIFICATION_INPUT_STATE.to_string(),
        crate::acp::shared::QMT_NOTIFICATION_RUNTIME_CHANGED.to_string(),
        crate::acp::shared::QMT_NOTIFICATION_SESSION_PLANS_CHANGED.to_string(),
        crate::acp::shared::QMT_NOTIFICATION_MCP_AUTH_REQUIRED.to_string(),
        crate::acp::shared::QMT_NOTIFICATION_TOOLS_CHANGED.to_string(),
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_AUTHORITY_NOTIFICATION
            .to_string(),
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_VALIDATION_FAILED_NOTIFICATION
            .to_string(),
        crate::control::elicitation_recovery::ELICITATION_RECOVERY_COMPLETED_NOTIFICATION
            .to_string(),
    ];
    if agent.profiles().is_some() || mesh_enabled {
        notifications
            .push(crate::acp::shared::QMT_NOTIFICATION_DELEGATE_MODELS_CHANGED.to_string());
    }
    if session_pins {
        notifications.push(crate::acp::shared::QMT_NOTIFICATION_SESSION_PINS_CHANGED.to_string());
    }

    CapabilitiesInfo {
        querymt_control_version: 1,
        agent: ControlAgentInfo {
            id: "local-agent".to_string(),
            display_name: "QueryMT Agent".to_string(),
            kind: if mesh_enabled {
                "mesh".to_string()
            } else {
                "local".to_string()
            },
            version: Some(env!("CARGO_PKG_VERSION").to_string()),
        },
        transport: ControlTransportInfo {
            acp: true,
            stdio: true,
            websocket: cfg!(feature = "api"),
            mesh: mesh_enabled,
            mesh_transport,
        },
        features: ControlFeatureInfo {
            mesh: cfg!(feature = "remote") && mesh_enabled,
            mesh_invites,
            mesh_leave_forget: cfg!(feature = "remote") && mesh_enabled,
            remote_sessions: cfg!(feature = "remote"),
            session_lifecycle: agent.supports_session_lifecycle_contract(),
            session_pins,
            session_source_listing: true,
            session_history_window: true,
            session_tool_content: true,
            session_mcp_replace: true,
            schedules: true,
            remote_schedules: cfg!(feature = "remote") && mesh_enabled,
            profiles: agent.profiles().is_some(),
            auth: true,
            auth_account: true,
            models: true,
            steering: true,
            steering_discard: true,
        },
        methods,
        notifications,
        mesh_access_version: None,
        elicitation_recovery: Some(
            crate::control::elicitation_recovery::ElicitationRecoveryCapability::default(),
        ),
    }
}

#[cfg(test)]
mod tests {
    /// Covers session-mcp-servers / Capability is advertised.
    #[tokio::test]
    async fn capability_is_advertised() {
        let agent = crate::test_utils::TestAgent::new().await;
        let capabilities = super::get_capabilities(&agent.handle);
        let wire = serde_json::to_value(&capabilities).expect("serializes");
        assert_eq!(wire["features"]["session_mcp_replace"], true);
        // `discardQueuedInput` also withdraws a pending steer.
        assert_eq!(wire["features"]["steering_discard"], true);

        // An older agent does not send the flag; clients read it as absent.
        let mut old = wire;
        old["features"]
            .as_object_mut()
            .expect("features")
            .remove("session_mcp_replace");
        let parsed: super::CapabilitiesInfo = serde_json::from_value(old).expect("old payload");
        assert!(!parsed.features.session_mcp_replace);
    }

    /// Covers model-recipe-sessions / Capabilities list the recipe methods.
    #[tokio::test]
    async fn capabilities_list_the_recipe_methods() {
        let agent = crate::test_utils::TestAgent::new().await;
        let capabilities = super::get_capabilities(&agent.handle);
        for method in [
            "preview",
            "add",
            "remove",
            "get",
            "trustProvider",
            "download",
            "cancelDownload",
        ] {
            let name = format!("querymt/recipes/{method}");
            assert!(capabilities.methods.contains(&name), "{name}");
        }
        assert!(
            capabilities
                .notifications
                .contains(&"querymt/recipes/downloadProgress".to_string())
        );
    }

    /// Covers session-tool-inventory / Inventory is advertised, through the
    /// extension method a client calls.
    #[tokio::test]
    async fn inventory_is_advertised() {
        use crate::send_agent::SendAgent;
        let agent = crate::test_utils::TestAgent::new().await;
        let response = agent
            .handle
            .ext_method(crate::acp::protocol::ExtRequest::new(
                "querymt/capabilities",
                std::sync::Arc::from(
                    serde_json::value::RawValue::from_string("{}".into()).unwrap(),
                ),
            ))
            .await
            .expect("capabilities");
        let wire: serde_json::Value = serde_json::from_str(response.0.get()).unwrap();

        let has = |list: &str, name: &str| {
            wire[list]
                .as_array()
                .unwrap()
                .iter()
                .any(|entry| entry == name)
        };
        assert!(has("methods", "querymt/session/tools"));
        assert!(has("notifications", "querymt/session/toolsChanged"));
    }
}
