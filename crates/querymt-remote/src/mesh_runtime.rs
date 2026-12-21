use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use futures_util::StreamExt as _;
use kameo::remote;
use libp2p::swarm::{NetworkBehaviour, SwarmEvent};
use libp2p::{Multiaddr, PeerId};
use tokio::sync::{mpsc, oneshot};

use crate::mesh_bootstrap::{MeshBootstrapContext, finalize_bootstrap, prepare_runtime_bootstrap};
use crate::mesh_events::{
    MeshConnections, apply_iroh_scope_leave, attach_iroh_scope_routes, connection_route_plan,
    connection_transport, handle_connection_closed, handle_connection_established,
    handle_mdns_discovered, handle_mdns_expired, is_private_network_addr,
    log_kameo_messaging_event, peer_id_from_multiaddr, reconnect_backoff_duration, record_lan_peer,
    refresh_mesh_state_known_peers, run_re_registration_task, seed_scoped_dial_peer,
    should_dial_peer_command,
};
use crate::mesh_runtime_support::{DialReason, SwarmCommand, resolve_local_hostname};
use crate::{
    LanDiscovery, MeshError, MeshHandle, MeshRuntimeConfig, MeshRuntimeHandle, MeshScopeId,
    MeshTransportKind, MeshTransportMode, SignedInviteGrant,
};

/// Holds the `NetworkBehaviour` derive for [`UnifiedMeshBehaviour`], and nothing else.
///
/// The `mdns` field is a `Toggle<mdns::tokio::Behaviour>` whose connection handler is
/// `dummy::ConnectionHandler`, with `Infallible` events in both directions. The derive
/// still emits arms that pass those values on (`on_connection_handler_event` and
/// `poll`'s `map_in`), and rustc 1.100 reports that as `unreachable_code`. Lint
/// attributes on the struct don't reach the generated impls, so the allow is scoped to
/// this module to keep it away from our own code.
///
/// FIXME: remove this allow once `libp2p-swarm-derive` stops emitting code for
/// uninhabited handler events (it still does in 0.36.0, which only raises the MSRV).
/// Report or fix it upstream in rust-libp2p, then delete the allow and inline the
/// struct back into the parent module.
#[allow(
    unreachable_code,
    reason = "NetworkBehaviour derive emits arms for the mdns dummy handler's Infallible events"
)]
mod unified_behaviour {
    use libp2p::swarm::{NetworkBehaviour, behaviour::toggle::Toggle};

    use crate::mesh_ingress::{Egress, SharingWire};

    #[derive(NetworkBehaviour)]
    pub(super) struct GuardedMessaging {
        pub(super) egress: Egress,
        pub(super) sharing: SharingWire,
    }

    #[derive(NetworkBehaviour)]
    pub(super) struct UnifiedMeshBehaviour {
        pub(super) kameo: GuardedMessaging,
        pub(super) mdns: Toggle<libp2p::mdns::tokio::Behaviour>,
    }
}
use unified_behaviour::{
    GuardedMessaging, GuardedMessagingEvent, UnifiedMeshBehaviour, UnifiedMeshBehaviourEvent,
};

use crate::mesh_handle::MeshPolicy;
use crate::mesh_ingress::{Egress, InboundRouter, MeshIngress, SharingWire};
use crate::peer_access::quota::QuotaStore;

fn kameo_behaviour(
    peer: PeerId,
    timeout: std::time::Duration,
    gate: &Arc<dyn MeshIngress>,
) -> GuardedMessaging {
    GuardedMessaging {
        egress: Egress(remote::Behaviour::new(peer, messaging_config(timeout))),
        sharing: SharingWire::new(Arc::clone(gate), timeout),
    }
}

#[cfg(test)]
pub(crate) fn guarded_test_behaviour(
    peer: PeerId,
    gate: Arc<dyn MeshIngress>,
) -> impl NetworkBehaviour {
    kameo_behaviour(peer, std::time::Duration::from_secs(3), &gate)
}

pub(crate) fn messaging_config(request_timeout: std::time::Duration) -> remote::messaging::Config {
    remote::messaging::Config::default()
        .with_request_timeout(request_timeout)
        .with_request_size_maximum(crate::provider_transport::MESH_MESSAGE_SIZE_MAXIMUM)
        .with_response_size_maximum(crate::provider_transport::MESH_MESSAGE_SIZE_MAXIMUM)
}

async fn next_mesh_event<B: NetworkBehaviour>(
    swarm: &mut libp2p::Swarm<B>,
) -> SwarmEvent<B::ToSwarm> {
    // Kameo 0.22 polls one command at a time but does not self-wake after
    // Unregister/LookupLocal. Queued commands can then sleep indefinitely on
    // idle meshes. Re-poll locally until upstream drains its command queue;
    // this watchdog sends no network traffic and never replays requests.
    let mut poll_tick = tokio::time::interval(std::time::Duration::from_millis(100));
    poll_tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);
    loop {
        tokio::select! {
            _ = poll_tick.tick() => {},
            event = swarm.select_next_some() => return event,
        }
    }
}

fn iroh_transport_config(config: &MeshRuntimeConfig) -> libp2p_iroh::TransportConfig {
    libp2p_iroh::TransportConfig {
        timeout: config.request_timeout,
        enable_gso: config.iroh_gso,
        dns_resolver: config.iroh_dns.as_ref().map(crate::IrohDnsConfig::resolver),
        ..Default::default()
    }
}

/// Present this node's trust-scope tokens to a newly connected peer. Hosts
/// that do not know the scopes or the protocol ignore them.
fn present_trust_tokens(
    swarm: &mut libp2p::Swarm<UnifiedMeshBehaviour>,
    peer: PeerId,
    tokens: Vec<String>,
    events: tokio::sync::broadcast::Sender<crate::MeshEvent>,
    retry: mpsc::WeakUnboundedSender<SwarmCommand>,
    session: u64,
    attempt: u32,
) {
    use crate::mesh_ingress::{SharingRequest, SharingResponse};
    let (tx, rx) = oneshot::channel();
    swarm
        .behaviour_mut()
        .kameo
        .sharing
        .send(peer, SharingRequest::Trust(tokens), tx);
    tokio::spawn(async move {
        let result = rx.await;
        match &result {
            Ok(Ok(SharingResponse::Trust(scopes))) if !scopes.is_empty() => {
                log::info!("Peer {peer} admitted this node to trust scope(s): {scopes:?}");
                // Access on that host changed; let consumers refresh.
                let _ = events.send(crate::MeshEvent::Discovered(peer));
            }
            Ok(Ok(SharingResponse::Trust(_))) => {
                log::debug!("Peer {peer} accepted no trust tokens");
            }
            Ok(Ok(other)) => log::debug!("Trust presentation to {peer} not completed: {other:?}"),
            Ok(Err(error)) => log::debug!("Trust presentation to {peer} failed: {error}"),
            Err(_) => {}
        }
        let Ok(result) = result else {
            return;
        };
        if !trust_presentation_retryable(&result) {
            return;
        }
        let Some(delay) = trust_retry_delay(attempt) else {
            log::warn!("Peer {peer} stayed too busy to verify this node's trust tokens");
            return;
        };
        tokio::time::sleep(delay).await;
        // The swarm loop drops the retry if this connection session ended.
        if let Some(retry) = retry.upgrade() {
            let _ = retry.send(SwarmCommand::PresentTrust {
                peer,
                session,
                attempt: attempt + 1,
            });
        }
    });
}

