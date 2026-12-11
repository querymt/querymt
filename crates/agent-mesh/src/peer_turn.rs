//! The principal of a turn a mesh peer asked for (design D6): its grant, its
//! model pass and the rules a restricted turn runs under.

use crate::mesh_provider::ProviderSnapshotMeshInternalExt as _;
use crate::mesh_provider::SessionProviderMeshInternalExt as _;
use async_trait::async_trait;
use querymt_agent_runtime::error::AgentError;
use querymt_agent_runtime::extension::{
    InteractionCheck, InteractionScope, OriginId, PrincipalReach, TurnPolicy, TurnPrincipal,
};
use querymt_agent_runtime::session::SessionError;
use querymt_agent_runtime::session::provider::{ProviderRequest, ProviderSnapshot, SessionHandle};
use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};
use std::sync::Arc;

pub(crate) struct PeerTurn {
    pub(crate) key: PeerGrantKey,
    pinned: PeerGrant,
    changes: parking_lot::Mutex<
        Option<tokio::sync::broadcast::Receiver<querymt_remote::peer_access::PolicyChange>>,
    >,
    pub(crate) store: Arc<dyn querymt_remote::peer_access::GrantStore>,
    /// A model pass the submitter signed for this turn. It is checked against
    /// the session's binding when the turn starts, and goes only to the model
    /// node it names.
    pass: Option<querymt_remote::ModelPass>,
    /// The mesh state of the session's provider, kept by `admit_session`;
    /// `wrap_provider` reads the mesh from it, as it read the provider's mesh
    /// before.
    mesh: std::sync::OnceLock<Arc<crate::mesh_provider::MeshState>>,
}

/// Whether `grant` still carries what a turn pinned at `pinned` needs.
fn check_grant(
    pinned: &PeerGrant,
    grant: &PeerGrant,
    binding: Option<(&str, &str)>,
) -> Result<(), AgentError> {
    if !grant.allows_sessions()
        // Even a Custom grant with shell does not authorize a Full turn's other tools.
        || *pinned == PeerGrant::Full && *grant != PeerGrant::Full
        || pinned.allows_shell() && !grant.allows_shell()
        || pinned.allows_filesystem() && !grant.allows_filesystem()
        || binding.is_some_and(|(provider, model)| {
            !pinned.allows_model(provider, model) || !grant.allows_model(provider, model)
        })
    {
        return Err(AgentError::MeshAccessDenied);
    }
    Ok(())
}

impl PeerTurn {
    /// Keep the model pass the submitter attached to this turn or queued input.
    pub(crate) fn with_pass(mut self, pass: Option<querymt_remote::ModelPass>) -> Self {
        self.pass = pass;
        self
    }

    pub(crate) fn pass(&self) -> Option<&querymt_remote::ModelPass> {
        self.pass.as_ref()
    }

    pub(crate) fn from_request(
        origin: &querymt_remote::mesh_ingress::PeerRequest,
        store: Arc<dyn querymt_remote::peer_access::GrantStore>,
    ) -> Result<Self, AgentError> {
        Ok(Self {
            key: origin.key().clone(),
            pinned: origin
                .grant()
                .cloned()
                .ok_or(AgentError::MeshAccessDenied)?,
            changes: parking_lot::Mutex::new(store.subscribe_changes()),
            store,
            pass: None,
            mesh: Default::default(),
        })
    }

    /// The turn of a peer as a schedule or a delegation stored it: the
    /// peer's grant is read now and pinned.
    pub(crate) async fn from_stored(
        host: &str,
        peer: &str,
        mesh: Option<&querymt_remote::MeshHandle>,
    ) -> Result<Self, AgentError> {
        use querymt_remote::NodeId;

        let mesh = mesh.ok_or(AgentError::MeshAccessDenied)?;
        let store = mesh.quota_store().clone();
        let host = NodeId::parse(host).map_err(|_| AgentError::MeshAccessDenied)?;
        if host.as_peer_id() != mesh.peer_id() {
            return Err(AgentError::MeshAccessDenied);
        }
        let peer = NodeId::parse(peer).map_err(|_| AgentError::MeshAccessDenied)?;
        let key = PeerGrantKey { host, peer };
        let changes = parking_lot::Mutex::new(store.subscribe_changes());
        let state = store
            .grant(&key)
            .await
            .map_err(|_| AgentError::MeshAccessDenied)?;
        Ok(Self {
            key,
            pinned: state.grant,
            changes,
            store,
            pass: None,
            mesh: Default::default(),
        })
    }

