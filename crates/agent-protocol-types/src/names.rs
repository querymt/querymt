//! Names of the `querymt/*` notifications and `_meta` keys that more than one
//! package writes or reads. They are plain strings, so the kernel, the feature
//! packages and the ACP translation can share them without depending on each other.

pub const QMT_NOTIFICATION_MESH_NODES_CHANGED: &str = "querymt/mesh/nodesChanged";
pub const QMT_NOTIFICATION_MESH_PEER_ACCESS_CHANGED: &str = "querymt/mesh/peerAccessChanged";
pub const QMT_NOTIFICATION_MESH_JOINED: &str = "querymt/mesh/joined";
pub const QMT_NOTIFICATION_MESH_LEFT: &str = "querymt/mesh/left";
pub const QMT_NOTIFICATION_MESH_PEER_EXPIRED: &str = "querymt/mesh/peerExpired";
pub const QMT_NOTIFICATION_MODELS_CHANGED: &str = "querymt/models/changed";
pub const QMT_NOTIFICATION_SCHEDULES_CHANGED: &str = "querymt/schedules/changed";
pub const QMT_NOTIFICATION_DELEGATION_UPDATE: &str = "querymt/session/delegationUpdate";
pub const QMT_NOTIFICATION_DELEGATE_MODELS_CHANGED: &str = "querymt/session/delegateModelsChanged";
pub const QMT_NOTIFICATION_MCP_AUTH_REQUIRED: &str = "querymt/session/mcpAuthRequired";
pub const QMT_NOTIFICATION_TOOLS_CHANGED: &str = "querymt/session/toolsChanged";
pub const QMT_NOTIFICATION_INPUT_STATE: &str = "querymt/session/inputState";
pub const QMT_NOTIFICATION_RUNTIME_CHANGED: &str = "querymt/session/runtimeChanged";
pub const QMT_NOTIFICATION_AGENTS_CHANGED: &str = "querymt/agents/changed";
pub const QMT_NOTIFICATION_SESSION_PINS_CHANGED: &str = "querymt/session/pinsChanged";
pub const QMT_NOTIFICATION_SESSION_PLANS_CHANGED: &str = "querymt/session/plansChanged";

/// Response key of the load snapshot inside `session/load`'s `_meta`.
pub const SESSION_LOAD_SNAPSHOT_RESPONSE_KEY: &str = "querymt/sessionLoadSnapshot.v1";