/// Attempts after the first before giving up on a busy host.
const MAX_TRUST_RETRIES: u32 = 5;

/// Backoff before retry `attempt + 1`: 1s, 2s, 4s, 8s, 16s.
fn trust_retry_delay(attempt: u32) -> Option<std::time::Duration> {
    (attempt < MAX_TRUST_RETRIES).then(|| std::time::Duration::from_secs(1 << attempt))
}

/// Whether a trust presentation failed only because the exchange was busy or
/// timed out. A verified reply, even an empty one, is final.
fn trust_presentation_retryable(
    result: &Result<crate::mesh_ingress::SharingResponse, crate::mesh_ingress::SharingCallError>,
) -> bool {
    use crate::mesh_ingress::{SharingCallError, SharingRejection, SharingResponse};
    matches!(
        result,
        Ok(SharingResponse::TrustBusy)
            | Err(SharingCallError::Rejected(SharingRejection::Busy))
            | Err(SharingCallError::Transport(
                libp2p::request_response::OutboundFailure::Timeout
            ))
    )
}

async fn finish_swarm_shutdown<F, T>(
    endpoint_close: Option<F>,
    teardown: T,
    completion: Option<oneshot::Sender<()>>,
) where
    F: std::future::Future<Output = ()>,
{
    if let Some(endpoint_close) = endpoint_close {
        endpoint_close.await;
    }
    drop(teardown);
    if let Some(completion) = completion {
        let _ = completion.send(());
    }
}

/// Start a mesh that decides every protected request by the sender's grant.
///
/// Grants and quotas live in the mesh state file beside the node identity,
/// shared with mesh membership. Use [`bootstrap_mesh_runtime_with_policy`] to
/// bring a policy store, including `MeshAccessStore::new(MeshStateStore::in_memory())`
/// for a node whose grants live only as long as the process.
pub async fn bootstrap_mesh_runtime(
    config: &MeshRuntimeConfig,
) -> Result<MeshRuntimeHandle, MeshError> {
    let owner = crate::mesh_bootstrap::open_mesh_state(config.identity_file.as_deref())?;
    let store: Arc<dyn QuotaStore> = Arc::new(crate::MeshAccessStore::new(owner.clone()));
    bootstrap_with_store(config, store, Some(owner))
        .await
        .map(MeshRuntimeHandle::new)
}

/// Bootstrap a mesh with a single policy store for this host identity.
/// The store must support committed policy-change subscriptions for metered sharing.
/// The caller owns initialization and exclusive startup reconciliation of the store.
pub async fn bootstrap_mesh_runtime_with_policy(
    config: &MeshRuntimeConfig,
    store: Arc<dyn QuotaStore>,
) -> Result<MeshRuntimeHandle, MeshError> {
    if store.subscribe_changes().is_none() {
        return Err(MeshError::SwarmError(
            "mesh requires a quota store with policy change tracking (GrantStore::subscribe_changes)"
                .into(),
        ));
    }
    bootstrap_with_store(config, store, None)
        .await
        .map(MeshRuntimeHandle::new)
}