    pub(crate) async fn grant(&self) -> Result<PeerGrant, AgentError> {
        self.grant_for(None).await
    }

    pub(crate) async fn grant_for(
        &self,
        binding: Option<(&str, &str)>,
    ) -> Result<PeerGrant, AgentError> {
        let state = self
            .store
            .grant(&self.key)
            .await
            .map_err(|_| AgentError::MeshAccessDenied)?;
        check_grant(&self.pinned, &state.grant, binding)?;
        Ok(self.pinned.clone())
    }

    /// Whether `node` is the prompting peer's own node. A model there runs on
    /// the peer's resources, under the grant that node gives this host, so
    /// this host's model grant and quotas do not govern it.
    pub(crate) fn is_peer_node(&self, node: Option<&str>) -> bool {
        node.is_some_and(|node| {
            querymt_remote::NodeId::parse(node).is_ok_and(|node| node == self.key.peer)
        })
    }

    pub(crate) fn allows_shell(&self) -> bool {
        self.pinned.allows_shell()
    }

    /// The parts of a pinned grant that `check_grant` compares without a
    /// binding, beyond `allows_sessions`: a turn pinned at a grant with one of
    /// them needs it in the grant that controls it.
    const REACH_FULL: u32 = 1;
    const REACH_SHELL: u32 = 1 << 1;
    const REACH_FILESYSTEM: u32 = 1 << 2;

    fn reach_of(grant: &PeerGrant) -> PrincipalReach {
        let mut bits = 0;
        if *grant == PeerGrant::Full {
            bits |= Self::REACH_FULL;
        }
        if grant.allows_shell() {
            bits |= Self::REACH_SHELL;
        }
        if grant.allows_filesystem() {
            bits |= Self::REACH_FILESYSTEM;
        }
        PrincipalReach::from_bits(bits)
    }

    /// Check a one-shot mutation at the last boundary before starting its side effect.
    async fn session_mutation(&self) -> Result<(), AgentError> {
        self.check_mutation_grants(
            |grant| check_grant(&self.pinned, grant, None),
            |_| AgentError::MeshAccessDenied,
        )
        .await
    }

    async fn schedule_mutation(&self) -> Result<(), AgentError> {
        self.check_mutation_grants(
            |grant| {
                if grant.allows_sessions() {
                    Ok(())
                } else {
                    Err(AgentError::MeshAccessDenied)
                }
            },
            |_| AgentError::Internal("mesh access store unavailable".into()),
        )
        .await
    }

    async fn check_mutation_grants(
        &self,
        check: impl Fn(&PeerGrant) -> Result<(), AgentError>,
        store_error: impl FnOnce(querymt_remote::peer_access::GrantStoreError) -> AgentError,
    ) -> Result<(), AgentError> {
        use querymt_remote::peer_access::{PolicyChange, PolicyEffect};
        use tokio::sync::broadcast::error::TryRecvError;

        let state = self.store.grant(&self.key).await.map_err(store_error)?;
        check(&state.grant)?;
        if let Some(changes) = self.changes.lock().as_mut() {
            loop {
                match changes.try_recv() {
                    Ok(PolicyChange {
                        key,
                        effect: PolicyEffect::Grant(grant),
                    }) if key == self.key => {
                        check(&grant)?;
                    }
                    Ok(_) => {}
                    Err(TryRecvError::Empty) => break,
                    Err(_) => return Err(AgentError::MeshAccessDenied),
                }
            }
        }
        Ok(())
    }

    pub(crate) fn schedule_origin(
        &self,
    ) -> querymt_agent_runtime::session::domain_schedule::ScheduleOrigin {
        use querymt_agent_runtime::session::domain_schedule::ScheduleOrigin;
        ScheduleOrigin::Peer {
            host: self.key.host.to_string(),
            peer: self.key.peer.to_string(),
        }
    }

