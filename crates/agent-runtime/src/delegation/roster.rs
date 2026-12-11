//! The roster: the members a runtime's root agent can delegate to.
//!
//! Reads borrow an immutable [`RosterSnapshot`]; writes replace it
//! copy-on-write and bump the [`RosterGeneration`] by one. No lock is held
//! across an `.await`, and members are kept in ID order.

use super::AgentInfo;
use super::member::{MemberBuildSpec, MemberContext, build_local_member};
use crate::acp::protocol::Error as AcpError;
use crate::agent::LocalAgentHandle;
use crate::extension::SessionEndpoint;
use arc_swap::ArcSwap;
use once_cell::sync::OnceCell;
use querymt::LLMParams;
use serde::{Deserialize, Serialize};
use std::borrow::Borrow;
use std::collections::BTreeMap;
use std::fmt;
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

impl TryFrom<&str> for AgentId {
    type Error = RosterError;

    fn try_from(value: &str) -> Result<Self, Self::Error> {
        let trimmed = value.trim();
        if trimmed.is_empty() {
            return Err(RosterError::InvalidId);
        }
        Ok(Self(Arc::from(trimmed)))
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

/// How many times the roster has changed since the runtime started.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(transparent)]
pub struct RosterGeneration(u64);

impl RosterGeneration {
    pub fn get(self) -> u64 {
        self.0
    }

    fn next(self) -> Self {
        Self(self.0 + 1)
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

/// A built member agent. There are exactly two kinds.
#[derive(Clone)]
pub enum MemberAgent {
    Local(Arc<LocalAgentHandle>),
    Remote(RemoteMember),
}

impl MemberAgent {
    /// The local handle, when the member runs in this process.
    pub fn as_local(&self) -> Option<&Arc<LocalAgentHandle>> {
        match self {
            Self::Local(handle) => Some(handle),
            Self::Remote(_) => None,
        }
    }

    pub fn location(&self) -> MemberLocation {
        match self {
            Self::Local(_) => MemberLocation::Local,
            Self::Remote(_) => MemberLocation::Remote,
        }
    }

    /// Whether this member can execute tools in a node-local managed workspace.
    pub fn supports_local_workspaces(&self) -> bool {
        match self {
            Self::Local(handle) => handle.supports_local_workspaces(),
            Self::Remote(_) => false,
        }
    }

    /// Opens a session for a delegation. `root` is the runtime that owns the
    /// delegation: a remote member's session is attached through it.
    pub async fn create_delegation_session(
        &self,
        root: &LocalAgentHandle,
        cwd: Option<String>,
        parent_session_id: String,
    ) -> Result<(String, Arc<dyn SessionEndpoint>), AcpError> {
        match self {
            Self::Local(handle) => {
                handle
                    .create_delegation_session(cwd, parent_session_id)
                    .await
            }
            Self::Remote(member) => match root.ports().endpoint_resolver() {
                Some(endpoints) => endpoints.open_delegation_session(root, member, cwd).await,
                None => Err(AcpError::invalid_request().data("remote delegation requires a mesh")),
            },
        }
    }

    /// Opens a session bound to a preallocated isolated workspace.
    pub async fn create_isolated_delegation_session(
        &self,
        workspace: crate::worktree::WorkspaceBinding,
        parent_session_id: String,
    ) -> Result<(String, Arc<dyn SessionEndpoint>), AcpError> {
        match self {
            Self::Local(handle) => {
                handle
                    .create_isolated_delegation_session(workspace, parent_session_id)
                    .await
            }
            Self::Remote(_) => Err(AcpError::invalid_request()
                .data("isolated delegation requires local workspace execution")),
        }
    }

    /// Opens a delegate session in an existing workspace by ownership
    /// handoff. Local members only: a remote member cannot take over a
    /// checkout on this node.
    pub async fn create_handoff_delegation_session(
        &self,
        workspace: crate::worktree::WorkspaceBinding,
        parent_session_id: String,
        pending: crate::worktree::PendingHandoff,
        seed: Option<String>,
    ) -> Result<(String, Arc<dyn SessionEndpoint>), AcpError> {
        match self {
            Self::Local(handle) => {
                handle
                    .create_handoff_delegation_session(workspace, parent_session_id, pending, seed)
                    .await
            }
            Self::Remote(_) => Err(AcpError::invalid_request()
                .data("delegation handoff requires local workspace execution")),
        }
    }

    /// Sets persisted lifecycle state without loading the session actor.
    pub async fn set_session_lifecycle(
        &self,
        root: &LocalAgentHandle,
        session_id: &str,
        patch: crate::session::lifecycle::SessionLifecyclePatch,
    ) -> crate::session::error::SessionResult<crate::session::lifecycle::SessionLifecycle> {
        match self {
            Self::Local(handle) => handle.set_session_lifecycle(session_id, patch).await,
            Self::Remote(member) => match root.ports().endpoint_resolver() {
                Some(endpoints) => {
                    endpoints
                        .set_member_session_lifecycle(root, member, session_id, patch)
                        .await
                }
                None => Err(crate::session::error::SessionError::InvalidOperation(
                    "remote delegation requires a mesh".into(),
                )),
            },
        }
    }
}

/// How a member's agent comes to exist.
enum MemberSlot {
    /// The agent exists already.
    Built(MemberAgent),
    /// A local agent built on first use from `spec`. A failed build leaves
    /// the cell empty, so the next use retries.
    Lazy {
        spec: Box<MemberBuildSpec>,
        cell: OnceCell<MemberAgent>,
    },
    /// A description that could not be lowered; building reports why.
    Unbuildable(String),
}

/// One member of a roster.
pub struct Member {
    info: AgentInfo,
    origin: MemberOrigin,
    slot: MemberSlot,
}

impl Member {
    /// A member whose agent already exists.
    pub fn built(info: AgentInfo, origin: MemberOrigin, agent: MemberAgent) -> Self {
        Self {
            info,
            origin,
            slot: MemberSlot::Built(agent),
        }
    }

    /// A local member built on first use from `spec`.
    pub(crate) fn pending(info: AgentInfo, origin: MemberOrigin, spec: MemberBuildSpec) -> Self {
        Self {
            info,
            origin,
            slot: MemberSlot::Lazy {
                spec: Box::new(spec),
                cell: OnceCell::new(),
            },
        }
    }

    /// A local member whose description could not be lowered. It is listed,
    /// and every attempt to build it fails with `reason`.
    pub(crate) fn unbuildable(
        info: AgentInfo,
        origin: MemberOrigin,
        reason: &dyn fmt::Display,
    ) -> Self {
        Self {
            info,
            origin,
            slot: MemberSlot::Unbuildable(reason.to_string()),
        }
    }

    pub fn id(&self) -> &AgentId {
        &self.info.id
    }

    pub fn info(&self) -> &AgentInfo {
        &self.info
    }

    pub fn origin(&self) -> MemberOrigin {
        self.origin
    }

    pub fn location(&self) -> MemberLocation {
        match &self.slot {
            MemberSlot::Built(agent) => agent.location(),
            MemberSlot::Lazy { .. } | MemberSlot::Unbuildable(_) => MemberLocation::Local,
        }
    }

    /// The agent, if it has been built. Never builds it.
    pub fn agent(&self) -> Option<&MemberAgent> {
        match &self.slot {
            MemberSlot::Built(agent) => Some(agent),
            MemberSlot::Lazy { cell, .. } => cell.get(),
            MemberSlot::Unbuildable(_) => None,
        }
    }

    /// Whether the agent has been built.
    pub fn is_built(&self) -> bool {
        self.agent().is_some()
    }

    /// The LLM parameters the member is configured with. Never builds it.
    pub fn llm_params(&self) -> Option<&LLMParams> {
        match &self.slot {
            MemberSlot::Built(agent) => agent
                .as_local()
                .map(|handle| handle.config.provider.initial_config()),
            MemberSlot::Lazy { spec, .. } => spec.llm_config.as_ref(),
            MemberSlot::Unbuildable(_) => None,
        }
    }

    /// The agent, built with `build` on first use. `build` runs until it
    /// succeeds once; a failure leaves the member unbuilt.
    pub(crate) fn get_or_build(
        &self,
        build: impl FnOnce(&MemberBuildSpec) -> anyhow::Result<MemberAgent>,
    ) -> Result<&MemberAgent, RosterError> {
        let built = match &self.slot {
            MemberSlot::Built(agent) => return Ok(agent),
            MemberSlot::Lazy { spec, cell } => cell.get_or_try_init(|| build(spec)),
            MemberSlot::Unbuildable(reason) => Err(anyhow::anyhow!("{reason}")),
        };
        built.map_err(|source| RosterError::Build {
            id: self.info.id.clone(),
            source,
        })
    }
}

/// An immutable view of the roster at one generation.
#[derive(Clone, Default)]
pub struct RosterSnapshot {
    generation: RosterGeneration,
    members: BTreeMap<AgentId, Arc<Member>>,
}

impl RosterSnapshot {
    /// The configured roster of a runtime: generation 0, so a rebuilt runtime
    /// reports the same generation as a fresh one and only later changes count.
    pub(crate) fn from_members(
        members: impl IntoIterator<Item = Member>,
    ) -> Result<Self, RosterError> {
        let mut snapshot = Self::default();
        for member in members {
            snapshot.insert(member)?;
        }
        Ok(snapshot)
    }

    /// Adds a member; the generation is the roster's to advance.
    pub(crate) fn insert(&mut self, member: Member) -> Result<(), RosterError> {
        if let Some(existing) = self.members.get(member.id().as_str()) {
            return Err(RosterError::DuplicateId {
                id: member.id().clone(),
                origin: existing.origin,
            });
        }
        self.members.insert(member.id().clone(), Arc::new(member));
        Ok(())
    }

    fn remove(&mut self, id: &str) -> Result<Arc<Member>, RosterError> {
        match self.members.remove(id) {
            Some(member) => Ok(member),
            None => Err(RosterError::UnknownAgent(AgentId::try_from(id)?)),
        }
    }

    pub fn generation(&self) -> RosterGeneration {
        self.generation
    }

    pub fn len(&self) -> usize {
        self.members.len()
    }

    pub fn is_empty(&self) -> bool {
        self.members.is_empty()
    }

    /// Looks a member up by ID without allocating.
    pub fn get(&self, id: &str) -> Option<&Arc<Member>> {
        self.members.get(id)
    }

    /// Members in ID order.
    pub fn iter(&self) -> impl Iterator<Item = &Arc<Member>> {
        self.members.values()
    }

    /// The description of every member, in ID order.
    pub fn infos(&self) -> impl Iterator<Item = &AgentInfo> {
        self.iter().map(|member| member.info())
    }

    /// Local members that already exist, in ID order. Never builds one.
    pub fn built_local(&self) -> impl Iterator<Item = &Arc<LocalAgentHandle>> {
        self.members
            .values()
            .filter_map(|member| member.agent()?.as_local())
    }
}

/// What happened to a member.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
#[non_exhaustive]
pub enum RosterChangeKind {
    Added,
    Removed,
}

impl RosterChangeKind {
    pub fn label(self) -> &'static str {
        match self {
            Self::Added => "added",
            Self::Removed => "removed",
        }
    }
}

/// One member added to or removed from a roster, as published after the new
/// roster is in place. `generation` is the generation the change produced.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct RosterChange {
    pub kind: RosterChangeKind,
    pub id: AgentId,
    pub name: String,
    pub description: String,
    pub capabilities: Vec<String>,
    pub origin: MemberOrigin,
    pub location: MemberLocation,
    pub generation: RosterGeneration,
}

impl RosterChange {
    fn new(kind: RosterChangeKind, member: &Member, generation: RosterGeneration) -> Self {
        let info = member.info();
        Self {
            kind,
            id: member.id().clone(),
            name: info.name.clone(),
            description: info.description.clone(),
            capabilities: info.capabilities.clone(),
            origin: member.origin(),
            location: member.location(),
            generation,
        }
    }
}

/// How many changes a slow subscriber may fall behind before it skips some.
const CHANGE_BACKLOG: usize = 64;

/// The members a root agent can delegate to.
pub struct AgentRoster {
    /// What every member of the runtime shares; owned here so no member can
    /// be built on another event stream.
    context: MemberContext,
    /// Whether the runtime's delegation service runs. Members can be listed
    /// either way, but only an enabled roster accepts changes.
    delegation_enabled: bool,
    state: ArcSwap<RosterSnapshot>,
    /// Serializes changes; never held across an `.await`.
    writer: parking_lot::Mutex<()>,
    /// Every successful add or remove, in generation order.
    changes: tokio::sync::broadcast::Sender<RosterChange>,
}

impl AgentRoster {
    pub(crate) fn new(
        context: MemberContext,
        configured: RosterSnapshot,
        delegation_enabled: bool,
    ) -> Self {
        Self {
            context,
            delegation_enabled,
            state: ArcSwap::from_pointee(configured),
            writer: parking_lot::Mutex::new(()),
            changes: tokio::sync::broadcast::channel(CHANGE_BACKLOG).0,
        }
    }

    /// Subscribes to member changes made from now on, whatever path made
    /// them (the Rust API, `querymt/agents/add`, `querymt/agents/remove`).
    pub fn subscribe_changes(&self) -> tokio::sync::broadcast::Receiver<RosterChange> {
        self.changes.subscribe()
    }

    pub(crate) fn context(&self) -> &MemberContext {
        &self.context
    }

    /// Whether the runtime delegates, i.e. whether the roster accepts changes.
    pub fn delegation_enabled(&self) -> bool {
        self.delegation_enabled
    }

    /// The member's agent, building a local member on first use.
    pub fn resolve(&self, member: &Member) -> Result<MemberAgent, RosterError> {
        member
            .get_or_build(|spec| build_local_member(spec, &self.context).map(MemberAgent::Local))
            .cloned()
    }

    /// The local agent of member `id`, built on first use. `None` for an
    /// unknown ID, a remote member or a member that cannot be built.
    pub fn local_member(&self, id: &str) -> Option<Arc<LocalAgentHandle>> {
        let member = self.snapshot().get(id).cloned()?;
        self.resolve(&member).ok()?.as_local().cloned()
    }

    /// Whether a member with this ID exists.
    pub fn contains(&self, id: &str) -> bool {
        self.state.load().get(id).is_some()
    }

    /// The current members. Cheap; callers iterate the borrowed snapshot.
    pub fn snapshot(&self) -> Arc<RosterSnapshot> {
        self.state.load_full()
    }

    /// Applies `change` to a copy of the roster and, if it succeeds, publishes
    /// the copy under the next generation. A failure leaves the roster as it was.
    fn update(
        &self,
        change: impl FnOnce(&mut RosterSnapshot) -> Result<(RosterChangeKind, Arc<Member>), RosterError>,
    ) -> Result<RosterChange, RosterError> {
        let _guard = self.writer.lock();
        let mut next = RosterSnapshot::clone(&self.state.load());
        let (kind, member) = change(&mut next)?;
        next.generation = next.generation.next();
        let generation = next.generation;
        self.state.store(Arc::new(next));
        // Sent under the writer lock so subscribers see changes in order.
        // Nobody listening is not an error.
        let change = RosterChange::new(kind, &member, generation);
        let _ = self.changes.send(change.clone());
        Ok(change)
    }

    /// Adds a member and returns the new generation. Fails, leaving the
    /// roster unchanged, when the ID is taken.
    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn add(&self, member: Member) -> Result<RosterGeneration, RosterError> {
        self.add_change(member).map(|change| change.generation)
    }

    /// [`Self::add`], returning what was published.
    pub(crate) fn add_change(&self, member: Member) -> Result<RosterChange, RosterError> {
        self.update(|snapshot| {
            let id = member.id().clone();
            snapshot.insert(member)?;
            let added = snapshot.members[&id].clone();
            Ok((RosterChangeKind::Added, added))
        })
    }

    /// Removes a member and returns the new generation. A delegation that
    /// already holds the member keeps it.
    #[cfg(test)]
    pub(crate) fn remove(&self, id: &str) -> Result<RosterGeneration, RosterError> {
        self.remove_change(id).map(|change| change.generation)
    }

    /// [`Self::remove`], returning what was published.
    pub(crate) fn remove_change(&self, id: &str) -> Result<RosterChange, RosterError> {
        self.update(|snapshot| Ok((RosterChangeKind::Removed, snapshot.remove(id)?)))
    }
}

/// An empty roster over the given plugin registry and storage.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn test_roster_on(
    plugin_registry: Arc<querymt::plugin::host::PluginRegistry>,
    storage: Arc<dyn crate::session::backend::StorageBackend>,
) -> Arc<AgentRoster> {
    Arc::new(AgentRoster::new(
        MemberContext::for_tests(plugin_registry, storage),
        RosterSnapshot::default(),
        true,
    ))
}

/// An empty roster on in-memory storage, for tests in this crate.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub async fn test_roster() -> (Arc<AgentRoster>, tempfile::TempDir) {
    let (registry, dir) = crate::test_utils::helpers::empty_plugin_registry().unwrap();
    let storage = Arc::new(
        crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
            .await
            .unwrap(),
    );
    (test_roster_on(Arc::new(registry), storage), dir)
}