/// `state_owner` is the mesh state file opened by [`bootstrap_mesh_runtime`]: it
/// is the handle's membership store, and the node reconciles its quotas at startup.
async fn bootstrap_with_store(
    config: &MeshRuntimeConfig,
    policy_store: Arc<dyn QuotaStore>,
    state_owner: Option<Arc<parking_lot::RwLock<crate::MeshStateStore>>>,
) -> Result<MeshHandle, MeshError> {
    config
        .validate()
        .map_err(|error| MeshError::SwarmError(error.to_string()))?;
    let has_lan = config.has_lan();
    let has_iroh = config.has_iroh();

    if !has_lan && !has_iroh {
        return Err(MeshError::SwarmError(
            "no transport enabled in MeshRuntimeConfig".to_string(),
        ));
    }

    let transport_mode = match (has_lan, has_iroh) {
        (true, false) => MeshTransportMode::Lan,
        (false, true) => MeshTransportMode::Iroh,
        (true, true) => MeshTransportMode::Composite,
        _ => unreachable!(),
    };

    let ctx = prepare_runtime_bootstrap(
        config.identity_file.as_deref(),
        &config.peers,
        resolve_local_hostname(),
        has_iroh,
    )?;

    let MeshBootstrapContext {
        keypair,
        peer_events_tx,
        routes,
        known_peers,
        re_register_fns,
        local_hostname,
        invite_store,
        mesh_state_store,
    } = ctx;

    let reconcile = state_owner.is_some();
    let mesh_state_store = state_owner.or(mesh_state_store);
    if reconcile {
        let host = crate::NodeId::from_peer_id(keypair.public().to_peer_id());
        policy_store
            .reconcile_startup(&host)
            .await
            .map_err(|error| {
                MeshError::SwarmError(format!("failed to reconcile mesh quotas: {error}"))
            })?;
    }
    let access_defaults = policy_store.access_defaults();
    match &access_defaults {
        Some(defaults) => defaults
            .configure(
                crate::NodeId::from_peer_id(keypair.public().to_peer_id()),
                &config.access,
            )
            .map_err(MeshError::SwarmError)?,
        None if config.access != crate::peer_access::MeshAccessConfig::default() => {
            return Err(MeshError::SwarmError(
                "mesh access defaults need a policy store that supports them (MeshAccessStore)"
                    .into(),
            ));
        }
        None => {}
    }
    let trust_tokens = access_defaults
        .as_ref()
        .map(crate::peer_access::AccessDefaults::own_tokens)
        .unwrap_or_default();
    let policy = MeshPolicy {
        router: Arc::new(InboundRouter::new(
            keypair.public().to_peer_id(),
            policy_store.clone(),
        )),
        store: policy_store,
    };
    let ingress: Arc<dyn MeshIngress> = policy.router.clone();
    let peer_events_tx_loop = peer_events_tx.clone();
    let known_peers_loop = Arc::clone(&known_peers);
    let routes_loop = Arc::clone(&routes);
    let (re_register_tx, re_register_rx) = mpsc::channel(1);
    tokio::spawn(run_re_registration_task(
        re_register_rx,
        Arc::clone(&re_register_fns),
    ));

    let enable_mdns = has_lan
        && config
            .lan
            .as_ref()
            .is_some_and(|l| matches!(l.discovery, LanDiscovery::Mdns));

    let lan_listen_addr = config
        .lan
        .as_ref()
        .and_then(|l| l.listen.as_deref())
        .unwrap_or("/ip4/0.0.0.0/tcp/0");

    // Configured scopes of meshes this node has left: the saved leave stands
    // until an explicit join, whatever invite the configuration names.
    let mut left_config_scopes: HashSet<String> = HashSet::new();
    let was_left = |mesh_id: &str| {
        mesh_state_store
            .as_ref()
            .is_some_and(|store| configured_mesh_was_left(&store.read(), mesh_id))
    };
    for scope in &config.iroh_scopes {
        if was_left(&scope.mesh_id) {
            left_config_scopes.insert(scope.mesh_id.clone());
        }
    }
    let iroh_invites: Vec<(SignedInviteGrant, String)> = if has_iroh {
        let mut invites = Vec::new();
        for scope in &config.iroh_scopes {
            if let Some(ref invite_str) = scope.invite {
                let grant = SignedInviteGrant::decode(invite_str).map_err(|e| {
                    MeshError::SwarmError(format!(
                        "invalid invite for scope '{}': {e}",
                        scope.mesh_id
                    ))
                })?;
                let invite_mesh_id = crate::invite::mesh_id_for(
                    &grant.grant.inviter_peer_id,
                    grant.grant.mesh_name.as_deref(),
                );
                if left_config_scopes.contains(&scope.mesh_id) || was_left(&invite_mesh_id) {
                    log::info!(
                        "Not reconnecting to mesh '{}': it was left (join it again to return)",
                        scope.mesh_id
                    );
                    left_config_scopes.insert(scope.mesh_id.clone());
                    continue;
                }
                invites.push((grant, scope.mesh_id.clone()));
            }
        }
        invites
    } else {
        Vec::new()
    };

    let mesh_state_store_loop = mesh_state_store.clone();

    let mut iroh_endpoint = None;
    let mut swarm: libp2p::Swarm<UnifiedMeshBehaviour> = if has_lan && has_iroh {
        let iroh_config = iroh_transport_config(config);
        let iroh_transport = libp2p_iroh::Transport::with_config(Some(&keypair), iroh_config)
            .await
            .map_err(|e| MeshError::SwarmError(format!("iroh transport init failed: {e}")))?;
        iroh_endpoint = Some(iroh_transport.endpoint().clone());

        libp2p::SwarmBuilder::with_existing_identity(keypair.clone())
            .with_tokio()
            .with_tcp(
                libp2p::tcp::Config::default(),
                libp2p::noise::Config::new,
                libp2p::yamux::Config::default,
            )
            .map_err(|e| MeshError::SwarmError(e.to_string()))?
            .with_quic()
            .with_other_transport(move |_| iroh_transport)
            .map_err(|e: std::convert::Infallible| -> MeshError { match e {} })?
            .with_behaviour(|key| {
                let local_peer_id = key.public().to_peer_id();
                let kameo_behaviour =
                    kameo_behaviour(local_peer_id, config.request_timeout, &ingress);
                let mdns_behaviour = if enable_mdns {
                    let mdns_config = libp2p::mdns::Config {
                        ttl: std::time::Duration::from_secs(30),
                        query_interval: std::time::Duration::from_secs(15),
                        ..libp2p::mdns::Config::default()
                    };
                    Some(libp2p::mdns::tokio::Behaviour::new(
                        mdns_config,
                        local_peer_id,
                    )?)
                } else {
                    None
                };
                Ok(UnifiedMeshBehaviour {
                    kameo: kameo_behaviour,
                    mdns: mdns_behaviour.into(),
                })
            })
            .map_err(|e: libp2p::BehaviourBuilderError| MeshError::SwarmError(e.to_string()))?
            .with_swarm_config(|c| {
                c.with_idle_connection_timeout(std::time::Duration::from_secs(300))
            })
            .build()
    } else if has_lan {
        libp2p::SwarmBuilder::with_existing_identity(keypair.clone())
            .with_tokio()
            .with_tcp(
                libp2p::tcp::Config::default(),
                libp2p::noise::Config::new,
                libp2p::yamux::Config::default,
            )
            .map_err(|e| MeshError::SwarmError(e.to_string()))?
            .with_quic()
            .with_behaviour(|key| {
                let local_peer_id = key.public().to_peer_id();
                let kameo_behaviour =
                    kameo_behaviour(local_peer_id, config.request_timeout, &ingress);
                let mdns_behaviour = if enable_mdns {
                    let mdns_config = libp2p::mdns::Config {
                        ttl: std::time::Duration::from_secs(30),
                        query_interval: std::time::Duration::from_secs(15),
                        ..libp2p::mdns::Config::default()
                    };
                    Some(libp2p::mdns::tokio::Behaviour::new(
                        mdns_config,
                        local_peer_id,
                    )?)
                } else {
                    None
                };
                Ok(UnifiedMeshBehaviour {
                    kameo: kameo_behaviour,
                    mdns: mdns_behaviour.into(),
                })
            })
            .map_err(|e: libp2p::BehaviourBuilderError| MeshError::SwarmError(e.to_string()))?
            .with_swarm_config(|c| {
                c.with_idle_connection_timeout(std::time::Duration::from_secs(300))
            })
            .build()
    } else {
        let iroh_config = iroh_transport_config(config);
        let iroh_transport = libp2p_iroh::Transport::with_config(Some(&keypair), iroh_config)
            .await
            .map_err(|e| MeshError::SwarmError(format!("iroh transport init failed: {e}")))?;
        iroh_endpoint = Some(iroh_transport.endpoint().clone());

        let local_peer_id = iroh_transport.peer_id;
        let behaviour = UnifiedMeshBehaviour {
            kameo: kameo_behaviour(local_peer_id, config.request_timeout, &ingress),
            mdns: None.into(),
        };

        libp2p::Swarm::new(
            libp2p::Transport::boxed(iroh_transport),
            behaviour,
            local_peer_id,
            libp2p::swarm::Config::with_executor(Box::new(|fut| {
                tokio::spawn(fut);
            }))
            .with_idle_connection_timeout(std::time::Duration::from_secs(300)),
        )
    };

    swarm
        .behaviour()
        .kameo
        .egress
        .0
        .try_init_global()
        .map_err(|e| MeshError::SwarmError(e.to_string()))?;

    let local_peer_id = *swarm.local_peer_id();

    if has_lan {
        swarm
            .listen_on(
                lan_listen_addr
                    .parse()
                    .map_err(|e: libp2p::multiaddr::Error| MeshError::InvalidListenAddr {
                        addr: lan_listen_addr.to_string(),
                        reason: e.to_string(),
                    })?,
            )
            .map_err(|e| MeshError::SwarmError(e.to_string()))?;
    }

    if has_iroh {
        swarm
            .listen_on(Multiaddr::empty())
            .map_err(|e| MeshError::SwarmError(e.to_string()))?;
    }

    for peer_addr in &config.peers {
        let addr: Multiaddr = peer_addr.parse().expect("validated above");
        match swarm.dial(addr.clone()) {
            Ok(_) => log::info!("Dialing bootstrap peer: {}", addr),
            Err(e) => log::warn!("Failed to dial bootstrap peer {}: {}", addr, e),
        }
    }

    for (invite, mesh_id) in &iroh_invites {
        let inviter_addr: Multiaddr = format!("/p2p/{}", invite.grant.inviter_peer_id)
            .parse()
            .map_err(|e: libp2p::multiaddr::Error| {
                MeshError::SwarmError(format!(
                    "invalid inviter PeerId '{}': {}",
                    invite.grant.inviter_peer_id, e
                ))
            })?;
        match swarm.dial(inviter_addr.clone()) {
            Ok(_) => log::info!(
                "Dialing inviter via iroh relay: {} (mesh: {})",
                inviter_addr,
                mesh_id,
            ),
            Err(e) => log::warn!("Failed to dial inviter {}: {}", inviter_addr, e),
        }
    }

    let mut reconnect_targets: HashSet<PeerId> = HashSet::new();
    let mut reconnect_targets_by_scope: HashMap<String, HashSet<PeerId>> = HashMap::new();

    for (invite, mesh_id) in &iroh_invites {
        if let Ok(inviter_pid) = invite.grant.inviter_peer_id.parse::<PeerId>() {
            reconnect_targets.insert(inviter_pid);
            reconnect_targets_by_scope
                .entry(mesh_id.clone())
                .or_default()
                .insert(inviter_pid);
        }
    }

    for peer_addr in &config.peers {
        if let Ok(addr) = peer_addr.parse::<Multiaddr>()
            && let Some(peer_id) = peer_id_from_multiaddr(&addr)
        {
            reconnect_targets.insert(peer_id);
        }
    }

    if let Some(ref ms) = mesh_state_store_loop {
        let store = ms.read();
        for mesh_id in store.active_mesh_ids() {
            for peer in store.reconnect_peers_for_mesh(&mesh_id) {
                if let Ok(pid) = peer.peer_id.parse::<PeerId>() {
                    reconnect_targets.insert(pid);
                    reconnect_targets_by_scope
                        .entry(mesh_id.clone())
                        .or_default()
                        .insert(pid);
                }
            }
        }
    }

    reconnect_targets.remove(&local_peer_id);

    let (swarm_cmd_tx, mut swarm_cmd_rx) = mpsc::unbounded_channel::<SwarmCommand>();
    // Weak, so the loop's own retries never keep the command channel open.
    let trust_retry_tx = swarm_cmd_tx.downgrade();
    let has_lan_loop = has_lan;
    let has_iroh_loop = has_iroh;

    let diagnostics = crate::iroh_diagnostics::IrohDiagnostics::new(iroh_endpoint.clone());
    let diagnostics_loop = diagnostics.clone();
    tokio::spawn(async move {
        let mut pending_dials: HashSet<PeerId> = HashSet::new();
        let mut connections = MeshConnections::new();
        let mut reconnect_attempts: HashMap<PeerId, u32> = HashMap::new();
        let mut reconnect_next_due: HashMap<PeerId, tokio::time::Instant> = HashMap::new();
        // Each connected peer's session, so trust retries stop when it disconnects.
        let mut trust_sessions: HashMap<PeerId, u64> = HashMap::new();
        let mut next_trust_session: u64 = 0;
        let mut peer_iroh_scope_loop: HashMap<PeerId, MeshScopeId> = reconnect_targets_by_scope
            .iter()
            .flat_map(|(mesh_id, pids)| {
                pids.iter().map(move |pid| {
                    (
                        *pid,
                        MeshScopeId::Iroh {
                            mesh_id: mesh_id.clone(),
                        },
                    )
                })
            })
            .collect();
        let mut reconnect_tick = tokio::time::interval(std::time::Duration::from_secs(5));
        reconnect_tick.tick().await;

        loop {
            tokio::select! {
                _ = reconnect_tick.tick(), if has_iroh_loop => {
                    let now = tokio::time::Instant::now();
                    for peer_id in reconnect_targets.iter().copied().collect::<Vec<_>>() {
                        if peer_id == local_peer_id {
                            continue;
                        }
                        if !should_dial_peer_command(&peer_id, DialReason::Reconnect, &peer_iroh_scope_loop, has_iroh_loop)
                            || swarm.is_connected(&peer_id)
                            || pending_dials.contains(&peer_id)
                            || reconnect_next_due.get(&peer_id).is_some_and(|due| *due > now)
                        {
                            continue;
                        }

                        let addr: Multiaddr = format!("/p2p/{peer_id}").parse().expect("valid /p2p addr");
                        match swarm.dial(addr) {
                            Ok(_) => { pending_dials.insert(peer_id); }
                            Err(e) => {
                                let attempt = reconnect_attempts.entry(peer_id).or_insert(0);
                                *attempt = attempt.saturating_add(1);
                                let delay = reconnect_backoff_duration(*attempt);
                                reconnect_next_due.insert(peer_id, now + delay);
                                log::warn!("Reconnect dial failed (unified, peer={}, attempt={}): {}", peer_id, *attempt, e);
                            }
                        }
                    }
                }
                Some(cmd) = swarm_cmd_rx.recv() => {
                    match cmd {
                        SwarmCommand::DialPeer { peer_id, scope, reason } => {
                            if !has_iroh_loop {
                                continue;
                            }
                            seed_scoped_dial_peer(peer_id, scope, &mut reconnect_targets_by_scope, &mut peer_iroh_scope_loop);
                            if !should_dial_peer_command(&peer_id, reason, &peer_iroh_scope_loop, has_iroh_loop) {
                                continue;
                            }
                            reconnect_targets.insert(peer_id);
                            if matches!(reason, DialReason::Manual | DialReason::Reconnect)
                                && reconnect_next_due.get(&peer_id).is_some_and(|due| *due > tokio::time::Instant::now()) {
                                continue;
                            }
                            if swarm.is_connected(&peer_id) {
                                if let Some(scope) = peer_iroh_scope_loop.get(&peer_id)
                                    && attach_iroh_scope_routes(&mut swarm, scope, &[peer_id], &connections,
                                        &routes_loop, &known_peers_loop, &peer_events_tx_loop) {
                                    refresh_mesh_state_known_peers(&mesh_state_store_loop, &routes_loop);
                                }
                                continue;
                            }
                            if pending_dials.contains(&peer_id) { continue; }
                            let addr: Multiaddr = format!("/p2p/{peer_id}").parse().expect("valid /p2p addr");
                            match swarm.dial(addr) {
                                Ok(_) => { pending_dials.insert(peer_id); }
                                Err(e) => {
                                    let attempt = reconnect_attempts.entry(peer_id).or_insert(0);
                                    *attempt = attempt.saturating_add(1);
                                    reconnect_next_due.insert(peer_id, tokio::time::Instant::now() + reconnect_backoff_duration(*attempt));
                                    log::warn!("Failed to dial peer {} (unified): {}", peer_id, e);
                                }
                            }
                        }
                        SwarmCommand::JoinIrohScope { mesh_id, peers } => {
                            let scope = MeshScopeId::Iroh { mesh_id: mesh_id.clone() };
                            let scoped_peers = reconnect_targets_by_scope.entry(mesh_id).or_default();
                            for &peer_id in &peers {
                                if peer_id == local_peer_id {
                                    continue;
                                }
                                reconnect_targets.insert(peer_id);
                                scoped_peers.insert(peer_id);
                                peer_iroh_scope_loop.insert(peer_id, scope.clone());
                                reconnect_next_due.remove(&peer_id);
                            }
                            if attach_iroh_scope_routes(&mut swarm, &scope, &peers, &connections,
                                &routes_loop, &known_peers_loop, &peer_events_tx_loop) {
                                refresh_mesh_state_known_peers(&mesh_state_store_loop, &routes_loop);
                            }
                            let _ = re_register_tx.try_send(());
                        }
                        SwarmCommand::LeaveIrohScope { mesh_id, completion } => {
                            let leave = apply_iroh_scope_leave(&mesh_id, local_peer_id, &routes_loop,
                                &peer_events_tx_loop, &mut reconnect_targets_by_scope, &mut peer_iroh_scope_loop);
                            for pid in &leave.stop_reconnecting {
                                reconnect_targets.remove(pid);
                                pending_dials.remove(pid);
                                reconnect_attempts.remove(pid);
                                reconnect_next_due.remove(pid);
                            }
                            // An open connection would keep answering lookups of the
                            // left mesh's peers; `ConnectionClosed` then expires them.
                            for pid in leave.disconnect {
                                if swarm.is_connected(&pid) {
                                    let _ = swarm.disconnect_peer_id(pid);
                                } else {
                                    handle_connection_closed(pid, 0, &routes_loop, &known_peers_loop, &peer_events_tx_loop);
                                }
                            }
                            if let Some(completion) = completion {
                                let _ = completion.send(());
                            }
                        }
                        SwarmCommand::Sharing { peer, request, tx } => {
                            swarm.behaviour_mut().kameo.sharing.send(peer, request, tx);
                        }
                        SwarmCommand::PresentTrust { peer, session, attempt } => {
                            if trust_sessions.get(&peer) == Some(&session) && swarm.is_connected(&peer) {
                                present_trust_tokens(&mut swarm, peer, trust_tokens.clone(), peer_events_tx_loop.clone(),
                                    trust_retry_tx.clone(), session, attempt);
                            }
                        }
                        SwarmCommand::Shutdown { completion } => {
                            trust_sessions.clear();
                            reconnect_targets.clear();
                            reconnect_targets_by_scope.clear();
                            pending_dials.clear();
                            reconnect_attempts.clear();
                            reconnect_next_due.clear();
                            peer_iroh_scope_loop.clear();
                            finish_swarm_shutdown(
                                iroh_endpoint.take().map(|endpoint| async move {
                                    diagnostics_loop.close(endpoint).await;
                                }),
                                swarm,
                                completion,
                            ).await;
                            break;
                        }
                    }
                }
                event = next_mesh_event(&mut swarm) => {
                    match event {
                        SwarmEvent::Behaviour(UnifiedMeshBehaviourEvent::Kameo(
                            GuardedMessagingEvent::Egress(remote::Event::Messaging(event)),
                        )) => {
                            log_kameo_messaging_event(&event);
                        }
                        SwarmEvent::Behaviour(UnifiedMeshBehaviourEvent::Mdns(libp2p::mdns::Event::Discovered(list))) => {
                            handle_mdns_discovered(&mut swarm, list, &known_peers_loop, &routes_loop, &peer_events_tx_loop);
                        }
                        SwarmEvent::Behaviour(UnifiedMeshBehaviourEvent::Mdns(libp2p::mdns::Event::Expired(list))) => {
                            handle_mdns_expired(&mut swarm, list, &known_peers_loop, &routes_loop, &peer_events_tx_loop);
                        }
                        SwarmEvent::ConnectionEstablished { peer_id, connection_id, endpoint, num_established, .. } => {
                            pending_dials.remove(&peer_id);
                            reconnect_targets.insert(peer_id);
                            reconnect_attempts.remove(&peer_id);
                            reconnect_next_due.remove(&peer_id);
                            let remote_addr = endpoint.get_remote_address().clone();
                            let transport = connection_transport(&remote_addr);
                            connections.insert(connection_id, (peer_id, transport, remote_addr.clone()));
                            if transport == MeshTransportKind::Lan {
                                record_lan_peer(&mesh_state_store_loop, peer_id);
                            }
                            if let Some(defaults) = &access_defaults
                                && transport == MeshTransportKind::Lan
                                && is_private_network_addr(&remote_addr)
                            {
                                defaults.lan_connection_opened(&crate::NodeId::from_peer_id(peer_id));
                            }
                            if num_established.get() == 1 {
                                if let Some(defaults) = &access_defaults {
                                    defaults.peer_connected(&crate::NodeId::from_peer_id(peer_id));
                                }
                                next_trust_session = next_trust_session.wrapping_add(1);
                                trust_sessions.insert(peer_id, next_trust_session);
                                if !trust_tokens.is_empty() {
                                    present_trust_tokens(&mut swarm, peer_id, trust_tokens.clone(), peer_events_tx_loop.clone(),
                                        trust_retry_tx.clone(), next_trust_session, 0);
                                }
                            }
                            let plan = if transport == MeshTransportKind::Iroh {
                                reconnect_targets_by_scope.iter()
                                    .filter(|(_, peers)| peers.contains(&peer_id))
                                    .flat_map(|(mesh_id, _)| connection_route_plan(false, has_iroh_loop, Some(&MeshScopeId::Iroh { mesh_id: mesh_id.clone() })))
                                    .collect()
                            } else {
                                connection_route_plan(has_lan_loop, false, None)
                            };
                            for (transport, scope, priority) in plan {
                                handle_connection_established(&mut swarm, peer_id, remote_addr.clone(), &routes_loop, &known_peers_loop, &peer_events_tx_loop, transport, scope, priority);
                            }
                            if num_established.get() == 1 {
                                let _ = re_register_tx.try_send(());
                            }
                            refresh_mesh_state_known_peers(&mesh_state_store_loop, &routes_loop);
                        }
                        SwarmEvent::ConnectionClosed { peer_id, connection_id, num_established, .. } => {
                            reconnect_targets.insert(peer_id);
                            if num_established == 0 {
                                reconnect_next_due.remove(&peer_id);
                                trust_sessions.remove(&peer_id);
                            }
                            let closed = connections.remove(&connection_id);
                            if let Some(defaults) = &access_defaults {
                                let node = crate::NodeId::from_peer_id(peer_id);
                                if let Some((_, MeshTransportKind::Lan, addr)) = &closed
                                    && is_private_network_addr(addr)
                                {
                                    defaults.lan_connection_closed(&node);
                                }
                                if num_established == 0 {
                                    defaults.peer_disconnected(&node);
                                }
                            }
                            if num_established > 0 && let Some((_, transport, _)) = closed
                                && !connections.values().any(|(peer, kind, _)| *peer == peer_id && *kind == transport) {
                                for route in routes_loop.remove_transport(&peer_id, transport) {
                                    let _ = peer_events_tx_loop.send(crate::MeshEvent::RouteRemoved { peer_id, route });
                                }
                            }
                            handle_connection_closed(peer_id, num_established, &routes_loop, &known_peers_loop, &peer_events_tx_loop);
                        }
                        SwarmEvent::OutgoingConnectionError { peer_id, error, .. } => {
                            if let Some(pid) = peer_id {
                                pending_dials.remove(&pid);
                                reconnect_targets.insert(pid);
                                let attempt = reconnect_attempts.entry(pid).or_insert(0);
                                *attempt = attempt.saturating_add(1);
                                reconnect_next_due.insert(pid, tokio::time::Instant::now() + reconnect_backoff_duration(*attempt));
                            }
                            log::warn!("Outgoing connection error (unified, peer={:?}): {}", peer_id, error);
                        }
                        SwarmEvent::NewListenAddr { address, .. } => {
                            log::info!("ActorSwarm listening on {address}");
                        }
                        _ => {}
                    }
                }
            }
        }
    });

    let ctx = MeshBootstrapContext {
        keypair,
        peer_events_tx,
        routes,
        known_peers,
        re_register_fns,
        local_hostname,
        invite_store,
        mesh_state_store,
    };

    let listen_label = match transport_mode {
        MeshTransportMode::Lan => lan_listen_addr.to_string(),
        MeshTransportMode::Iroh => "iroh-relay".to_string(),
        MeshTransportMode::Composite => format!("{}+iroh", lan_listen_addr),
    };

    let mut egress = finalize_bootstrap(
        local_peer_id,
        ctx,
        &listen_label,
        transport_mode,
        swarm_cmd_tx,
        config.stream_reconnect_grace,
    );
    egress.iroh_diagnostics = diagnostics;
    let egress = egress.with_request_timeout(config.request_timeout);
    egress.set_config_scopes(
        config
            .active_scopes()
            .into_iter()
            .filter(|scope| match scope {
                MeshScopeId::Iroh { mesh_id } => !left_config_scopes.contains(mesh_id),
                _ => true,
            })
            .collect(),
    );
    Ok(MeshHandle::with_policy(egress, policy))
}