    fn denied(&self, session: &SessionHandle, reason: &'static str) -> AgentError {
        let (provider, model) = session.llm_config().map_or(("", ""), |config| {
            (config.provider.as_str(), config.model.as_str())
        });
        tracing::warn!(
            peer = %self.key.peer,
            session_id = %session.session().public_id,
            provider,
            model,
            provider_node = session.provider_node_id().unwrap_or(""),
            reason,
            "mesh turn denied"
        );
        AgentError::MeshAccessDenied
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn test_peer(
        key: PeerGrantKey,
        pinned: PeerGrant,
        store: Arc<dyn querymt_remote::peer_access::GrantStore>,
    ) -> Arc<Self> {
        Self::test_peer_with_pass(key, pinned, store, None)
    }

    #[cfg(any(test, feature = "test-support"))]
    pub(crate) fn test_peer_with_pass(
        key: PeerGrantKey,
        pinned: PeerGrant,
        store: Arc<dyn querymt_remote::peer_access::GrantStore>,
        pass: Option<querymt_remote::ModelPass>,
    ) -> Arc<Self> {
        Arc::new(Self {
            key,
            pinned,
            changes: parking_lot::Mutex::new(store.subscribe_changes()),
            store,
            pass,
            mesh: Default::default(),
        })
    }

    #[cfg(test)]
    pub(crate) fn test_authority(
        pinned: PeerGrant,
        store: Arc<dyn querymt_remote::peer_access::GrantStore>,
    ) -> querymt_agent_runtime::agent::session_actor::TurnAuthority {
        use querymt_remote::NodeId;
        querymt_agent_runtime::agent::session_actor::TurnAuthority::External(Arc::new(Self {
            key: PeerGrantKey {
                host: NodeId::from_peer_id(libp2p::PeerId::random()),
                peer: NodeId::from_peer_id(libp2p::PeerId::random()),
            },
            pinned,
            changes: parking_lot::Mutex::new(store.subscribe_changes()),
            store,
            pass: None,
            mesh: Default::default(),
        }))
    }
}

impl std::fmt::Debug for PeerTurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PeerTurn")
            .field("key", &self.key)
            .finish_non_exhaustive()
    }
}

/// The principal of a peer as a schedule or a delegation stored it.
pub(crate) async fn stored_principal(
    host: &str,
    peer: &str,
    mesh: Option<&querymt_remote::MeshHandle>,
) -> Result<Arc<dyn TurnPrincipal>, AgentError> {
    Ok(Arc::new(PeerTurn::from_stored(host, peer, mesh).await?))
}

/// The authority of a stored origin against an explicit mesh, for the tests
/// whose mesh is not the provider's.
#[cfg(test)]
pub(crate) async fn stored_authority(
    origin: querymt_agent_runtime::session::domain_schedule::ScheduleOrigin,
    mesh: Option<&querymt_remote::MeshHandle>,
) -> Result<querymt_agent_runtime::agent::session_actor::TurnAuthority, AgentError> {
    use querymt_agent_runtime::agent::session_actor::TurnAuthority;
    use querymt_agent_runtime::session::domain_schedule::ScheduleOrigin;
    match origin {
        ScheduleOrigin::Local => Ok(TurnAuthority::Local),
        ScheduleOrigin::Peer { host, peer } => Ok(TurnAuthority::External(
            stored_principal(&host, &peer, mesh).await?,
        )),
    }
}

/// What a peer's interaction request keeps from authorization to the check
/// after it took the session's interaction lock.
struct PeerInteractionCheck {
    key: PeerGrantKey,
    pinned: PeerGrant,
    changes: Option<tokio::sync::broadcast::Receiver<querymt_remote::peer_access::PolicyChange>>,
}

impl InteractionCheck for PeerInteractionCheck {
    fn recheck(self: Box<Self>) -> Result<(), AgentError> {
        use querymt_remote::peer_access::{PolicyChange, PolicyEffect};
        use tokio::sync::broadcast::error::TryRecvError;

        let Some(mut changes) = self.changes else {
            return Ok(());
        };
        loop {
            match changes.try_recv() {
                Ok(PolicyChange {
                    key,
                    effect: PolicyEffect::Grant(grant),
                }) if key == self.key => {
                    check_grant(&self.pinned, &grant, None)?;
                }
                Ok(_) => {}
                Err(TryRecvError::Empty) => return Ok(()),
                Err(_) => return Err(AgentError::MeshAccessDenied),
            }
        }
    }
}

#[async_trait]
impl TurnPrincipal for PeerTurn {
    fn origin(&self) -> OriginId {
        OriginId::of(&self.schedule_origin())
    }