/// A member that is built on first use, for tests in this crate.
#[cfg(any(test, feature = "test-support"))]
#[doc(hidden)]
pub fn test_member(id: &str, origin: MemberOrigin) -> Member {
    Member::pending(
        crate::test_utils::delegation::agent_info(id),
        origin,
        MemberBuildSpec::new(AgentId::try_from(id).unwrap()),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn id(value: &str) -> AgentId {
        AgentId::try_from(value).unwrap()
    }

    async fn roster() -> (Arc<AgentRoster>, tempfile::TempDir) {
        test_roster().await
    }

    fn member(value: &str, origin: MemberOrigin) -> Member {
        test_member(value, origin)
    }

    fn ids(snapshot: &RosterSnapshot) -> Vec<String> {
        snapshot.iter().map(|m| m.id().to_string()).collect()
    }

    #[test]
    fn empty_or_blank_id_is_rejected() {
        for bad in ["", "   ", "\t\n"] {
            assert!(matches!(
                AgentId::try_from(bad),
                Err(RosterError::InvalidId)
            ));
        }
        assert_eq!(id("  coder ").as_str(), "coder");
    }

    #[test]
    fn agent_id_json_is_a_plain_string() {
        assert_eq!(serde_json::to_string(&id("coder")).unwrap(), "\"coder\"");
        let parsed: AgentId = serde_json::from_str("\"coder\"").unwrap();
        assert_eq!(parsed, id("coder"));
        assert!(serde_json::from_str::<AgentId>("\"  \"").is_err());
    }

    #[tokio::test]
    async fn add_bumps_the_generation_by_one() {
        let (roster, _dir) = roster().await;
        assert_eq!(roster.snapshot().generation().get(), 0);
        let first = roster.add(member("a", MemberOrigin::Config)).unwrap();
        let second = roster.add(member("b", MemberOrigin::Runtime)).unwrap();
        assert_eq!(first.get(), 1);
        assert_eq!(second.get(), 2);
        assert_eq!(roster.snapshot().generation(), second);
        let removed = roster.remove("a").unwrap();
        assert_eq!(removed.get(), 3);
    }

    #[tokio::test]
    async fn changes_are_published_in_order_and_only_when_they_succeed() {
        let (roster, _dir) = roster().await;
        let mut changes = roster.subscribe_changes();
        roster.add(member("a", MemberOrigin::Runtime)).unwrap();
        let _ = roster.add(member("a", MemberOrigin::Runtime));
        let _ = roster.remove("missing");
        roster.remove("a").unwrap();

        let added = changes.try_recv().unwrap();
        assert_eq!(added.kind, RosterChangeKind::Added);
        assert_eq!(added.id.as_str(), "a");
        assert_eq!(added.origin, MemberOrigin::Runtime);
        assert_eq!(added.generation.get(), 1);
        let removed = changes.try_recv().unwrap();
        assert_eq!(removed.kind, RosterChangeKind::Removed);
        assert_eq!(removed.generation.get(), 2);
        assert!(changes.try_recv().is_err(), "failures publish nothing");
    }

    #[tokio::test]
    async fn duplicate_and_unknown_ids_return_typed_errors_and_change_nothing() {
        let (roster, _dir) = roster().await;
        roster.add(member("a", MemberOrigin::Protocol)).unwrap();
        let before = roster.snapshot();

        match roster.add(member("a", MemberOrigin::Runtime)) {
            Err(RosterError::DuplicateId { id, origin }) => {
                assert_eq!(id.as_str(), "a");
                assert_eq!(origin, MemberOrigin::Protocol);
            }
            other => panic!("{:?}", other.map(|g| g.get())),
        }
        match roster.remove("missing") {
            Err(RosterError::UnknownAgent(id)) => assert_eq!(id.as_str(), "missing"),
            other => panic!("{:?}", other.map(|g| g.get())),
        }

        let after = roster.snapshot();
        assert_eq!(after.generation(), before.generation());
        assert_eq!(ids(&after), ids(&before));
        assert!(
            Arc::ptr_eq(&before, &after),
            "snapshot must not be replaced"
        );
    }

    #[tokio::test]
    async fn iteration_is_in_id_order() {
        let (roster, _dir) = roster().await;
        for name in ["writer", "coder", "reviewer"] {
            roster.add(member(name, MemberOrigin::Config)).unwrap();
        }
        assert_eq!(ids(&roster.snapshot()), ["coder", "reviewer", "writer"]);
        assert!(roster.snapshot().get("coder").is_some());
        assert!(roster.snapshot().get("nobody").is_none());
    }

    #[tokio::test]
    async fn listing_does_not_build_a_pending_member() {
        let (roster, _dir) = roster().await;
        roster
            .add(member("writer", MemberOrigin::Protocol))
            .unwrap();
        let snapshot = roster.snapshot();
        let writer = snapshot.get("writer").unwrap();
        assert!(!writer.is_built());
        assert_eq!(snapshot.built_local().count(), 0);
        assert_eq!(writer.origin(), MemberOrigin::Protocol);
        assert_eq!(writer.location(), MemberLocation::Local);
    }

    #[test]
    fn a_failed_build_is_retried_and_a_successful_one_runs_once() {
        let m = member("writer", MemberOrigin::Protocol);
        let calls = std::sync::atomic::AtomicUsize::new(0);
        for _ in 0..2 {
            let failed = m.get_or_build(|_| {
                calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                Err(anyhow::anyhow!("boom"))
            });
            assert!(matches!(failed, Err(RosterError::Build { .. })));
            assert!(!m.is_built());
        }
        assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn a_member_that_cannot_be_lowered_reports_why_when_resolved() {
        let (roster, _dir) = roster().await;
        let info = crate::test_utils::delegation::agent_info("broken");
        roster
            .add(Member::unbuildable(
                info,
                MemberOrigin::Protocol,
                &"model preset rejected",
            ))
            .unwrap();
        let snapshot = roster.snapshot();
        let err = roster
            .resolve(snapshot.get("broken").unwrap())
            .err()
            .expect("build fails");
        assert!(err.to_string().contains("broken"), "{err}");
        assert!(
            format!("{:#}", anyhow::Error::from(err)).contains("model preset rejected"),
            "the reason is in the error chain"
        );
    }
}
