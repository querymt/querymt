//! Public mesh API plus remote-only support helpers split into focused submodules.

use crate::handle::remote_mesh::RemoteMeshExt as _;
pub mod invite;
pub mod runtime;
pub mod runtime_config;
pub mod types {
    pub use super::{AgentMesh, MeshJoinOutcome, MeshLeaveOutcome, MeshSpec};
}

pub(crate) use invite::admit_via_invite_on_runtime;

use crate::MeshRuntimeHandle;
use querymt_agent_config::config::{LanMeshTomlConfig, MeshTomlConfig, MeshTransportConfig};
use querymt_agent_kernel::agent::AgentRuntime;
use std::sync::Arc;

#[derive(Clone, Debug)]
pub enum MeshSpec {
    Disabled,
    Lan,
    Iroh,
    Hybrid,
    Toml(Box<MeshTomlConfig>),
}

#[derive(Clone)]
pub struct AgentMesh {
    runtime: MeshRuntimeHandle,
    agent: Arc<AgentRuntime>,
}

#[derive(Clone, Debug)]
pub struct MeshJoinOutcome {
    pub mesh_id: String,
    pub mesh_name: Option<String>,
    pub inviter_peer_id: String,
    pub already_joined: bool,
}

/// What leaving a joined mesh changed.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MeshLeaveOutcome {
    /// Whether this call left a mesh. `false` means it did not (this node
    /// was not a member, or had left before); a retry of the forgetting on
    /// a mesh left before may still remove saved sharing (`forgotten_peers`).
    pub left: bool,
    /// The mesh runtime did not acknowledge in time that it dropped the
    /// mesh's routes and connections. For a saved membership the leave is
    /// saved regardless; for a mesh held without a saved membership (an
    /// aborted join) no membership changed.
    pub unconfirmed: bool,
    /// Peers whose saved sharing was removed (only when asked to forget).
    pub forgotten_peers: Vec<String>,
    /// Peers whose saved sharing could not be removed. The intent to forget
    /// is saved with the leave, so the agent retries them when it starts
    /// (and leaving again with forgetting retries them at once).
    pub failed_peers: Vec<String>,
}

impl MeshSpec {
    pub(crate) fn into_toml(self) -> MeshTomlConfig {
        match self {
            MeshSpec::Disabled => MeshTomlConfig::default(),
            MeshSpec::Lan | MeshSpec::Hybrid => {
                let mut cfg = MeshTomlConfig {
                    enabled: true,
                    ..MeshTomlConfig::default()
                };
                cfg.lan = Some(LanMeshTomlConfig {
                    enabled: true,
                    listen: cfg.listen.clone(),
                    discovery: cfg.discovery.clone(),
                });
                if matches!(self, MeshSpec::Hybrid) {
                    cfg.transport = MeshTransportConfig::Iroh;
                    cfg.invite = None;
                }
                cfg
            }
            MeshSpec::Iroh => MeshTomlConfig {
                enabled: true,
                transport: MeshTransportConfig::Iroh,
                ..MeshTomlConfig::default()
            },
            MeshSpec::Toml(cfg) => *cfg,
        }
    }
}

impl AgentMesh {
    #[doc(hidden)]
    pub fn new(runtime: MeshRuntimeHandle, agent: Arc<AgentRuntime>) -> Self {
        Self { runtime, agent }
    }

    pub fn runtime(&self) -> &MeshRuntimeHandle {
        &self.runtime
    }

    pub async fn ensure_published(&self) -> anyhow::Result<()> {
        self.agent.ensure_mesh_published(None).await
    }

    /// Join the mesh of `invite`; the join publishes this agent where the
    /// mesh holds it but it is not published yet.
    pub async fn join(&self, invite: impl AsRef<str>) -> anyhow::Result<MeshJoinOutcome> {
        let invite = crate::invite::SignedInviteGrant::decode(invite.as_ref())?;
        self.agent.join_mesh_invite(invite).await
    }
}