    fn origin_label(&self) -> &'static str {
        "peer"
    }

    async fn check(&self, binding: Option<(&str, &str)>) -> Result<(), AgentError> {
        self.grant_for(binding).await.map(|_| ())
    }

    async fn check_mutation(&self) -> Result<(), AgentError> {
        self.schedule_mutation().await
    }

    async fn check_session_mutation(&self) -> Result<(), AgentError> {
        self.session_mutation().await
    }

    async fn revoked(&self, binding: Option<(&str, &str)>) -> AgentError {
        let changes = self
            .changes
            .lock()
            .take()
            .or_else(|| self.store.subscribe_changes());
        querymt_remote::peer_access::wait_for_policy_loss(
            self.store.as_ref(),
            &self.key,
            changes,
            |grant| check_grant(&self.pinned, grant, binding),
            || AgentError::MeshAccessDenied,
        )
        .await
    }

    fn policy(&self) -> TurnPolicy {
        let restricted = self.pinned != PeerGrant::Full;
        TurnPolicy {
            restricted,
            confined_read: restricted
                && self.pinned.allows_filesystem()
                && cfg!(target_os = "linux"),
        }
    }

    fn allows_tool(&self, name: &str) -> bool {
        let policy = self.policy();
        if policy.restricted {
            return match name {
                "delegate" => true,
                "read_tool" => policy.confined_read,
                "shell" => self.allows_shell(),
                _ => false,
            };
        }
        // These routes can outlive the turn and do not preserve its origin.
        !matches!(name, "route_delegation_to_peer" | "use_remote_provider")
    }

    fn host_binding<'a>(&self, session: &'a SessionHandle) -> Option<(&'a str, &'a str)> {
        // A model on the peer's node, or one the peer lends through a pass, is
        // governed by that node's grant for the peer, not by this host's model
        // grant. `admit_session` refuses a pass that does not match the
        // session's binding.
        if self.is_peer_node(session.provider_node_id()) || self.pass.is_some() {
            return None;
        }
        session
            .llm_config()
            .map(|config| (config.provider.as_str(), config.model.as_str()))
    }

    fn admit_session(
        self: Arc<Self>,
        session: SessionHandle,
        context_fallback: Option<usize>,
    ) -> Result<SessionHandle, AgentError> {
        let grant = &self.pinned;
        let Some(config) = session.llm_config() else {
            return Err(self.denied(&session, "the session has no model"));
        };
        let node = session.provider_node_id();
        let host = self.key.host.to_string();
        let third_node = node.is_some_and(|node| {
            node != crate::mesh_provider::LOCAL_PROVIDER_NODE
                && node != host
                && !self.is_peer_node(Some(node))
        });
        // A pass lends the submitter's own access on a third node for this one
        // session and binding. It must name exactly what this turn runs, so a
        // pass that matches anything else refuses the turn: it never falls
        // back to this host's access.
        if let Some(pass) = self.pass() {
            let expect = querymt_remote::ModelPassExpectation {
                issuer: Some(&self.key.peer.to_string()),
                audience: Some(&host),
                model_node: node,
                provider: Some(&config.provider),
                model: Some(&config.model),
                session_id: Some(&session.session().public_id),
            };
            if !third_node || pass.verify_now(&expect).is_err() {
                return Err(self.denied(&session, "the model pass does not match this turn"));
            }
        }
        // A model on the prompting peer's own node runs under the grant that
        // node gives this host, not under this host's model grant.
        if !self.is_peer_node(node) {
            if third_node {
                // Below Full access, a third node's model needs the submitter's
                // pass. Full access may use this host's own access there.
                if self.pass().is_none() && *grant != PeerGrant::Full {
                    return Err(self.denied(
                        &session,
                        "a third node's model needs a model pass or Full access",
                    ));
                }
            } else if !grant.allows_model(&config.provider, &config.model) {
                return Err(self.denied(&session, "the grant does not include the model"));
            }
        }
        // The principal holds the mesh state it meters under (one admission
        // per turn).
        let _ = self.mesh.set(session.session_provider().mesh_state());
        Ok(session.with_principal(self, context_fallback))
    }

    fn routes_off_host(&self, node: Option<&str>) -> bool {
        // `admit_session` admits only the combinations that may leave this host:
        // the peer's own node, or a third node under a pass or Full access.
        node.is_some_and(|node| {
            node != crate::mesh_provider::LOCAL_PROVIDER_NODE && node != self.key.host.to_string()
        })
    }

    fn request_for<'a>(&self, request: ProviderRequest<'a>) -> ProviderRequest<'a> {
        // Only this peer's own turn carries its pass, and only to the node it names.
        let extras = self.pass.clone().map(|pass| {
            let mut extras = querymt_agent_core::type_map::TypeMap::new();
            extras.insert(pass);
            Arc::new(extras)
        });
        request.with_route_extras(extras)
    }

    fn wrap_provider(
        &self,
        built: ProviderSnapshot,
        binding: (&str, &str),
        context_fallback: Option<usize>,
    ) -> Result<ProviderSnapshot, SessionError> {
        let mesh = self
            .mesh
            .get()
            .and_then(|state| state.handle())
            .ok_or_else(|| {
                SessionError::InvalidOperation("mesh access store unavailable".into())
            })?;
        if mesh.peer_id() != self.key.host.as_peer_id() {
            return Err(SessionError::InvalidOperation(
                "mesh access store unavailable".into(),
            ));
        }
        let store = mesh.quota_store().clone();
        let quota_inputs = built.quota_inputs(context_fallback);
        let binding = (binding.0.to_string(), binding.1.to_string());
        Ok(built.map_provider(|inner| {
            Arc::new(super::provider_host_backend::hosted_provider(
                inner,
                self,
                store,
                binding,
                quota_inputs,
            ))
        }))
    }

    fn interaction_scope(&self) -> InteractionScope {
        InteractionScope {
            // ACP verifiers and connection IDs are scoped to the sending peer.
            prefix: format!("mesh:{}:", self.key.peer),
        }
    }

    async fn open_interaction(&self) -> Result<Box<dyn InteractionCheck>, AgentError> {
        let changes = self.store.subscribe_peer_changes(&self.key);
        self.grant().await?;
        Ok(Box::new(PeerInteractionCheck {
            key: self.key.clone(),
            pinned: self.pinned.clone(),
            changes,
        }))
    }

    fn reach(&self) -> PrincipalReach {
        Self::reach_of(&self.pinned)
    }

    fn can_control(&self, turn: PrincipalReach) -> bool {
        // `check_grant(turn's pinned, caller's pinned, None)`: the turn's
        // grant must still hold under what the caller's grant is pinned to.
        self.pinned.allows_sessions() && self.reach().covers(turn)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every grant a turn or a caller can be pinned at, as `check_grant`
    /// tells them apart without a binding.
    fn grants() -> Vec<PeerGrant> {
        let mut grants = vec![PeerGrant::None, PeerGrant::Full];
        for sessions in [false, true] {
            for filesystem in [false, true] {
                for shell in [false, true] {
                    grants.push(PeerGrant::Custom {
                        sessions,
                        filesystem,
                        shell,
                        providers: Vec::new(),
                    });
                }
            }
        }
        grants
    }

    /// The comparison reads no store.
    struct NoStore;
    #[async_trait]
    impl querymt_remote::peer_access::GrantStore for NoStore {
        async fn grant(
            &self,
            _: &PeerGrantKey,
        ) -> Result<
            querymt_remote::peer_access::PeerGrantState,
            querymt_remote::peer_access::GrantStoreError,
        > {
            unreachable!("can_control reads no store")
        }
        async fn replace_grant(
            &self,
            _: &PeerGrantKey,
            _: uuid::Uuid,
            _: PeerGrant,
        ) -> Result<
            querymt_remote::peer_access::PeerGrantState,
            querymt_remote::peer_access::GrantStoreError,
        > {
            unreachable!("can_control writes no grant")
        }
        async fn managed_peers(
            &self,
            _: &querymt_remote::NodeId,
        ) -> Result<Vec<querymt_remote::NodeId>, querymt_remote::peer_access::GrantStoreError>
        {
            Ok(Vec::new())
        }
    }

    /// `can_control` over two reaches decides what the grant comparison it
    /// replaced decided, for every pair of pinned grants.
    #[test]
    fn can_control_by_reach_matches_the_grant_comparison() {
        let store: Arc<dyn querymt_remote::peer_access::GrantStore> = Arc::new(NoStore);
        let key = PeerGrantKey {
            host: querymt_remote::NodeId::from_peer_id(libp2p::PeerId::random()),
            peer: querymt_remote::NodeId::from_peer_id(libp2p::PeerId::random()),
        };
        for caller in grants() {
            for turn in grants() {
                let expected = check_grant(&turn, &caller, None).is_ok();
                let caller_turn = PeerTurn::test_peer(key.clone(), caller.clone(), store.clone());
                let turn_turn = PeerTurn::test_peer(key.clone(), turn.clone(), store.clone());
                assert_eq!(
                    caller_turn.can_control(turn_turn.reach()),
                    expected,
                    "caller {caller:?}, turn {turn:?}"
                );
            }
        }
    }
}
