//! Params of the `querymt/mesh/*` notifications: plain wire payloads that the
//! mesh package, the ACP connection and the mobile bindings share (names in
//! [`crate::names`]).

use serde::{Deserialize, Serialize};
use typeshare::typeshare;

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshNodesChangedNotification {
    pub peer_id: String,
    pub change: String,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshJoinedNotification {
    pub peer_id: String,
    pub transport: String,
}

/// This node left the joined mesh `mesh_id` (`querymt/mesh/leave`); the
/// counterpart of [`MeshJoinedNotification`]. Its peers that only that mesh
/// shared are gone from `querymt/mesh/nodes`.
#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshLeftNotification {
    pub peer_id: String,
    pub mesh_id: String,
}

#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MeshPeerExpiredNotification {
    pub peer_id: String,
}