/// Whether the configured mesh `mesh_id` has a saved membership that is not
/// active (this node left it, or was removed). Startup then neither dials its
/// inviter nor keeps a reconnect route, whichever invite is configured: the
/// saved leave stands until an explicit join. A mesh never joined keeps the
/// first-time behavior.
pub(crate) fn configured_mesh_was_left(store: &crate::MeshStateStore, mesh_id: &str) -> bool {
    store
        .get(mesh_id)
        .is_some_and(|entry| entry.status != crate::MeshStatus::Active)
}

#[cfg(test)]
mod tests {
    use super::*;
    use futures_util::io::Cursor;
    use libp2p::request_response::Codec as _;
    use parking_lot::RwLock;
    use serde::{Deserialize, Serialize};
    use std::collections::HashMap;
    use std::net::{Ipv4Addr, SocketAddrV4};

    /// A configured mesh this node left is not restored at start, whichever
    /// invite the configuration names (even one newer than the membership's):
    /// the saved leave stands until a join. A mesh never joined, or an active
    /// one, keeps the first-time behavior.
    #[test]
    fn a_configured_mesh_that_was_left_is_not_restored() {
        let inviter = libp2p::identity::Keypair::generate_ed25519();
        let invites_dir = tempfile::tempdir().unwrap();
        let mut invites =
            crate::invite::InviteStore::load_or_create(&invites_dir.path().join("i.json")).unwrap();
        let mut invite = || {
            invites
                .create_invite(
                    &inviter,
                    &inviter.public().to_peer_id().to_string(),
                    Some("studio".into()),
                    Some(3600),
                    1,
                    Default::default(),
                )
                .unwrap()
        };
        let (configured, rejoined_with) = (invite(), invite());
        let mesh_id = crate::invite::mesh_id_for(
            &configured.grant.inviter_peer_id,
            configured.grant.mesh_name.as_deref(),
        );
        let store = crate::MeshStateStore::in_memory();
        assert!(
            !configured_mesh_was_left(&store.read(), &mesh_id),
            "first-time configuration"
        );
        // Joined later with another invite than the configured one.
        let token = crate::invite::MembershipToken::issue(
            mesh_id.clone(),
            "me",
            &inviter,
            rejoined_with.grant.invite_id.clone(),
            Default::default(),
            0,
        )
        .unwrap();
        store
            .write()
            .upsert_joined_mesh(token, None, vec![])
            .unwrap();
        assert!(!configured_mesh_was_left(&store.read(), &mesh_id), "active");

        assert!(store.write().mark_left(&mesh_id).unwrap());
        assert!(
            configured_mesh_was_left(&store.read(), &mesh_id),
            "the unchanged configured invite does not bring it back"
        );
    }

