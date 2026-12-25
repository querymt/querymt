//! The plain data of the roster: identifiers, origins, locations and the
//! description of a member. The roster itself (snapshots, members that hold
//! agents) is in `querymt-agent-kernel`.

use super::capability::CapabilityRequirement;
use querymt_agent_protocol_types::worktree::DelegationIsolation;
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;
use std::fmt;
use std::str::FromStr;
use std::sync::Arc;

/// Why a roster operation failed.
#[derive(Debug, thiserror::Error)]
#[non_exhaustive]
pub enum RosterError {
    #[error("agent ID must not be empty or blank")]
    InvalidId,
    #[error("agent '{id}' already exists in the roster (origin: {origin})")]
    DuplicateId { id: AgentId, origin: MemberOrigin },
    #[error("unknown agent '{0}'")]
    UnknownAgent(AgentId),
    #[error("delegation is disabled: the root agent's tools do not select `delegate`")]
    DelegationDisabled,
    #[error("a running mesh is required for remote members")]
    MeshRequired,
    #[error("`peer` is only supported for configured delegates")]
    PeerRoutingUnsupported,
    #[error("`hooks` is only supported for configured delegates")]
    HooksUnsupported,
    #[error(
        "agent '{id}': system prompt parts that name a file are not accepted here; send the text instead"
    )]
    FilePromptPart { id: AgentId },
    #[error(
        "agent '{id}': `vars` are not accepted here; only the loaded configuration declares template variables"
    )]
    VarsNotAccepted { id: AgentId },
    #[error("agent '{id}' is configured `isolated` but the workspace service is not enabled")]
    IsolationWithoutWorkspace { id: AgentId },
    #[error(
        "agent '{id}' selects the repository knowledge tool `{tool}` but `[agent.repository_knowledge] enabled` is not true; enable repository knowledge or remove the tool"
    )]
    RepositoryKnowledgeDisabled { id: AgentId, tool: String },
    /// The source is part of the chain, not of this message.
    #[error("cannot build agent '{id}'")]
    Build {
        id: AgentId,
        #[source]
        source: anyhow::Error,
    },
}

/// A non-empty, trimmed agent identifier. Its JSON form is a plain string.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct AgentId(Arc<str>);

impl AgentId {
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

impl TryFrom<String> for AgentId {
    type Error = RosterError;

    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::try_from(value.as_str())
    }
}

impl FromStr for AgentId {
    type Err = RosterError;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(RosterError::InvalidId);
        }
        Ok(Self(Arc::from(trimmed)))
    }
}

impl TryFrom<&str> for AgentId {
    type Error = RosterError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        value.parse()
    }
}

impl From<AgentId> for String {
    fn from(id: AgentId) -> Self {
        id.0.to_string()
    }
}

impl Borrow<str> for AgentId {
    fn borrow(&self) -> &str {
        &self.0
    }
}

impl AsRef<str> for AgentId {
    fn as_ref(&self) -> &str {
        &self.0
    }
}

impl fmt::Display for AgentId {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

/// Where a member came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum MemberOrigin {
    /// A `[[delegates]]`, `[[remote_agents]]` or builder entry.
    Config,
    /// A `.agents` delegation target.
    Protocol,
    /// Added while the runtime was running.
    Runtime,
}

impl fmt::Display for MemberOrigin {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::Config => "config",
            Self::Protocol => "protocol",
            Self::Runtime => "runtime",
        })
    }
}

/// Whether a member runs in this process.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum MemberLocation {
    Local,
    Remote,
}

/// A member that runs on another mesh node. It holds no connection: the node
/// is resolved when a delegation needs it, so a member can be listed while its
/// peer is unreachable.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RemoteMember {
    peer: String,
    node_id: Option<String>,
}

impl RemoteMember {
    /// `peer` is the mesh peer label; `node_id` is the owner learned from the
    /// configured peer address, used when the mesh cannot resolve `peer`.
    pub fn new(peer: impl Into<String>, node_id: Option<String>) -> Self {
        Self {
            peer: peer.into(),
            node_id,
        }
    }

    pub fn peer(&self) -> &str {
        &self.peer
    }

    pub fn node_id(&self) -> Option<&str> {
        self.node_id.as_deref()
    }
}

/// The description of a member of the roster.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AgentInfo {
    pub id: AgentId,
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    #[serde(default)]
    pub required_capabilities: Vec<CapabilityRequirement>,
    /// Configured isolation for tasks delegated to this agent (`inherit` unless set).
    #[serde(default)]
    pub isolation: DelegationIsolation,
    #[serde(skip_serializing_if = "Option::is_none", rename = "_meta")]
    pub meta: Option<serde_json::Value>,
}
