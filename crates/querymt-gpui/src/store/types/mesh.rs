#[derive(Clone, Debug, Default)]
pub struct MeshStatus {
    pub enabled: bool,
    pub peer_id: Option<String>,
    pub hostname: Option<String>,
    pub peers: u64,
    pub transport: Option<String>,
    /// Relay URL and whether it is connected.
    pub relays: Vec<(String, bool)>,
    /// The meshes this agent is in (`scopes` of `querymt/mesh/status`).
    pub scopes: Vec<MeshScope>,
}

/// One mesh of the agent's status. `Leave mesh` is offered on the joined
/// (`iroh`) ones.
#[derive(Clone, Debug, PartialEq)]
pub struct MeshScope {
    pub kind: String,
    pub id: String,
    /// A name the agent gave it, when it did.
    pub name: Option<String>,
    /// This agent's part in it (`member`, `host` or `both`), when the agent
    /// says: only a `member` mesh can be left.
    pub role: Option<String>,
}

#[derive(Clone, Debug)]
pub struct MeshNode {
    pub id: String,
    pub label: String,
    pub active_sessions: u64,
    pub capabilities: Vec<String>,
    pub transport: String,
}

#[derive(Clone, Debug)]
pub struct MeshInvite {
    pub id: String,
    pub mesh_name: Option<String>,
    pub expires_at: f64,
    pub max_uses: u64,
    pub uses_remaining: u64,
    pub status: String,
    #[allow(dead_code, reason = "decoded from the wire; no surface shows it yet")]
    pub created_at: f64,
}