    #[test]
    fn only_busy_or_timed_out_trust_presentations_are_retried() {
        use crate::mesh_ingress::{SharingCallError, SharingRejection, SharingResponse};
        use libp2p::request_response::OutboundFailure;
        assert!(trust_presentation_retryable(&Ok(
            SharingResponse::TrustBusy
        )));
        assert!(trust_presentation_retryable(&Err(
            SharingCallError::Rejected(SharingRejection::Busy)
        )));
        assert!(trust_presentation_retryable(&Err(
            SharingCallError::Transport(OutboundFailure::Timeout)
        )));
        // A verified reply is final, even if it admits nothing.
        assert!(!trust_presentation_retryable(&Ok(SharingResponse::Trust(
            vec![]
        ))));
        assert!(!trust_presentation_retryable(&Err(
            SharingCallError::Transport(OutboundFailure::UnsupportedProtocols)
        )));
        assert!(!trust_presentation_retryable(&Err(
            SharingCallError::Transport(OutboundFailure::ConnectionClosed)
        )));
        let delays: Vec<_> = (0..=MAX_TRUST_RETRIES).map(trust_retry_delay).collect();
        assert_eq!(delays[0], Some(std::time::Duration::from_secs(1)));
        assert_eq!(delays[4], Some(std::time::Duration::from_secs(16)));
        assert_eq!(delays[5], None);
    }

    fn test_runtime_handle(
        mode: MeshTransportMode,
    ) -> (MeshRuntimeHandle, mpsc::UnboundedReceiver<SwarmCommand>) {
        let keypair = libp2p::identity::Keypair::generate_ed25519();
        let peer_id = keypair.public().to_peer_id();
        let (peer_events_tx, _peer_events_rx) = tokio::sync::broadcast::channel(8);
        let routes = Arc::new(crate::mesh_routes::RouteTable::new(
            std::time::Duration::from_secs(60),
        ));
        let re_register_fns = Arc::new(RwLock::new(HashMap::new()));
        let (swarm_cmd_tx, swarm_cmd_rx) = mpsc::unbounded_channel();
        let mesh = MeshHandle::new_for_test(
            peer_id,
            peer_events_tx,
            routes,
            "test-host".to_string(),
            re_register_fns,
            keypair,
            None,
            None,
            mode,
            swarm_cmd_tx,
            std::time::Duration::from_secs(30),
        );
        (MeshRuntimeHandle::new(mesh), swarm_cmd_rx)
    }

    async fn local_endpoint() -> iroh::Endpoint {
        iroh::Endpoint::builder(iroh::endpoint::presets::Minimal)
            .secret_key(iroh::SecretKey::generate())
            .alpns(vec![b"/querymt/shutdown-test/1".to_vec()])
            .clear_ip_transports()
            .bind_addr(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0))
            .unwrap()
            .portmapper_config(iroh::endpoint::PortmapperConfig::Disabled)
            .net_report_config(iroh::endpoint::NetReportConfig::minimal())
            .transport_config(
                iroh::endpoint::QuicTransportConfig::builder()
                    .enable_segmentation_offload(false)
                    .build(),
            )
            .bind()
            .await
            .unwrap()
    }

    #[test]
    fn iroh_gso_is_forwarded_for_iroh_only_and_mixed_transports() {
        for has_lan in [false, true] {
            for iroh_gso in [false, true] {
                let config = MeshRuntimeConfig {
                    enabled: true,
                    lan: has_lan.then_some(crate::LanMeshConfig {
                        listen: None,
                        discovery: LanDiscovery::None,
                        directory: crate::DirectoryMode::default(),
                    }),
                    iroh_enabled: true,
                    iroh_gso,
                    iroh_dns: Some(crate::IrohDnsConfig::default()),
                    iroh_scopes: Vec::new(),
                    identity_file: None,
                    request_timeout: std::time::Duration::from_secs(19),
                    stream_reconnect_grace: std::time::Duration::from_secs(120),
                    node_name: None,
                    peers: Vec::new(),
                    auto_fallback: false,
                    access: Default::default(),
                };
                let transport = iroh_transport_config(&config);
                assert_eq!(transport.enable_gso, iroh_gso);
                assert_eq!(transport.timeout, config.request_timeout);
                assert_eq!(
                    transport.relay_mode,
                    libp2p_iroh::TransportConfig::default().relay_mode
                );
                assert!(transport.peer_filter.is_none());
                assert!(transport.dns_resolver.is_some());
                let mut defaults = config;
                defaults.iroh_dns = None;
                assert!(iroh_transport_config(&defaults).dns_resolver.is_none());
            }
        }
    }

    #[tokio::test]
    async fn shutdown_ack_waits_for_endpoint_close() {
        let (close_started_tx, close_started_rx) = oneshot::channel();
        let (release_close_tx, release_close_rx) = oneshot::channel();
        let (completion_tx, mut completion_rx) = oneshot::channel();
        let shutdown = tokio::spawn(async move {
            finish_swarm_shutdown(
                Some(async move {
                    close_started_tx.send(()).unwrap();
                    release_close_rx.await.unwrap();
                }),
                (),
                Some(completion_tx),
            )
            .await;
        });

        tokio::time::timeout(std::time::Duration::from_secs(2), close_started_rx)
            .await
            .expect("endpoint close future was not polled")
            .unwrap();
        assert!(matches!(
            completion_rx.try_recv(),
            Err(oneshot::error::TryRecvError::Empty)
        ));

        release_close_tx.send(()).unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), completion_rx)
            .await
            .expect("shutdown completion was not sent after endpoint close")
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), shutdown)
            .await
            .expect("shutdown task did not finish")
            .unwrap();
    }

    #[tokio::test]
    async fn shutdown_drops_owned_listener_before_ack() {
        struct TeardownProbe {
            completion_rx: Arc<parking_lot::Mutex<oneshot::Receiver<()>>>,
            dropped_before_ack: Arc<parking_lot::Mutex<bool>>,
            _listener: std::net::TcpListener,
        }

        impl Drop for TeardownProbe {
            fn drop(&mut self) {
                *self.dropped_before_ack.lock() = matches!(
                    self.completion_rx.lock().try_recv(),
                    Err(oneshot::error::TryRecvError::Empty)
                );
            }
        }

        let listener =
            std::net::TcpListener::bind(SocketAddrV4::new(Ipv4Addr::LOCALHOST, 0)).unwrap();
        let listener_addr = listener.local_addr().unwrap();
        let (completion_tx, completion_rx) = oneshot::channel();
        let completion_rx = Arc::new(parking_lot::Mutex::new(completion_rx));
        let dropped_before_ack = Arc::new(parking_lot::Mutex::new(false));
        let teardown = TeardownProbe {
            completion_rx: completion_rx.clone(),
            dropped_before_ack: dropped_before_ack.clone(),
            _listener: listener,
        };

        finish_swarm_shutdown(
            None::<std::future::Ready<()>>,
            teardown,
            Some(completion_tx),
        )
        .await;

        assert!(
            *dropped_before_ack.lock(),
            "shutdown acknowledged before owned teardown was dropped"
        );
        assert!(matches!(completion_rx.lock().try_recv(), Ok(())));
        std::net::TcpListener::bind(listener_addr)
            .expect("owned listener was not released before shutdown acknowledgement");
    }

    #[tokio::test]
    async fn shutdown_releases_iroh_socket_before_ack() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let endpoint = local_endpoint().await;
            let addr = endpoint.bound_sockets()[0];
            let diagnostics = crate::iroh_diagnostics::IrohDiagnostics::new(Some(endpoint.clone()));
            let diagnostics_loop = diagnostics.clone();
            let mut iroh_endpoint = Some(endpoint.clone());
            let (completion_tx, completion_rx) = oneshot::channel();
            let (release_driver_tx, release_driver_rx) = oneshot::channel();
            let driver = tokio::spawn(async move {
                finish_swarm_shutdown(
                    iroh_endpoint.take().map(|endpoint| async move {
                        diagnostics_loop.close(endpoint).await;
                    }),
                    endpoint,
                    Some(completion_tx),
                )
                .await;
                // Keep the driver alive to detect endpoint clones retained past acknowledgement.
                release_driver_rx.await.unwrap();
            });

            completion_rx.await.unwrap();
            assert!(diagnostics.snapshot().unwrap().closed);
            std::net::UdpSocket::bind(addr)
                .expect("Iroh socket was not released before shutdown acknowledgement");
            release_driver_tx.send(()).unwrap();
            driver.await.unwrap();
        })
        .await
        .expect("Iroh socket release test timed out");
    }

    #[tokio::test]
    async fn shutdown_waits_for_iroh_peer_close_and_serializes_repeats() {
        tokio::time::timeout(std::time::Duration::from_secs(15), async {
            let (runtime, mut swarm_cmd_rx) = test_runtime_handle(MeshTransportMode::Iroh);
            let local = local_endpoint().await;
            let mut mesh = runtime.as_mesh_handle().clone();
            assert!(mesh.iroh_diagnostics().is_none());
            mesh.egress.iroh_diagnostics =
                crate::iroh_diagnostics::IrohDiagnostics::new(Some(local.clone()));
            let runtime = MeshRuntimeHandle::new(mesh);
            assert!(!runtime.iroh_diagnostics().unwrap().closed);
            let peer = local_endpoint().await;
            let addr = iroh::EndpointAddr::new(local.id()).with_ip_addr(local.bound_sockets()[0]);
            let (local_connection, peer_connection) = tokio::join!(
                async { local.accept().await.unwrap().await.unwrap() },
                peer.connect(addr, b"/querymt/shutdown-test/1"),
            );
            let peer_connection = peer_connection.unwrap();

            let (mut peer_send, _peer_recv) = peer_connection.open_bi().await.unwrap();
            peer_send.write_all(b"live").await.unwrap();
            peer_send.finish().unwrap();
            let (_local_send, mut local_recv) = local_connection.accept_bi().await.unwrap();
            let mut local_payload = [0; 4];
            local_recv.read_exact(&mut local_payload).await.unwrap();
            assert_eq!(&local_payload, b"live");

            let local_for_loop = local.clone();
            let diagnostics = runtime.as_mesh_handle().iroh_diagnostics.clone();
            let driver = tokio::spawn(async move {
                match swarm_cmd_rx.recv().await.unwrap() {
                    SwarmCommand::Shutdown { completion } => {
                        finish_swarm_shutdown(
                            Some(diagnostics.close(local_for_loop)),
                            (),
                            completion,
                        )
                        .await;
                    }
                    other => panic!("expected Shutdown command, got {other:?}"),
                }
            });
            tokio::join!(runtime.shutdown(), runtime.shutdown());
            driver.await.unwrap();
            assert!(runtime.iroh_diagnostics().unwrap().closed);
            tokio::time::timeout(std::time::Duration::from_secs(3), peer_connection.closed())
                .await
                .expect("peer connection did not observe endpoint shutdown");
            assert!(matches!(
                peer_connection.close_reason(),
                Some(iroh::endpoint::ConnectionError::ApplicationClosed(close))
                    if close.error_code == 0_u32.into()
            ));
            peer.close().await;
        })
        .await
        .expect("graceful shutdown test timed out");
    }

    #[tokio::test]
    async fn shutdown_without_iroh_endpoint_completes() {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            let (runtime, mut swarm_cmd_rx) = test_runtime_handle(MeshTransportMode::Lan);
            let driver = tokio::spawn(async move {
                match swarm_cmd_rx.recv().await.unwrap() {
                    SwarmCommand::Shutdown { completion } => {
                        finish_swarm_shutdown(None::<std::future::Ready<()>>, (), completion).await;
                    }
                    other => panic!("expected Shutdown command, got {other:?}"),
                }
            });

            runtime.shutdown().await;
            driver.await.unwrap();
        })
        .await
        .expect("LAN-only shutdown test timed out");
    }

    #[derive(Debug, Serialize, Deserialize)]
    struct LargeRequest(Vec<u8>);

    #[derive(Debug, Serialize, Deserialize)]
    struct EmptyResponse;

    #[derive(kameo::Actor)]
    struct RegistrationActor;

    impl remote::RemoteActor for RegistrationActor {
        const REMOTE_ID: &'static str = "test::RegistrationActor";
    }

    #[tokio::test]
    async fn guarded_startup_uses_default_state_for_new_identity_alias() {
        const CHILD: &str = "QMT_IDENTITY_ALIAS_TEST_CHILD";
        if std::env::var_os(CHILD).is_none() {
            let dir = tempfile::tempdir().unwrap();
            let dirs = [
                ("HOME", "home"),
                ("QMT_HOME", "qmt"),
                ("XDG_CONFIG_HOME", "config"),
                ("XDG_DATA_HOME", "data"),
                ("XDG_CACHE_HOME", "cache"),
                ("XDG_STATE_HOME", "state"),
                ("XDG_RUNTIME_DIR", "runtime"),
            ];
            for (_, name) in dirs {
                std::fs::create_dir(dir.path().join(name)).unwrap();
            }
            std::fs::create_dir(dir.path().join("qmt-config")).unwrap();
            let output = std::process::Command::new(std::env::current_exe().unwrap())
                .args([
                    "--exact",
                    "mesh_runtime::tests::guarded_startup_uses_default_state_for_new_identity_alias",
                ])
                .current_dir(dir.path())
                .env(CHILD, "1")
                .env_remove("QMT_SESSIONS_DB")
                .env("QMT_CONFIG_DIR", "qmt-config")
                .envs(dirs.map(|(key, name)| (key, dir.path().join(name))))
                .output()
                .unwrap();
            assert!(output.status.success(), "{output:?}");
            assert!(dir.path().join("qmt-config/mesh_state.json").is_file());
            return;
        }

        let identity = std::env::current_dir()
            .unwrap()
            .join(crate::default_identity_path().unwrap());
        assert!(!identity.exists());
        let runtime = bootstrap_mesh_runtime(&MeshRuntimeConfig {
            enabled: true,
            lan: Some(crate::LanMeshConfig {
                listen: Some("/ip4/127.0.0.1/tcp/0".into()),
                discovery: LanDiscovery::None,
                directory: Default::default(),
            }),
            identity_file: Some(identity.clone()),
            iroh_enabled: false,
            iroh_gso: false,
            iroh_dns: None,
            iroh_scopes: vec![],
            request_timeout: std::time::Duration::from_secs(2),
            stream_reconnect_grace: std::time::Duration::from_secs(2),
            node_name: None,
            peers: vec![],
            auto_fallback: false,
            access: Default::default(),
        })
        .await
        .unwrap();
        let mesh = runtime.as_mesh_handle();
        mesh.mesh_state_store()
            .unwrap()
            .write()
            .upsert_hosted_mesh("fixture".into(), None, None)
            .unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), mesh.shutdown())
            .await
            .unwrap();
        drop(runtime);

        // Reopen using the state selection that an existing identity will take.
        let state = crate::mesh_bootstrap::open_mesh_state(Some(&identity)).unwrap();
        assert_eq!(state.read().active_mesh_ids(), ["fixture"]);
    }

    #[tokio::test]
    async fn idle_mesh_drains_queued_unregister_commands() {
        let peer_id = PeerId::random();
        let behaviour =
            remote::Behaviour::new(peer_id, messaging_config(std::time::Duration::from_secs(1)));
        behaviour.init_global();
        let transport = libp2p::core::transport::dummy::DummyTransport::<(
            PeerId,
            libp2p::core::muxing::StreamMuxerBox,
        )>::new();
        let mut swarm = libp2p::Swarm::new(
            libp2p::Transport::boxed(transport),
            behaviour,
            peer_id,
            libp2p::swarm::Config::with_tokio_executor(),
        );
        let driver = tokio::spawn(async move {
            loop {
                next_mesh_event(&mut swarm).await;
            }
        });
        // No network or discovery event should be needed to drain local commands.
        let result = tokio::time::timeout(
            std::time::Duration::from_secs(2),
            futures_util::future::join_all(
                (0..8).map(|index| remote::unregister(format!("absent-{index}"))),
            ),
        )
        .await;
        let replies = result.expect("queued unregister commands must not stall an idle mesh");
        assert!(replies.into_iter().all(|reply| reply.is_ok()));

        use kameo::actor::{ActorRef, Spawn};
        let (runtime, _commands) = test_runtime_handle(MeshTransportMode::Lan);
        let mesh = runtime.as_mesh_handle();
        let old = RegistrationActor::spawn(RegistrationActor);
        mesh.register_actor(old.clone(), "session-generation").await;
        let stale = mesh.re_register_fns.read()["session-generation"].clone();
        old.kill();
        old.wait_for_shutdown().await;
        let fresh = RegistrationActor::spawn(RegistrationActor);
        mesh.register_actor(fresh.clone(), "session-generation")
            .await;
        stale().await;
        assert!(
            mesh.has_re_register_fn("session-generation"),
            "stale callbacks cannot remove replacements"
        );
        let saved = mesh.re_register_fns.read()["session-generation"].clone();
        mesh.deregister_actor("session-generation");
        mesh.register_actor(fresh.clone(), "session-generation")
            .await;
        saved().await;
        assert_eq!(
            ActorRef::<RegistrationActor>::lookup("session-generation")
                .await
                .unwrap()
                .unwrap()
                .id(),
            fresh.id(),
            "delayed withdrawal cannot remove the replacement"
        );
        mesh.deregister_actor("session-generation");
        saved().await;
        tokio::time::timeout(std::time::Duration::from_secs(2), async {
            while ActorRef::<RegistrationActor>::lookup("session-generation")
                .await
                .unwrap()
                .is_some()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("deregistration must withdraw real DHT provider metadata");
        assert!(!mesh.has_re_register_fn("session-generation"));
        mesh.register_actor(fresh.clone(), "session-generation")
            .await;
        let stopped = mesh.re_register_fns.read()["session-generation"].clone();
        fresh.kill();
        fresh.wait_for_shutdown().await;
        stopped().await;
        assert!(!mesh.has_re_register_fn("session-generation"));
        assert!(
            ActorRef::<RegistrationActor>::lookup("session-generation")
                .await
                .unwrap()
                .is_none()
        );
        driver.abort();
    }

    #[tokio::test]
    async fn shared_messaging_config_applies_the_request_limit() {
        let protocol = libp2p::StreamProtocol::new("/querymt/mesh-config-test/1");
        let request = LargeRequest(vec![0_u8; 2 * 1024 * 1024]);
        let encoded = cbor4ii::serde::to_vec(Vec::new(), &request).unwrap();
        assert!(encoded.len() as u64 > 1024 * 1024);
        assert!(encoded.len() as u64 <= crate::provider_transport::MESH_MESSAGE_SIZE_MAXIMUM);

        let mut codec: libp2p::request_response::cbor::codec::Codec<LargeRequest, EmptyResponse> =
            messaging_config(std::time::Duration::from_secs(1)).into();
        let decoded = codec
            .read_request(&protocol, &mut Cursor::new(encoded))
            .await
            .expect("the common mesh config must raise the request limit");
        assert_eq!(decoded.0.len(), 2 * 1024 * 1024);
    }
}
