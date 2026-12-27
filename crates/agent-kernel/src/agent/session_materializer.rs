//! Session Materializer - handles heavy session creation/loading work.
//!
//! This service extracts the expensive async work (DB I/O, MCP startup, actor spawning)
//! from SessionRegistry so that the registry lock is only held for fast in-memory map operations.
//!
//! ## Architecture
//!
//! The materialization process follows a 3-phase pattern:
//!
//! 1. **Prepare**: All heavy work (DB queries, MCP startup, actor spawn) happens here
//!    WITHOUT holding the registry lock.
//! 2. **Register**: Registry lock is acquired ONLY to insert/remove from in-memory maps.
//!    This phase should complete in microseconds.
//! 3. **Finalize**: Post-registration work (DHT registration, event emission) happens here
//!    WITHOUT holding the registry lock.
//!
//! This ensures that session creation/loading/resuming never blocks other registry operations
//! like prompt lookup, session listing, or model setting.

use crate::acp::cwd::acp_cwd_to_optional;
use crate::acp::protocol::{
    Error, ForkSessionRequest, ForkSessionResponse, LoadSessionRequest, McpServer,
    NewSessionRequest, ResumeSessionRequest,
};
use crate::agent::agent_config::KernelContext;
use crate::agent::core::SessionRuntime;
use crate::agent::native_mcp::{NativeMcpScope, check_setup_route};
use crate::agent::session_actor::{SessionActor, catalog_window, config_binding, selection_event};
use crate::agent::session_mcp::{
    ConnectedMcpPeer, SessionMaterializationKind, SessionMcpAttachmentContext,
};
use crate::agent::session_registry::{SessionMaterialization, SessionRegistry};
use crate::extension::{
    ForkPlan, ForkSource, LoadedSession, NewSession, Placement, SessionEndpoint, SessionPlacement,
};
use crate::worktree::{PlacedWorkspace, WorkspaceBinding};
use kameo::actor::{ActorRef, Spawn};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::session::projection::SelectionRepeat;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::{Mutex, OwnedMutexGuard};

/// Prepared session data ready to be registered in the SessionRegistry.
///
/// Contains everything needed to insert into the registry's in-memory maps,
/// but hasn't been registered yet.
#[doc(hidden)]
pub struct SessionSingleFlightGuard {
    session_id: String,
    lock: Arc<tokio::sync::Mutex<()>>,
    inflight: Arc<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
    _guard: OwnedMutexGuard<()>,
}

impl Drop for SessionSingleFlightGuard {
    fn drop(&mut self) {
        // Remove the per-session lock once the last materialization waiter finishes.
        //
        // The count check must happen while holding the `inflight` lock:
        // `acquire_session_lock` clones the entry under that same lock, so the
        // count cannot grow between the check and the removal.
        // 3 = map entry + `self.lock` + the Arc held by `_guard`.
        let mut inflight = self.inflight.lock().unwrap();
        if Arc::strong_count(&self.lock) == 3
            && inflight
                .get(&self.session_id)
                .is_some_and(|entry| Arc::ptr_eq(entry, &self.lock))
        {
            inflight.remove(&self.session_id);
        }
    }
}

test_support_pub! {
/// A workspace handed to a new delegate session before it exists.
enum PreallocatedWorkspace {
    /// Freshly allocated for the delegate: bound with `bind_owner`, and a
    /// failed start marks it failed.
    Fresh(WorkspaceBinding),
    /// An existing workspace whose owner was stopped by
    /// `WorktreeOps::begin_handoff`: ownership moves to the delegate with the
    /// pending handoff's compare-and-swap. The workspace is never marked
    /// failed; a start failure returns ownership to the previous owner.
    Handoff {
        binding: WorkspaceBinding,
        pending: Box<crate::worktree::PendingHandoff>,
        /// A compaction summary stored as the delegate's first exchange
        /// before ownership moves to it. A store failure discards the
        /// successor and leaves ownership with the previous owner.
        seed: Option<String>,
    },
}
}

pub struct PreparedSession {
    /// The public session ID
    pub session_id: String,
    /// The session actor reference for routing
    pub actor_ref: ActorRef<SessionActor>,
    /// The session runtime for execution
    pub runtime: Arc<SessionRuntime>,
    /// MCP servers used (for config event)
    pub mcp_servers: Vec<McpServer>,
    /// Working directory (for config event)
    pub cwd: Option<PathBuf>,
    /// The `querymt` entries an isolated new session's response discloses
    /// (boxed: keeps `PreparedSessionResult`'s variants close in size).
    pub(crate) workspace_meta: Option<Box<serde_json::Map<String, serde_json::Value>>>,
    /// The kernel context the session's actor runs with.
    pub(crate) context: Arc<KernelContext>,
    /// The fanout the session's events are published on.
    pub(crate) events: Arc<querymt_agent_services::event_fanout::EventFanout>,
    /// Keeps the per-session single-flight guard alive until the caller finishes
    /// registration/finalization.
    _single_flight_guard: Option<SessionSingleFlightGuard>,
}

pub enum PreparedSessionResult {
    Prepared(PreparedSession),
    AlreadyRegistered(Arc<dyn SessionEndpoint>),
}

/// Session Materializer - extracts heavy session creation/loading work from SessionRegistry.
///
/// This service is responsible for the expensive async operations that were previously
/// done while holding the registry lock:
/// - Database queries and session creation
/// - MCP server initialization
/// - Actor spawning and bridge setup
/// - Workspace index initialization
///
/// The registry lock is only acquired for fast in-memory map insertions.
///
/// ## Single-Flight Guarantee
///
/// The materializer provides a per-session single-flight mechanism to prevent
/// concurrent materialization of the same session ID. This is critical for:
/// - Preventing duplicate SessionActors for the same session
/// - Preventing leaked actors when concurrent loads race
/// - Ensuring idempotent load/resume behavior
pub struct SessionMaterializer {
    config: Arc<KernelContext>,
    /// Per-session locks preventing concurrent materialization of the same session ID.
    /// Different session IDs proceed independently.
    inflight: Arc<StdMutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>,
}

/// Resolved MCP server configs and connected peers after consulting
/// the runtime attachment source.
struct ResolvedSessionMcpInputs {
    /// The servers that do not come from the client: agent configuration and
    /// attached `ServerConfig` attachments.
    base: Vec<McpServer>,
    /// The `mcpServers` of the request, as received.
    client: Vec<McpServer>,
    /// Connected MCP peers that should be merged into runtime tool state
    /// after the actor has been spawned.
    connected_peers: Vec<ConnectedMcpPeer>,
}

impl ResolvedSessionMcpInputs {
    /// The session's server list: `base` with `client` applied.
    fn effective(&self) -> Vec<McpServer> {
        crate::agent::mcp_server_set::effective_servers(&self.base, &self.client)
    }
}

impl SessionMaterializer {
    pub fn new(config: Arc<KernelContext>) -> Self {
        Self {
            config,
            inflight: Arc::new(StdMutex::new(HashMap::new())),
        }
    }

    /// Hold the per-session materialization lock for `session_id`.
    ///
    /// Delete uses this to serialize with load/resume of the same session only:
    /// creating sessions and materializing other sessions never wait on it.
    pub(crate) async fn lock_session(&self, session_id: &str) -> SessionSingleFlightGuard {
        self.acquire_session_lock(session_id).await
    }

    /// Acquire a per-session single-flight lock.
    ///
    /// Returns a guard that must be held during the entire materialization.
    /// This prevents concurrent materialization of the same session ID.
    async fn acquire_session_lock(&self, session_id: &str) -> SessionSingleFlightGuard {
        let lock = {
            let mut inflight = self.inflight.lock().unwrap();
            inflight
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let guard = lock.clone().lock_owned().await;
        SessionSingleFlightGuard {
            session_id: session_id.to_string(),
            lock,
            inflight: self.inflight.clone(),
            _guard: guard,
        }
    }

    // ── Internal: Resolve MCP inputs ───────────────────────────────────────

    async fn resolve_mcp_inputs(
        &self,
        session_id: &str,
        cwd: Option<&std::path::Path>,
        kind: SessionMaterializationKind,
        request_mcp_servers: &[McpServer],
    ) -> Result<ResolvedSessionMcpInputs, Error> {
        // Resolve attachments from the runtime attachment source.
        let ctx = SessionMcpAttachmentContext {
            session_id: session_id.to_string(),
            cwd: cwd.map(std::path::Path::to_path_buf),
            kind,
        };
        let attachments = self
            .config
            .session_mcp_attachment_source
            .attachments(&ctx)
            .await?;

        let (attached_servers, connected_peers) =
            crate::agent::session_mcp::split_attachments(attachments);

        // The base list: agent configuration, then attached servers whose
        // name the configuration does not use. The request's servers are
        // applied on top by `effective_servers`.
        let mut base = self
            .config
            .mcp_servers
            .iter()
            .map(|s| s.to_acp())
            .collect::<Vec<_>>();

        for attached in attached_servers {
            let name = match &attached {
                McpServer::Stdio(s) => s.name.as_str(),
                McpServer::Http(s) => s.name.as_str(),
                _ => continue,
            };
            if !base.iter().any(|s| match s {
                McpServer::Stdio(cs) => cs.name == name,
                McpServer::Http(cs) => cs.name == name,
                _ => false,
            }) {
                base.push(attached);
            }
        }
        let names = base.iter().map(crate::agent::mcp::get_mcp_server_name);
        let peers = connected_peers.iter().map(|p| p.server_name.as_str());
        self.validate_native_policy(request_mcp_servers, &names.chain(peers))?;
        let resolved = ResolvedSessionMcpInputs {
            base,
            client: request_mcp_servers.to_vec(),
            connected_peers,
        };
        let server_configs = resolved.effective();

        // Decide from checkout identity, not ownership: an explicitly shared
        // child (at any nesting depth) executes in a managed checkout without
        // owning a workspace binding, and its MCP integrations must be
        // validated against that checkout too.
        if let Some(provider) = self.placement()
            && provider.in_managed_checkout(session_id, cwd).await?
        {
            self.config
                .session_mcp_attachment_source
                .validate_workspace_roots(&ctx, &server_configs, &resolved.connected_peers)
                .await?;
        }
        Ok(resolved)
    }

    /// Validate the `mcpServers` of a new, load or resume request before
    /// anything is created or connected (see
    /// [`validate_client_servers`](crate::agent::mcp::validate_client_servers)).
    pub(crate) fn validate_request_mcp_servers(
        &self,
        request_mcp_servers: &[McpServer],
        scope: Option<&NativeMcpScope>,
    ) -> Result<(), Error> {
        check_setup_route(request_mcp_servers, scope)?;
        let connect_ctx = crate::agent::mcp::McpConnectContext::for_agent(&self.config);
        crate::agent::mcp::validate_client_servers(request_mcp_servers, &connect_ctx)?;
        let base = self.config.mcp_servers.iter().map(|server| server.name());
        self.validate_native_policy(request_mcp_servers, &base)?;
        crate::agent::native_mcp::check_setup_registrations(request_mcp_servers, scope, false)
    }

    // Preflight configured overrides before placement, then recheck with runtime attachments.
    pub(crate) fn validate_native_policy<'a>(
        &self,
        servers: &[McpServer],
        base: &(impl Iterator<Item = &'a str> + Clone),
    ) -> Result<(), Error> {
        let config = self.config.tool_config_snapshot();
        for server in servers {
            let McpServer::Acp(native) = server else {
                continue;
            };
            let name = &native.name;
            let attached = !config.strict_mcp && !base.clone().any(|s| s == name);
            let denied = config
                .deny
                .covers(&crate::config::ToolSpec::McpAll(name.clone()));
            let permitted = config.includes_provider()
                && config
                    .allow
                    .as_ref()
                    .is_none_or(|a| a.servers().any(|s| s == name));
            if denied || !(attached || permitted) {
                return Err(
                    Error::invalid_params().data("Native MCP server is blocked by tool policy")
                );
            }
        }
        Ok(())
    }

    /// The placement provider of the composition, if it has one. Without one
    /// a session lives in the directory it was asked for.
    fn placement(&self) -> Option<Arc<dyn SessionPlacement>> {
        self.config.turn_ports.load().session_placement().cloned()
    }

    /// The answer to requested isolation when the composition has no
    /// placement provider: it never downgrades to shared execution.
    fn isolation_unavailable() -> Error {
        Error::internal_error().data(serde_json::json!({
            "code": "workspace_service_unavailable",
            "message": "worktree isolation requested but no workspace service is \
                        configured; refusing to downgrade to shared execution",
        }))
    }

    /// With no placement provider, a new local session inside a managed
    /// checkout is refused instead of running there.
    async fn refuse_managed_checkout_without_provider(
        &self,
        requested_cwd: Option<&std::path::Path>,
    ) -> Result<(), Error> {
        if let (Some(registry), Some(cwd)) =
            (self.config.storage.workspace_repository(), requested_cwd)
            && let Ok(repo) = crate::worktree::identity::resolve_repository(cwd)
            && registry
                .get_workspace_by_checkout(&repo.checkout.root)
                .await
                .map_err(|err| Error::internal_error().data(err.to_string()))?
                .is_some()
        {
            return Err(invalid_workspace_request(
                "managed checkout requires a workspace service; refusing local fallback",
            ));
        }
        Ok(())
    }

    /// With no placement provider, a persisted managed session is refused
    /// instead of loading as a shared session.
    async fn refuse_persisted_managed_session(&self, session_id: &str) -> Result<(), Error> {
        if let Some(registry) = self.config.storage.workspace_repository()
            && registry
                .get_workspace_by_session(session_id)
                .await
                .map_err(|err| Error::internal_error().data(err.to_string()))?
                .is_some()
        {
            return Err(invalid_workspace_request(
                "persisted managed session requires a workspace service; refusing shared fallback",
            ));
        }
        Ok(())
    }

    /// The session a worktree session descends from must exist in this
    /// node's store. Remote sources are not in the local store, so they are
    /// rejected here (the handle layer additionally checks live placement).
    async fn ensure_lineage_source(&self, source_session_id: &str) -> Result<(), Error> {
        let exists = self
            .config
            .provider
            .history_store()
            .get_session(source_session_id)
            .await
            .map_err(|err| Error::internal_error().data(err.to_string()))?
            .is_some();
        if exists {
            Ok(())
        } else {
            Err(invalid_workspace_request(&format!(
                "source session {source_session_id} does not exist on this node"
            )))
        }
    }

    /// The checks that precede the resolution of a stored session's binding.
    /// A read-only session (previous owner, archived workspace) never
    /// materializes again, so it cannot reload as a local or shared session
    /// inside a checkout it no longer owns; a pending isolation is never
    /// downgraded to local execution.
    async fn ensure_resolvable(&self, session_id: &str) -> Result<(), Error> {
        self.ensure_writable(session_id).await?;
        if self
            .config
            .provider
            .history_store()
            .get_pending_fork_isolation(session_id)
            .await
            .map_err(|err| Error::internal_error().data(err.to_string()))?
            .is_some()
        {
            return Err(invalid_workspace_request(
                "fork isolation is pending; refusing local fallback before workspace creation completes",
            ));
        }
        Ok(())
    }

    /// Resolve the persisted workspace binding for load/resume ahead of any
    /// caller cwd. Bound sessions always use their persisted execution path;
    /// conflicting cwd requests and missing checkouts fail closed. Legacy
    /// local sessions resolve to `None` and keep their existing behavior.
    async fn resolve_existing_workspace(
        &self,
        session_id: &str,
        requested_cwd: Option<&std::path::Path>,
    ) -> Result<Option<Placement>, Error> {
        self.ensure_resolvable(session_id).await?;
        let Some(provider) = self.placement() else {
            self.refuse_persisted_managed_session(session_id).await?;
            return Ok(None);
        };
        provider.resolve_bound(session_id, requested_cwd).await
    }

    /// Refuse any operation that would run or mutate a read-only session:
    /// one whose workspace was handed off or archived. Both markers are
    /// durable, so the answer is the same after a restart and for every
    /// entry point.
    ///
    /// # Errors
    /// `owner_transferred` (naming the current owner) or `workspace_archived`;
    /// an internal error when the registry cannot be read.
    #[doc(hidden)]
    pub async fn ensure_writable(&self, session_id: &str) -> Result<(), Error> {
        match self.read_only_reason(session_id).await? {
            Some(reason) => Err(reason.error(session_id)),
            None => Ok(()),
        }
    }

    /// Why `session_id` is read-only, if it is.
    ///
    /// A handed-off session wins over an archived workspace: the successor,
    /// not the archive, is the more useful pointer.
    pub async fn read_only_reason(
        &self,
        session_id: &str,
    ) -> Result<Option<ReadOnlyReason>, Error> {
        let Some(registry) = self.config.storage.workspace_repository() else {
            return Ok(None);
        };
        let internal = |err: crate::session::error::SessionError| {
            Error::internal_error().data(err.to_string())
        };
        if let Some(owner) = registry
            .current_owner_after_handoff(session_id)
            .await
            .map_err(internal)?
        {
            return Ok(Some(ReadOnlyReason::OwnerTransferred { owner }));
        }
        let workspace = registry
            .get_workspace_by_session(session_id)
            .await
            .map_err(internal)?;
        Ok(workspace.filter(|w| w.lifecycle.is_retired()).map(|w| {
            ReadOnlyReason::WorkspaceArchived {
                workspace_id: w.id.to_string(),
            }
        }))
    }

    // ── Public materialization ─────────────────────────────────────────────

    /// Prepare a new session: create in DB, initialize MCP, spawn actor.
    ///
    /// This does NOT hold the registry lock. After this returns, call
    /// `register_session()` to insert into the registry.
    pub async fn prepare_new_session(
        &self,
        req: NewSessionRequest,
    ) -> Result<PreparedSession, Error> {
        self.prepare_new_session_scoped(req, None).await
    }

    pub(crate) async fn prepare_new_session_scoped(
        &self,
        req: NewSessionRequest,
        scope: Option<&NativeMcpScope>,
    ) -> Result<PreparedSession, Error> {
        // Keep the remote-feature materialization future off the caller's stack.
        Box::pin(self.prepare_new_session_with_workspace(req, None, scope)).await
    }

    #[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
    pub(crate) async fn prepare_new_session_with_workspace(
        &self,
        req: NewSessionRequest,
        preallocated: Option<PreallocatedWorkspace>,
        scope: Option<&NativeMcpScope>,
    ) -> Result<PreparedSession, Error> {
        // Before the session row, a workspace or any connection exists.
        self.validate_request_mcp_servers(&req.mcp_servers, scope)?;
        let requested_cwd = acp_cwd_to_optional(&req.cwd)?;

        let parent_session_id = req
            .meta
            .as_ref()
            .and_then(|m| m.get("parent_session_id"))
            .and_then(|v| v.as_str());

        // Worktree lineage travels in its own key, never as the delegation
        // parent: only delegation grants shared-checkout attachment.
        let creation_options =
            crate::worktree::session_creation_options_from_meta(req.meta.as_ref())
                .map_err(|message| invalid_workspace_request(&message))?;
        let isolation_requested = creation_options
            .as_ref()
            .is_some_and(crate::worktree::SessionCreationOptions::requests_isolation);
        let lineage_source = creation_options.and_then(|options| options.source_session_id);
        if lineage_source.is_some() && parent_session_id.is_some() {
            return Err(invalid_workspace_request(
                "a source session cannot be combined with a delegation parent",
            ));
        }

        // Place the session BEFORE creating the session row, starting MCP,
        // indexes, hooks, or the actor, so every consumer materializes inside
        // the bound checkout. Requested isolation fails closed here; it never
        // downgrades to shared execution.
        let mut handoff_seed: Option<String> = None;
        let mut handoff_previous: Option<String> = None;
        let placement: Option<Placement> = match preallocated {
            Some(preallocated) => {
                let (binding, pending) = match preallocated {
                    PreallocatedWorkspace::Fresh(binding) => (binding, None),
                    PreallocatedWorkspace::Handoff {
                        binding,
                        pending,
                        seed,
                    } => {
                        handoff_seed = seed;
                        (binding, Some(pending))
                    }
                };
                if requested_cwd.as_deref() != Some(binding.effective_cwd.as_path())
                    || binding.record.ownership.parent_session_id.as_deref() != parent_session_id
                {
                    return Err(invalid_workspace_request(
                        "preallocated delegate workspace does not match its parent or cwd",
                    ));
                }
                // A preallocated workspace is isolation: with no provider to
                // bind it, refuse before the session row exists.
                if self.placement().is_none() {
                    return Err(Self::isolation_unavailable());
                }
                let placed = match pending {
                    Some(pending) => {
                        handoff_previous = Some(pending.previous().to_owned());
                        PlacedWorkspace::handoff(binding, *pending)
                    }
                    None => PlacedWorkspace::fresh(binding),
                };
                Some(Placement::of_workspace(placed, requested_cwd.as_deref()))
            }
            None => {
                // Lineage is validated before anything is allocated.
                if isolation_requested && let Some(source) = lineage_source.as_deref() {
                    self.ensure_lineage_source(source).await?;
                }
                match self.placement() {
                    Some(provider) => {
                        provider
                            .place_new(NewSession::new(requested_cwd.as_deref(), req.meta.as_ref()))
                            .await?
                    }
                    None => {
                        if isolation_requested {
                            return Err(Self::isolation_unavailable());
                        }
                        self.refuse_managed_checkout_without_provider(requested_cwd.as_deref())
                            .await?;
                        None
                    }
                }
            }
        };
        // An isolated placement has a startup barrier to write with the row; a
        // shared child's placement carries only its gate.
        let isolated = placement
            .as_ref()
            .is_some_and(|placement| placement.pending_intent.is_some());
        // Durable non-runnable isolation barrier for an isolated session,
        // written atomically with the session row. Until the session has
        // bound its owner AND started, a later load/resume (even one that
        // supplies the original unmanaged source cwd) is refused instead of
        // silently executing in the source checkout.
        let isolation_intent = placement
            .as_ref()
            .and_then(|placement| placement.pending_intent.clone());
        let cwd = placement
            .as_ref()
            .and_then(|placement| placement.working_directory.clone())
            .or(requested_cwd);

        // Create session in database (heavy I/O); isolated sessions persist
        // the bound execution path as their cwd.
        let session_context = self
            .config
            .provider
            .create_session_with_isolation_intent(
                cwd.clone(),
                parent_session_id.or(lineage_source.as_deref()),
                match (parent_session_id, lineage_source.as_deref()) {
                    (Some(_), _) => Some(crate::session::domain::ForkOrigin::Delegation),
                    (None, Some(_)) => Some(crate::session::domain::ForkOrigin::Worktree),
                    (None, None) => None,
                },
                &self.config.execution_config_snapshot(),
                isolation_intent,
            )
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?;
        let session_id = session_context.session().public_id.clone();

        // The session exists: its handlers prepare it (the repository
        // retrieval policy, attached once at creation).
        self.announce_prepared(&session_id).await;

        // Persist the durable session-to-workspace association. The registry
        // enforces a single writable owner atomically, so a duplicate owner
        // attempt fails closed instead of sharing the checkout. A failed
        // binding is compensated by the provider: the never-owned workspace
        // is marked `Failed` (resources retained for explicit
        // recovery/removal).
        if let Some(placement) = placement.as_ref().filter(|_| isolated) {
            let provider = self.placement().ok_or_else(Self::isolation_unavailable)?;
            // The previous owner's compaction summary is the delegate's first
            // exchange. It is stored while the previous owner still owns the
            // workspace, so a failure here leaves nothing to undo but the
            // successor row.
            if handoff_previous.is_some()
                && let Some(summary) = handoff_seed.take()
                && let Err(err) = self.seed_handoff_summary(&session_id, &summary).await
            {
                self.discard_pending_handoff_successor(&session_id).await;
                return Err(Error::internal_error().data(serde_json::json!({
                    "message": format!("could not seed the previous owner's compaction summary: {err}"),
                    "code": "summary_failed",
                })));
            }
            // A refused handoff transfer leaves the previous owner in place,
            // so the workspace is never marked failed and the successor row
            // is simply discarded.
            if let Err(err) = provider.bind_new(placement, &session_id).await {
                if handoff_previous.is_some() {
                    self.discard_pending_handoff_successor(&session_id).await;
                }
                return Err(err);
            }
        }

        // Everything from here to a running actor can fail (MCP root
        // validation, MCP startup, actor spawn). A freshly bound workspace
        // that never reaches a running session must not stay Ready and
        // owned by a dead session: release it as failed (resources retained
        // for explicit recovery/removal).
        // Set when the MCP inputs (attachments, workspace roots) are
        // rejected: nothing was connected, so the request creates no session.
        let mut mcp_inputs_rejected = false;
        let started = async {
            // Resolve MCP inputs (config + request + runtime attachments)
            let resolved = self
                .resolve_mcp_inputs(
                    &session_id,
                    cwd.as_deref(),
                    SessionMaterializationKind::New,
                    &req.mcp_servers,
                )
                .await
                .inspect_err(|_| mcp_inputs_rejected = true)?;
            crate::agent::native_mcp::check_setup_registrations(&req.mcp_servers, scope, true)
                .inspect_err(|_| mcp_inputs_rejected = true)?;

            // Materialize session actor (heavy: MCP startup, actor spawn)
            let materialization = self
                .materialize_session_actor(
                    session_id.clone(),
                    cwd.clone(),
                    &resolved,
                    parent_session_id.is_some(),
                    placement.as_ref(),
                    scope,
                )
                .await?;

            // Merge connected MCP peers (from runtime attachments)
            crate::agent::protocol::merge_connected_mcp_peers(
                materialization.runtime.mcp_tool_state.clone(),
                &resolved.connected_peers,
            )
            .await?;

            // The session is bound and running: release the isolation
            // barrier. Any failure above leaves it in place, so the session
            // stays non-runnable instead of falling back to local execution.
            if isolated {
                self.config
                    .provider
                    .history_store()
                    .complete_fork_isolation(&session_id)
                    .await
                    .map_err(|err| Error::internal_error().data(err.to_string()))?;
            }
            Ok::<_, Error>((resolved, materialization))
        }
        .await;
        let (resolved, materialization) = match started {
            Ok(started) => started,
            Err(err) => {
                if let Some(placement) = placement.as_ref().filter(|_| isolated)
                    && let Some(provider) = self.placement()
                {
                    let released = provider.release(placement, &session_id, &err).await;
                    if handoff_previous.is_some() {
                        // The workspace is not failed: ownership went back to
                        // the previous owner and the successor row is
                        // deleted. When the revert is refused the successor
                        // row stays, so `recover` can resolve it.
                        return Err(match released {
                            Ok(()) => {
                                self.discard_pending_handoff_successor(&session_id).await;
                                err
                            }
                            Err(incomplete) => incomplete,
                        });
                    }
                }
                if mcp_inputs_rejected
                    && let Err(delete_err) = self
                        .config
                        .provider
                        .history_store()
                        .delete_session(&session_id)
                        .await
                {
                    // Best effort: an isolated row keeps its barrier.
                    tracing::warn!(session_id, error = %delete_err, "failed to delete rejected session");
                }
                return Err(err);
            }
        };
        if handoff_previous.is_some() {
            self.record_handoff_workspace_binding(&session_id).await;
        }

        Ok(PreparedSession {
            session_id,
            actor_ref: materialization.actor_ref,
            runtime: materialization.runtime,
            mcp_servers: resolved.effective(),
            cwd,
            workspace_meta: placement
                .filter(|_| isolated)
                .and_then(|placement| placement.meta.map(Box::new)),
            context: self.config.clone(),
            events: self.config.event_sink.fanout().clone(),
            _single_flight_guard: None,
        })
    }

    /// A delegation-handoff successor that failed to start after ownership
    /// moved to it. The workspace is not failed: ownership goes back to the
    /// previous owner, which is writable again (its transferred marker is
    /// removed, so it can be handed off later), and the successor row is
    /// deleted. When the revert is refused the successor row stays, so the
    /// workspace keeps exactly one owner and `recover` can resolve it.
    pub(crate) async fn roll_back_handoff_successor(
        &self,
        binding: &WorkspaceBinding,
        successor: &str,
        previous: &str,
        cause: Error,
    ) -> Error {
        let Some(provider) = self.placement() else {
            return cause;
        };
        let placement = Placement::of_workspace(
            PlacedWorkspace::handed_off(binding.clone(), previous.to_owned()),
            None,
        );
        match provider.release(&placement, successor, &cause).await {
            Ok(()) => {
                self.discard_pending_handoff_successor(successor).await;
                cause
            }
            Err(incomplete) => incomplete,
        }
    }

    /// Prepare to load an existing session: validate, initialize MCP, spawn actor.
    ///
    /// This does NOT hold the registry lock. After this returns, the caller must
    /// register/finalize the prepared session before dropping it.
    ///
    /// Uses single-flight mechanism to prevent duplicate materialization of the same session.
    /// The returned `PreparedSession` keeps the per-session guard alive so the caller can
    /// safely register and finalize before concurrent waiters continue.
    pub async fn prepare_load_session(
        &self,
        req: LoadSessionRequest,
        registry: Option<&Mutex<SessionRegistry>>,
    ) -> Result<PreparedSessionResult, Error> {
        self.prepare_load_session_scoped(req, registry, None).await
    }

    pub(crate) async fn prepare_load_session_scoped(
        &self,
        req: LoadSessionRequest,
        registry: Option<&Mutex<SessionRegistry>>,
        scope: Option<&NativeMcpScope>,
    ) -> Result<PreparedSessionResult, Error> {
        self.prepare_load_session_inner(req, registry, false, scope)
            .await
    }

    pub async fn prepare_peer_load_session(
        &self,
        req: LoadSessionRequest,
        registry: &Mutex<SessionRegistry>,
    ) -> Result<PreparedSessionResult, Error> {
        self.prepare_load_session_inner(req, Some(registry), true, None)
            .await
    }

    async fn prepare_load_session_inner(
        &self,
        req: LoadSessionRequest,
        registry: Option<&Mutex<SessionRegistry>>,
        peer_request: bool,
        scope: Option<&NativeMcpScope>,
    ) -> Result<PreparedSessionResult, Error> {
        let session_id = req.session_id.to_string();
        self.validate_request_mcp_servers(&req.mcp_servers, scope)?;

        let single_flight_guard = self.acquire_session_lock(&session_id).await;

        if let Some(reg) = registry
            && let Some(existing) =
                crate::agent::session_registry::live_session(reg, &session_id).await
        {
            return Ok(PreparedSessionResult::AlreadyRegistered(existing));
        }

        // Validate session exists in DB (heavy I/O) and prefer its persisted cwd.
        let session = self
            .config
            .provider
            .history_store()
            .get_session(&session_id)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?
            .ok_or_else(|| {
                Error::invalid_params().data(serde_json::json!({
                    "message": "session not found",
                    "session_id": session_id,
                }))
            })?;

        let request_cwd = acp_cwd_to_optional(&req.cwd)?;
        if peer_request {
            self.check_peer_session_start(
                &session_id,
                request_cwd.is_some() || session.cwd.is_some() || !req.mcp_servers.is_empty(),
            )
            .await?;
        }
        // Resolve the persisted workspace binding ahead of any caller cwd:
        // bound sessions always use their bound execution path, conflicting
        // cwd requests and missing checkouts fail closed.
        let workspace = self
            .resolve_existing_workspace(&session_id, request_cwd.as_deref())
            .await?;
        let cwd = match &workspace {
            Some(placement) => placement.working_directory.clone(),
            None => session.cwd.or(request_cwd),
        };

        // Resolve MCP inputs (config + request + runtime attachments)
        let resolved = self
            .resolve_mcp_inputs(
                &session_id,
                cwd.as_deref(),
                SessionMaterializationKind::Load,
                &req.mcp_servers,
            )
            .await?;

        crate::agent::native_mcp::check_setup_registrations(&req.mcp_servers, scope, true)?;
        // Materialize session actor (heavy: MCP startup, actor spawn)
        let materialization = self
            .materialize_session_actor(
                session_id.clone(),
                cwd.clone(),
                &resolved,
                false,
                workspace.as_ref(),
                scope,
            )
            .await?;

        // Merge connected MCP peers (from runtime attachments)
        crate::agent::protocol::merge_connected_mcp_peers(
            materialization.runtime.mcp_tool_state.clone(),
            &resolved.connected_peers,
        )
        .await?;

        let prepared = PreparedSession {
            session_id,
            actor_ref: materialization.actor_ref,
            runtime: materialization.runtime,
            mcp_servers: resolved.effective(),
            cwd,
            workspace_meta: None,
            context: self.config.clone(),
            events: self.config.event_sink.fanout().clone(),
            _single_flight_guard: Some(single_flight_guard),
        };

        Ok(PreparedSessionResult::Prepared(prepared))
    }

    /// Prepare to resume an existing session: validate, optionally initialize MCP, spawn actor.
    ///
    /// This does NOT hold the registry lock. After this returns, the caller must
    /// register/finalize the prepared session before dropping it.
    ///
    /// Uses single-flight mechanism to prevent duplicate materialization of the same session.
    /// The returned `PreparedSession` keeps the per-session guard alive so the caller can
    /// safely register and finalize before concurrent waiters continue.
    pub async fn prepare_resume_session(
        &self,
        req: ResumeSessionRequest,
        registry: Option<&Mutex<SessionRegistry>>,
    ) -> Result<PreparedSessionResult, Error> {
        self.validate_request_mcp_servers(&req.mcp_servers, None)?;
        let single_flight_guard = self.acquire_session_lock(req.session_id.0.as_ref()).await;
        self.prepare_resume_session_locked(req, registry, single_flight_guard, None)
            .await
    }

    /// [`Self::prepare_resume_session`] for a caller that already holds the
    /// session's single-flight guard (from [`Self::lock_session`]) and
    /// validated the request's servers.
    pub(crate) async fn prepare_resume_session_locked(
        &self,
        req: ResumeSessionRequest,
        registry: Option<&Mutex<SessionRegistry>>,
        single_flight_guard: SessionSingleFlightGuard,
        scope: Option<&NativeMcpScope>,
    ) -> Result<PreparedSessionResult, Error> {
        let session_id = req.session_id.to_string();

        if let Some(reg) = registry
            && let Some(existing) =
                crate::agent::session_registry::live_session(reg, &session_id).await
        {
            return Ok(PreparedSessionResult::AlreadyRegistered(existing));
        }

        // Validate session exists in DB (heavy I/O) and prefer its persisted cwd.
        let session = self
            .config
            .provider
            .history_store()
            .get_session(&session_id)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?
            .ok_or_else(|| {
                Error::invalid_params().data(serde_json::json!({
                    "message": "session not found",
                    "session_id": session_id,
                }))
            })?;

        let request_cwd = acp_cwd_to_optional(&req.cwd)?;
        // Resolve the persisted workspace binding ahead of any caller cwd:
        // resume of a bound session always uses the persisted execution
        // path, conflicting cwd requests and missing checkouts fail closed.
        let workspace = self
            .resolve_existing_workspace(&session_id, request_cwd.as_deref())
            .await?;
        // Same precedence as load: a resumed session keeps its own workspace.
        let cwd = match &workspace {
            Some(placement) => placement.working_directory.clone(),
            None => session.cwd.or(request_cwd),
        };

        // Resolve MCP inputs (config + request + runtime attachments)
        let resolved = self
            .resolve_mcp_inputs(
                &session_id,
                cwd.as_deref(),
                SessionMaterializationKind::Resume,
                &req.mcp_servers,
            )
            .await?;

        crate::agent::native_mcp::check_setup_registrations(&req.mcp_servers, scope, true)?;
        // Materialize session actor (heavy: MCP startup, actor spawn)
        let materialization = self
            .materialize_session_actor(
                session_id.clone(),
                cwd.clone(),
                &resolved,
                false,
                workspace.as_ref(),
                scope,
            )
            .await?;

        // Merge connected MCP peers (from runtime attachments)
        crate::agent::protocol::merge_connected_mcp_peers(
            materialization.runtime.mcp_tool_state.clone(),
            &resolved.connected_peers,
        )
        .await?;

        let prepared = PreparedSession {
            session_id,
            actor_ref: materialization.actor_ref,
            runtime: materialization.runtime,
            mcp_servers: resolved.effective(),
            cwd: cwd.clone(),
            workspace_meta: None,
            context: self.config.clone(),
            events: self.config.event_sink.fanout().clone(),
            _single_flight_guard: Some(single_flight_guard),
        };

        Ok(PreparedSessionResult::Prepared(prepared))
    }

    /// Prepare to fork a session: create fork in DB.
    ///
    /// This does NOT hold the registry lock. After this returns, the caller
    /// can use the returned session ID to load the forked session.
    ///
    /// Native ACP has no fork-point field, so QueryMT clients may pass
    /// `_meta.querymt.message_id` (or `messageId`) to fork at a historical
    /// message boundary. Without that hint, this follows ACP's latest-state
    /// behavior by forking at the last stored message.
    pub async fn prepare_fork_session(
        &self,
        req: ForkSessionRequest,
    ) -> Result<ForkSessionResponse, Error> {
        check_setup_route(&req.mcp_servers, None)?;
        let source_session_id = req.session_id.to_string();

        // Validate source session exists (heavy I/O)
        let session = self
            .config
            .provider
            .history_store()
            .get_session(&source_session_id)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?
            .ok_or_else(|| {
                Error::invalid_params().data(serde_json::json!({
                    "message": "source session not found",
                    "session_id": source_session_id,
                }))
            })?;

        // Get history to find last message (heavy I/O)
        let history = self
            .config
            .provider
            .history_store()
            .get_history(&source_session_id)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?;

        // An invalid target is rejected here, before the isolation plan, so
        // no row or worktree exists.
        let target_message_id = resolve_fork_target(
            req.cursor_id.as_ref().map(|cursor| cursor.0.as_ref()),
            req.meta.as_ref(),
            &history,
        )?;

        // Resolve and validate the fork's isolation policy BEFORE any
        // conversation copy: invalid or unhonorable requests fail closed
        // here, creating no fork row and copying no history (F2). A
        // validated isolated fork persists its pending provisioning intent
        // during allocation, before any Git mutation.
        let fork_plan = self
            .plan_fork_isolation(
                &source_session_id,
                session.cwd.as_deref(),
                req.meta.as_ref(),
            )
            .await?;

        // Persist the startup barrier atomically with the conversation copy,
        // before allocation can fail or the process can be interrupted.
        let pending_intent = fork_plan.as_ref().map(|plan| plan.intent().clone());
        let new_session_id = self
            .config
            .provider
            .history_store()
            .fork_session_with_isolation_intent(
                &source_session_id,
                &target_message_id,
                crate::session::domain::ForkOrigin::User,
                pending_intent,
            )
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?;

        // Allocate the fork's own workspace per the validated plan; local
        // forks stay pure message copies. Allocation persists the pending
        // isolation intent (a `Provisioning` workspace record) before any
        // Git mutation, then binds the fork as the single writable owner.
        let fork_workspace = match (fork_plan, self.placement()) {
            (Some(plan), Some(provider)) => {
                Some(provider.commit_fork(plan, &new_session_id).await?)
            }
            _ => None,
        };

        let response = if let Some(placement) = &fork_workspace {
            self.finalize_fork_isolation(&new_session_id, placement)
                .await?
        } else {
            ForkSessionResponse::new(new_session_id)
        };
        Ok(response)
    }

    /// Resolve and validate the fork's isolation policy BEFORE the
    /// conversation copy (F2).
    ///
    /// Returns `Ok(None)` for local forks of unmanaged sources (pure message
    /// copy, no new workspace). Invalid meta, invalid option combinations, a
    /// local request against a managed source, missing isolation support, or
    /// a source without a usable cwd all fail closed here: no fork row is
    /// created and no history is copied. A managed source inherits isolation
    /// when the fork requests none.
    async fn plan_fork_isolation(
        &self,
        source_session_id: &str,
        source_session_cwd: Option<&std::path::Path>,
        meta: Option<&serde_json::Map<String, serde_json::Value>>,
    ) -> Result<Option<ForkPlan>, Error> {
        let requested = match crate::worktree::fork_creation_options_from_meta(meta)
            .map_err(|message| invalid_workspace_request(&message))?
        {
            Some(options) => {
                options
                    .validate()
                    .map_err(|message| invalid_workspace_request(&message))?;
                Some(options)
            }
            None => None,
        };
        self.ensure_resolvable(source_session_id).await?;
        let Some(provider) = self.placement() else {
            self.refuse_persisted_managed_session(source_session_id)
                .await?;
            if requested
                .as_ref()
                .is_some_and(crate::worktree::SessionCreationOptions::requests_isolation)
            {
                return Err(Self::isolation_unavailable());
            }
            return Ok(None);
        };
        provider
            .plan_fork(ForkSource::new(source_session_id, source_session_cwd, meta))
            .await
    }

    /// Explicitly complete a pending isolated fork's startup (retry path for
    /// failed or interrupted fork creation).
    ///
    /// Refuses when the session has no pending isolation intent or the
    /// composition has no placement provider: a pending fork is never
    /// downgraded to local execution. On success the fork owns exactly one
    /// ready workspace, its row cwd is the bound checkout, and the barrier is
    /// released, so load/resume resolve inside the fork's own checkout, never
    /// the source's. The response discloses that files reflect the source's
    /// contents at recovery time, not at fork-request time.
    ///
    /// # Errors
    /// Returns an error when the intent is missing, placement is
    /// unavailable, provisioning/owner binding fails, or the binding cannot
    /// be published (cwd persistence or barrier release). The pending intent
    /// survives every failure so the fork stays non-runnable and retryable.
    pub async fn recover_pending_fork(
        &self,
        session_id: &str,
    ) -> Result<ForkSessionResponse, Error> {
        let intent = self
            .config
            .provider
            .history_store()
            .get_pending_fork_isolation(session_id)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?
            .ok_or_else(|| {
                invalid_workspace_request("session has no pending fork isolation to recover")
            })?;
        let provider = self.placement().ok_or_else(|| {
            Error::internal_error().data(serde_json::json!({
                "message": "worktree isolation pending but no workspace service is \
                            configured; refusing to downgrade to shared execution",
            }))
        })?;
        // The pending intent is its own plan: the provider completes it,
        // reusing its bound workspace when a previous attempt already
        // attached it.
        let placement = provider
            .commit_fork(ForkPlan::new(intent.clone(), intent.clone()), session_id)
            .await?;
        let response = self.finalize_fork_isolation(session_id, &placement).await?;
        if intent.handoff_workspace_id.is_some() {
            self.record_handoff_workspace_binding(session_id).await;
        }
        Ok(response)
    }

    /// Persist the successor of an ownership handoff behind a durable
    /// startup barrier that names the workspace to adopt.
    ///
    /// The row's cwd is already the workspace's session cwd and its parent is
    /// the previous owner (origin `worktree`, no history copied). Until
    /// [`Self::publish_handoff_successor`] succeeds, load/resume refuse the
    /// session, so it can never run without owning the workspace.
    pub(crate) async fn create_pending_handoff_successor(
        &self,
        previous: &str,
        record: &crate::worktree::WorkspaceRecord,
        name: Option<String>,
    ) -> Result<String, Error> {
        let intent = crate::session::store::PendingForkIsolation {
            source_session_id: previous.to_owned(),
            source_cwd: record.session_cwd(),
            options: crate::worktree::WorkspaceCreationOptions {
                execution: crate::worktree::ExecutionMode::Worktree,
                baseline: record.requested_baseline_mode,
                base_ref: record.requested_base_ref.clone(),
            },
            handoff_workspace_id: Some(record.id.to_string()),
        };
        let context = self
            .config
            .provider
            .create_session_with_isolation_intent(
                Some(record.session_cwd()),
                Some(previous),
                Some(crate::session::domain::ForkOrigin::Worktree),
                &self.config.execution_config_snapshot(),
                Some(intent),
            )
            .await
            .map_err(|err| Error::internal_error().data(err.to_string()))?;
        let successor = context.session().public_id.clone();
        self.announce_prepared(&successor).await;
        if let Some(name) = name
            && let Err(err) = self
                .config
                .provider
                .history_store()
                .set_session_name(&successor, Some(name))
                .await
        {
            self.discard_pending_handoff_successor(&successor).await;
            return Err(Error::internal_error().data(err.to_string()));
        }
        Ok(successor)
    }

    /// Store `summary` as the first exchange (a compaction request and its
    /// summary) of a pending handoff successor.
    pub(crate) async fn seed_handoff_summary(
        &self,
        successor: &str,
        summary: &str,
    ) -> Result<(), crate::session::error::SessionError> {
        let (request, answer) =
            crate::session::compaction::SessionCompaction::create_compaction_messages(
                successor,
                summary,
                summary.len() / 4,
            );
        let store = self.config.provider.history_store();
        for message in [request, answer] {
            store.add_message(successor, message).await?;
        }
        Ok(())
    }

    /// Release a handoff successor's barrier. SQLite validates in one
    /// transaction that the session owns a ready workspace at its cwd.
    pub(crate) async fn publish_handoff_successor(&self, successor: &str) -> Result<(), Error> {
        self.config
            .provider
            .history_store()
            .complete_fork_isolation(successor)
            .await
            .map_err(|err| Error::internal_error().data(err.to_string()))?;
        self.record_handoff_workspace_binding(successor).await;
        Ok(())
    }

    /// Record the successor's `SessionWorkspaceBound` event, like every
    /// managed session. Best effort: the registry is authoritative.
    async fn record_handoff_workspace_binding(&self, successor: &str) {
        let Some(provider) = self.placement() else {
            return;
        };
        let Ok(Some(placement)) = provider.resolve_bound(successor, None).await else {
            return;
        };
        let (Some(workspace), cwd) = (placement.workspace_view, placement.working_directory) else {
            return;
        };
        if let Err(err) = self
            .config
            .emit_event_persisted(
                successor,
                AgentEventKind::SessionWorkspaceBound { workspace, cwd },
            )
            .await
        {
            tracing::warn!(successor, error = %err, "failed to record handoff workspace binding");
        }
    }

    /// Raises `SessionPrepared` for a session just created. A handler that
    /// fails does not fail the creation.
    async fn announce_prepared(&self, session_id: &str) {
        let stage = crate::extension::hook_stages::SessionPrepared {
            session_id: session_id.to_owned(),
        };
        if let Err(error) = self.config.raise(stage).await {
            tracing::warn!(session_id, %error, "a session preparation handler failed");
        }
    }

    /// Delete a successor that never became the owner (best effort: a
    /// failure leaves a non-runnable barrier session, never a runnable one).
    pub(crate) async fn discard_pending_handoff_successor(&self, successor: &str) {
        if let Err(err) = self
            .config
            .provider
            .history_store()
            .delete_session(successor)
            .await
        {
            tracing::warn!(successor, error = %err, "failed to discard handoff successor");
        }
    }

    /// Publish an isolated fork as runnable: persist the execution cwd,
    /// release the durable startup barrier, and build the disclosure
    /// response.
    ///
    /// The barrier release is the atomic publication point: SQLite validates
    /// in one transaction that the session row cwd equals the ready
    /// workspace's bound execution path before deleting the pending intent.
    /// Until that transaction commits, load/resume reject the session, so a
    /// fork interrupted anywhere before it can never run — in its own
    /// checkout or its source's.
    async fn finalize_fork_isolation(
        &self,
        fork_session_id: &str,
        placement: &Placement,
    ) -> Result<ForkSessionResponse, Error> {
        // Persist the fork's execution cwd consistently with its durable
        // workspace owner association: the session row, workspace binding,
        // session listing, load, and resume must all agree on the fork's
        // checkout with no external session-row rewrite. `fork_session`
        // copied the source's cwd into the fork row; an isolated fork must
        // not keep it. Fail closed — a fork that cannot record its own
        // checkout must never surface as runnable in the source checkout.
        self.config
            .provider
            .history_store()
            .set_session_cwd(fork_session_id, placement.working_directory.clone())
            .await
            .map_err(|e| {
                Error::internal_error().data(serde_json::json!({
                    "message": "isolated fork could not persist its execution cwd; \
                                refusing to expose a runnable fork in the source checkout",
                    "error": e.to_string(),
                }))
            })?;
        self.config
            .provider
            .history_store()
            .complete_fork_isolation(fork_session_id)
            .await
            .map_err(|err| Error::internal_error().data(err.to_string()))?;

        let meta = placement.meta.clone().map(|namespace| {
            serde_json::Map::from_iter([(
                querymt_agent_core::meta::QUERYMT_META_NAMESPACE.to_string(),
                serde_json::Value::Object(namespace),
            )])
        });
        Ok(ForkSessionResponse::new(fork_session_id.to_string()).meta(meta))
    }

    /// Finalize session after registration: emit events, register in DHT, initialize workspace index.
    ///
    /// This is called AFTER the session has been inserted into the registry.
    /// It does NOT hold the registry lock.
    pub async fn finalize_session(&self, prepared: &PreparedSession) -> Result<(), Error> {
        self.finalize_session_with_index(prepared, true).await
    }

    async fn check_peer_session_start(
        &self,
        session_id: &str,
        has_workspace_or_mcp: bool,
    ) -> Result<(), Error> {
        let confined = self
            .config
            .provider
            .history_store()
            .peer_session_origin(session_id)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?
            .is_some();
        if confined && (has_workspace_or_mcp || !self.supports_restricted_cold_resume()) {
            return Err(Error::from(crate::error::AgentError::MeshAccessDenied));
        }
        Ok(())
    }

    /// Whether a peer that does not act for the owner may resume a stored
    /// session from cold: the kernel's own MCP half, no owner rules stated
    /// by an extension, and every cold-resume fact an extension stated at
    /// install (the worktree extension states `false` while the runtime
    /// manages worktrees).
    pub fn supports_restricted_cold_resume(&self) -> bool {
        !self.config.has_owner_rules()
            && self.config.mcp_servers.is_empty()
            && self
                .config
                .session_mcp_attachment_source
                .is_statically_empty()
            && self.config.restricted_cold_resume_allowed()
    }

    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    pub async fn finalize_session_with_index(
        &self,
        prepared: &PreparedSession,
        initialize_workspace_index: bool,
    ) -> Result<(), Error> {
        // Emit SessionCreated before later setup events so callers that await finalization
        // can observe session creation deterministically.
        self.config
            .emit_event_persisted(&prepared.session_id, AgentEventKind::SessionCreated)
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?;

        // The workspace the session is bound to, read from the provider at
        // this moment.
        if let Some(provider) = self.placement()
            && let Some(placement) = provider.resolve_bound(&prepared.session_id, None).await?
            && let Some(workspace) = placement.workspace_view
        {
            self.config
                .emit_event_persisted(
                    &prepared.session_id,
                    AgentEventKind::SessionWorkspaceBound {
                        workspace,
                        cwd: prepared.cwd.clone(),
                    },
                )
                .await
                .map_err(|e| Error::internal_error().data(e.to_string()))?;
        }

        if let Ok(Some(llm_config)) = self
            .config
            .provider
            .history_store()
            .get_session_llm_config(&prepared.session_id)
            .await
        {
            let permission_mode = {
                let mode = *self
                    .config
                    .default_mode
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                crate::extension::hook_stages::permission_mode_label(mode).to_string()
            };
            let hook_result = self
                .config
                .raise(crate::extension::hook_stages::SessionStartRequest {
                    session_id: prepared.session_id.clone(),
                    cwd: prepared.cwd.clone(),
                    model: llm_config.model.clone(),
                    permission_mode,
                    source: "new_session".to_string(),
                })
                .await
                .map_err(|e| {
                    Error::internal_error().data(crate::extension::handler_cause(e).to_string())
                })?;
            for notice in hook_result.notices {
                self.config
                    .emit_event_persisted(
                        &prepared.session_id,
                        querymt_agent_core::events::AgentEventKind::HookNotice {
                            event_name: notice.event_name,
                            message: notice.message,
                            is_error: notice.is_error,
                        },
                    )
                    .await
                    .map_err(|e| Error::internal_error().data(e.to_string()))?;
            }
            if let Some(stop_reason) = hook_result.stop_reason {
                log::warn!(
                    "Session {}: session-start hook requested stop: {}",
                    prepared.session_id,
                    stop_reason
                );
            }
        }

        // Record the session's selection, unless its most recent
        // `provider_changed` already names it. The journal compares both with
        // the session's binding as it writes, so a switch that commits
        // meanwhile is not followed by the selection it replaced.
        let store = self.config.provider.history_store();
        let binding = match store.get_session_control(&prepared.session_id).await {
            Ok(Some(state)) => Some(state.effective_model),
            _ => {
                let stored = store.get_session_llm_config(&prepared.session_id).await;
                stored.ok().flatten().map(|c| config_binding(c, None))
            }
        };
        if let Some(binding) = binding {
            let event = selection_event(&self.config, &binding, catalog_window(&binding));
            self.config
                .event_sink
                .session_stream(&prepared.session_id)
                .emit_selection(event, SelectionRepeat::SameBinding)
                .await
                .map_err(|e| Error::internal_error().data(e.to_string()))?;
        }

        // Background: initialize workspace index (only if the path exists on this machine)
        if initialize_workspace_index && let Some(ref cwd_path) = prepared.cwd {
            if cwd_path.exists() {
                let manager_actor = self.config.workspace_manager_actor.clone();
                let runtime_clone = prepared.runtime.clone();
                let cwd_owned = cwd_path.clone();
                let repository_knowledge = self.config.repository_knowledge();
                // Automatic delivery gives up at a short deadline, so a cold
                // index would cost the first prompt its orientation. Build it
                // in the background now; a checkout without a manifest is left
                // untouched. Pull-only sessions stay fully lazy.
                if let Some(registry) = repository_knowledge.as_ref().filter(|_| {
                    // This session's own agent decides, not the profile.
                    self.config
                        .repository_delivery()
                        .is_some_and(|delivery| delivery.any_enabled())
                }) {
                    registry.spawn_prewarm(cwd_path.clone());
                }
                tokio::spawn(async move {
                    let root = querymt_agent_index::resolve_workspace_root(&cwd_owned);
                    match querymt_agent_index::get_or_create_workspace_with_timeout(
                        &manager_actor,
                        root,
                    )
                    .await
                    {
                        Ok(handle) => {
                            if let Some(registry) = repository_knowledge {
                                registry.spawn_change_hints(
                                    cwd_owned.clone(),
                                    handle.file_watcher.subscribe_changes(),
                                );
                            }
                            let _ = runtime_clone.workspace_handle.set(handle);
                        }
                        Err(e) => log::warn!("Failed to initialize workspace index: {}", e),
                    }
                });
            } else {
                log::debug!(
                    "SessionMaterializer: cwd {:?} does not exist, skipping workspace index",
                    cwd_path
                );
            }
        }

        // Emit SessionConfigured
        let mcp_servers = prepared
            .mcp_servers
            .iter()
            .map(|server| {
                if let McpServer::Acp(native) = server {
                    return Ok(querymt_agent_core::events::McpServerInfo {
                        transport: "acp".into(),
                        name: native.name.clone(),
                        command: None,
                        url: None,
                        env_names: None,
                        header_names: None,
                    });
                }
                crate::config::McpServerConfig::from_acp(server)
                    .map(querymt_agent_core::config::mcp::McpServerConfig::server_info)
            })
            .collect::<anyhow::Result<Vec<_>>>()
            .map_err(|e| Error::invalid_params().data(e.to_string()))?;
        self.config
            .emit_event_persisted(
                &prepared.session_id,
                querymt_agent_core::events::AgentEventKind::SessionConfigured {
                    cwd: prepared.cwd.clone(),
                    mcp_servers,
                    limits: self.config.get_session_limits(),
                },
            )
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?;

        Ok(())
    }

    /// Internal: Materialize a session actor: connect its MCP servers, record
    /// where each came from, and spawn the actor.
    async fn materialize_session_actor(
        &self,
        session_id: String,
        cwd: Option<PathBuf>,
        servers: &ResolvedSessionMcpInputs,
        initialize_fork: bool,
        placed: Option<&Placement>,
        scope: Option<&NativeMcpScope>,
    ) -> Result<SessionMaterialization, Error> {
        // No run of this process can exist yet, so a free lease with an
        // unmatched run_started means the previous owner died.
        crate::session::run_reconcile::reconcile_orphaned_run(&self.config, &session_id).await;
        // The parent's single-flight guard is held here: a handler must not
        // load, resume or lock the session.
        crate::session::run_reconcile::raise_session_reconcile(&self.config, &session_id).await;

        // The placement of the session's actor: the gate its mutations run
        // under and the activity lease of a managed checkout.
        let (mutation_gate, activity) = match self.placement() {
            Some(provider) => match provider
                .place_loaded(LoadedSession::new(&session_id, cwd.as_deref()), placed)
                .await?
            {
                Some(loaded) => (loaded.gate, loaded.lease),
                None => (None, None),
            },
            None => (None, None),
        };
        let tool_state = crate::agent::core::McpToolState::empty();
        let connect_ctx =
            crate::agent::mcp::McpConnectContext::for_session(&self.config, &servers.client);
        let effective_servers = servers.effective();
        let mcp_services = crate::agent::protocol::build_mcp_state_scoped(
            &effective_servers,
            &connect_ctx,
            self.config.pending_elicitations(),
            self.config.event_sink.clone(),
            session_id.clone(),
            &crate::agent::mcp::agent_implementation(),
            tool_state.clone(),
            // Only managed-checkout sessions run MCP servers inside the
            // bound workspace; legacy local sessions keep the agent
            // process working directory exactly as before.
            if activity.is_some() {
                cwd.as_deref()
            } else {
                None
            },
            scope,
        )
        .await?;

        if initialize_fork {
            crate::session::runtime::SessionForkHelper::initialize_fork(
                self.config.provider.history_store(),
                &session_id,
            )
            .await
            .map_err(|e| Error::internal_error().data(e.to_string()))?;
        }

        let initial_reasoning_effort = self.config.provider.initial_config().reasoning_effort;
        let reasoning_effort = match self
            .config
            .provider
            .history_store()
            .get_session_llm_config(&session_id)
            .await
        {
            Ok(Some(config)) => match config
                .params
                .as_ref()
                .and_then(|params| params.get("reasoning_effort"))
            {
                Some(value) => match serde_json::from_value(value.clone()) {
                    Ok(effort) => Some(effort),
                    Err(err) => {
                        tracing::warn!(
                            session_id,
                            error = %err,
                            "invalid persisted reasoning effort; using initial config"
                        );
                        initial_reasoning_effort
                    }
                },
                None => None,
            },
            Ok(None) => {
                tracing::warn!(
                    session_id,
                    "session LLM config missing; using initial reasoning config"
                );
                initial_reasoning_effort
            }
            Err(err) => {
                tracing::warn!(
                    session_id,
                    error = %err,
                    "failed to load persisted reasoning effort; using initial config"
                );
                initial_reasoning_effort
            }
        };
        let control_state = match self
            .config
            .provider
            .history_store()
            .get_session_control(&session_id)
            .await
        {
            Ok(state) => state,
            Err(error) => {
                tracing::warn!(
                    session_id,
                    error = %error,
                    "failed to load persisted session control; rebuilding from session state"
                );
                None
            }
        };
        let runtime = SessionRuntime::new(cwd.clone(), mcp_services, tool_state);
        runtime
            .mcp_servers
            .set_sources(servers.base.clone(), servers.client.clone());
        let _ = runtime.managed_checkout.set(activity.is_some());
        // The command catalogs resolve what the session advertises and
        // expands with, and start their watch of its folder; the watch ends
        // with the runtime (it lives in the runtime's per-session map).
        {
            let cx = crate::extension::SessionToolsCx::of_runtime(
                &self.config,
                &runtime,
                &session_id,
                None,
            );
            for catalog in self.config.turn_ports.load().command_catalogs() {
                catalog.opened(&cx);
            }
        }
        if let Some(activity) = activity {
            let _ = runtime.workspace_activity.set(activity);
        }
        if let Some(gate) = mutation_gate {
            // Freshly created runtime, so this cannot already be initialized.
            let _ = runtime.mutation_gate.set(gate);
        }
        let mut actor = SessionActor::new(self.config.clone(), session_id.clone(), runtime.clone())
            .with_reasoning_effort(reasoning_effort);
        if let Some(control_state) = control_state {
            actor = actor.with_control_state(control_state);
        }
        let actor_ref = SessionActor::spawn(actor);

        // Bridge will be set during registration if available
        // We defer this to avoid needing the registry lock

        Ok(SessionMaterialization { actor_ref, runtime })
    }
}

/// The message a `session/fork` forks after, the one rule for every fork
/// (local, and remote on the owning node).
///
/// Precedence: the cursor, then the `_meta.querymt.message_id` hint, then the
/// last message. An explicit target (cursor or hint) must be a message of the
/// source session; otherwise the request fails with `-32602` and nothing is
/// created, so a fork can never be cut at another session's message and an
/// invalid cursor never falls back to forking the whole session.
pub fn resolve_fork_target(
    cursor_id: Option<&str>,
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
    history: &[querymt_agent_core::model::AgentMessage],
) -> Result<String, Error> {
    if let Some(cursor_id) = cursor_id {
        return fork_message_id_from_cursor(cursor_id, history);
    }
    if let Some(hint) = fork_message_id_from_meta(meta) {
        return history
            .iter()
            .any(|message| message.id == hint)
            .then(|| hint.to_owned())
            .ok_or_else(|| {
                Error::invalid_params().data(serde_json::json!({
                    "message": "message does not belong to the source session",
                    "messageId": hint,
                }))
            });
    }
    history
        .last()
        .map(|message| message.id.clone())
        .ok_or_else(|| crate::error::AgentError::EmptySessionFork.into())
}

/// The message a `session/fork` cursor forks after.
///
/// Rejects with `-32602` a cursor that does not decode, is not forkable
/// (thought, tool call or compaction anchors), or names a message that is not
/// in the source session's history (never announced there, or announced on
/// another session). The fork keeps the source history through that message.
fn fork_message_id_from_cursor(
    cursor_id: &str,
    history: &[querymt_agent_core::model::AgentMessage],
) -> Result<String, Error> {
    let message_id = forkable_cursor_message_id(cursor_id)?;
    history
        .iter()
        .any(|message| message.id == message_id)
        .then_some(message_id)
        .ok_or_else(|| invalid_cursor(cursor_id, "cursor does not belong to the source session"))
}

fn invalid_cursor(cursor_id: &str, reason: &str) -> Error {
    Error::invalid_params().data(serde_json::json!({
        "message": reason,
        "cursorId": cursor_id,
    }))
}

/// The message id of a cursor `session/fork` may use, from the id alone:
/// rejects with `-32602` a cursor that does not decode or is not forkable.
/// Needs no session, so a node that does not own the source can reject early;
/// whether the message belongs to the source is checked against its history.
pub fn forkable_cursor_message_id(cursor_id: &str) -> Result<String, Error> {
    use querymt_agent_core::replay::CursorTarget;

    let target = CursorTarget::decode(cursor_id)
        .ok_or_else(|| invalid_cursor(cursor_id, "unknown cursor"))?;
    target
        .forkable_message_id()
        .map(ToOwned::to_owned)
        .ok_or_else(|| invalid_cursor(cursor_id, "cursor is not forkable"))
}

pub fn fork_message_id_from_meta(
    meta: Option<&serde_json::Map<String, serde_json::Value>>,
) -> Option<&str> {
    let querymt = meta?.get("querymt")?;
    querymt
        .get("message_id")
        .or_else(|| querymt.get("messageId"))
        .and_then(serde_json::Value::as_str)
        .filter(|message_id| !message_id.is_empty())
}

/// Why a session may be loaded for replay but never run or mutated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ReadOnlyReason {
    /// The session handed its workspace to `owner`.
    OwnerTransferred { owner: String },
    /// The session's workspace was archived (or is being, or was, removed).
    WorkspaceArchived { workspace_id: String },
}

impl ReadOnlyReason {
    test_support_pub! {
    /// Stable machine-readable code, shared by errors and load disclosure.
    fn code(&self) -> &'static str {
        match self {
            Self::OwnerTransferred { .. } => "owner_transferred",
            Self::WorkspaceArchived { .. } => "workspace_archived",
        }
    }
    }

    /// The `_meta.querymt.sessionAccess` value disclosed on `session/load`.
    pub(crate) fn access_meta(&self) -> serde_json::Value {
        match self {
            Self::OwnerTransferred { owner } => serde_json::json!({
                "mode": "read_only",
                "reason": self.code(),
                "ownerSessionId": owner,
            }),
            Self::WorkspaceArchived { workspace_id } => serde_json::json!({
                "mode": "read_only",
                "reason": self.code(),
                "workspaceId": workspace_id,
            }),
        }
    }

    /// Human-readable refusal text.
    pub(crate) fn message(&self, session_id: &str) -> String {
        match self {
            Self::OwnerTransferred { owner } => {
                format!("session {session_id} handed its workspace to {owner} and is read-only")
            }
            Self::WorkspaceArchived { workspace_id } => format!(
                "session {session_id}'s workspace {workspace_id} is archived and the \
                 session is read-only; use /worktree remove to delete the checkout"
            ),
        }
    }

    /// Stable refusal for an operation on a read-only session.
    pub fn error(&self, session_id: &str) -> Error {
        let mut data = match self {
            Self::OwnerTransferred { owner } => serde_json::json!({ "ownerSessionId": owner }),
            Self::WorkspaceArchived { workspace_id } => {
                serde_json::json!({ "workspaceId": workspace_id })
            }
        };
        data["message"] = self.message(session_id).into();
        data["code"] = self.code().into();
        Error::invalid_request().data(data)
    }
}

/// A malformed workspace request (options or missing cwd) is invalid params.
fn invalid_workspace_request(message: &str) -> Error {
    Error::invalid_params().data(serde_json::json!({
        "code": "invalid_options",
        "message": message,
    }))
}

#[cfg(test)]
mod fork_meta_tests {
    use super::*;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::agent::core::ToolPolicy;
    use crate::session::backend::StorageBackend;
    use crate::session::domain::ForkOrigin;
    use crate::session::provider::SessionProvider;
    use crate::session::store::SessionStore;
    use crate::test_utils::{
        MockLlmProvider, MockSessionStore, SharedLlmProvider, TestProviderFactory, mock_llm_config,
        mock_plugin_registry, mock_session,
    };
    use querymt::LLMParams;
    use querymt::chat::ChatRole;
    use querymt_agent_core::model::AgentMessage;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    fn message(id: &str, session_id: &str) -> AgentMessage {
        let mut message = AgentMessage::new(session_id.to_string(), ChatRole::User);
        message.id = id.to_string();
        message
    }

    async fn materializer_with_store(store: MockSessionStore) -> SessionMaterializer {
        let provider = Arc::new(Mutex::new(MockLlmProvider::new()));
        let shared = SharedLlmProvider {
            inner: provider,
            tools: vec![].into_boxed_slice(),
        };
        let factory = Arc::new(TestProviderFactory::new(shared));
        let (plugin_registry, _temp) = mock_plugin_registry(factory).expect("registry");
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into())
                .await
                .expect("create event store"),
        );
        let store: Arc<dyn SessionStore> = Arc::new(store);
        let provider = Arc::new(SessionProvider::new(
            Arc::new(plugin_registry),
            store,
            LLMParams::new().provider("mock").model("mock-model"),
        ));
        let config = Arc::new(
            AgentConfigBuilder::from_provider(storage.clone(), provider, storage.event_journal())
                .with_tool_policy(ToolPolicy::ProviderOnly)
                .build(),
        );
        SessionMaterializer::new(config)
    }

    /// A restricted peer session cannot be cold-resumed where owner hooks
    /// are enabled: a hook can implement admission rules the peer's grant
    /// does not know. Without hooks the same configuration supports it.
    #[tokio::test]
    async fn restricted_cold_resume_is_unsupported_when_owner_hooks_are_enabled() {
        let agent = crate::test_utils::TestAgent::with_mock_provider(SharedLlmProvider::new(
            MockLlmProvider::new(),
            vec![],
        ))
        .await;
        assert!(SessionMaterializer::new(agent.config.clone()).supports_restricted_cold_resume());

        let mut config = (*agent.config).clone();
        config.set_stages(
            crate::extension::scripted_stage_tests::state_owner_rules_and_workspace_changes,
        );
        assert!(!SessionMaterializer::new(Arc::new(config)).supports_restricted_cold_resume());
    }

    #[tokio::test]
    async fn prepare_fork_session_uses_querymt_message_id_meta() {
        let source_session_id = "source-session".to_string();
        let history_session_id = source_session_id.clone();
        let fork_source_id = source_session_id.clone();
        let session = mock_session(&source_session_id);
        let llm_config = mock_llm_config();
        let mut store = MockSessionStore::new();
        store
            .expect_get_session()
            .returning(move |_| Ok(Some(session.clone())))
            .times(1);
        store
            .expect_get_history()
            .returning(move |_| {
                Ok(vec![
                    message("msg-1", &history_session_id),
                    message("msg-2", &history_session_id),
                ])
            })
            .times(1);
        store
            .expect_fork_session()
            .withf(move |source, target, origin| {
                source == fork_source_id && target == "msg-1" && *origin == ForkOrigin::User
            })
            .returning(|_, _, _| Ok("forked-session".to_string()))
            .times(1);
        store
            .expect_get_session_llm_config()
            .returning(move |_| Ok(Some(llm_config.clone())))
            .times(0..);
        store
            .expect_list_sessions()
            .returning(|| Ok(vec![]))
            .times(0..);

        let materializer = materializer_with_store(store).await;
        let mut meta = serde_json::Map::new();
        meta.insert(
            "querymt".to_string(),
            serde_json::json!({ "message_id": "msg-1" }),
        );
        let req = ForkSessionRequest::new(
            crate::acp::protocol::SessionId::from(source_session_id),
            std::path::PathBuf::from("/tmp"),
        )
        .meta(meta);

        let response = materializer
            .prepare_fork_session(req)
            .await
            .expect("fork session");
        assert_eq!(response.session_id.to_string(), "forked-session");
    }

    #[tokio::test]
    async fn prepare_fork_session_without_meta_uses_latest_message() {
        let source_session_id = "source-session".to_string();
        let history_session_id = source_session_id.clone();
        let fork_source_id = source_session_id.clone();
        let session = mock_session(&source_session_id);
        let llm_config = mock_llm_config();
        let mut store = MockSessionStore::new();
        store
            .expect_get_session()
            .returning(move |_| Ok(Some(session.clone())))
            .times(1);
        store
            .expect_get_history()
            .returning(move |_| {
                Ok(vec![
                    message("msg-1", &history_session_id),
                    message("msg-2", &history_session_id),
                ])
            })
            .times(1);
        store
            .expect_fork_session()
            .withf(move |source, target, origin| {
                source == fork_source_id && target == "msg-2" && *origin == ForkOrigin::User
            })
            .returning(|_, _, _| Ok("forked-session".to_string()))
            .times(1);
        store
            .expect_get_session_llm_config()
            .returning(move |_| Ok(Some(llm_config.clone())))
            .times(0..);
        store
            .expect_list_sessions()
            .returning(|| Ok(vec![]))
            .times(0..);

        let materializer = materializer_with_store(store).await;
        let req = ForkSessionRequest::new(
            crate::acp::protocol::SessionId::from(source_session_id),
            std::path::PathBuf::from("/tmp"),
        );

        let response = materializer
            .prepare_fork_session(req)
            .await
            .expect("fork session");
        assert_eq!(response.session_id.to_string(), "forked-session");
    }

    #[test]
    fn fork_message_id_from_meta_accepts_snake_and_camel_case() {
        let mut snake = serde_json::Map::new();
        snake.insert(
            "querymt".to_string(),
            serde_json::json!({ "message_id": "msg-1" }),
        );
        assert_eq!(fork_message_id_from_meta(Some(&snake)), Some("msg-1"));

        let mut camel = serde_json::Map::new();
        camel.insert(
            "querymt".to_string(),
            serde_json::json!({ "messageId": "msg-2" }),
        );
        assert_eq!(fork_message_id_from_meta(Some(&camel)), Some("msg-2"));
    }
}

/// Workspace binding for new/load/resume (git-worktree-workspaces).
///
/// Exercises the real allocator against a real Git repository through the
/// same `WorkspaceService` a configured agent would use, so the fail-closed
/// paths (missing checkout, conflicting cwd, duplicate writable owner) are
/// observed end to end.
#[cfg(test)]
mod worktree_binding_tests {
    use super::*;
    use crate::acp::protocol::SessionId;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::agent::core::ToolPolicy;
    use crate::extension::TurnPorts;
    use crate::session::backend::StorageBackend;
    use crate::session::provider::SessionProvider;
    use crate::session::sqlite_storage::SqliteStorage;
    use crate::session::store::SessionStore as _;
    use crate::test_utils::{
        MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
    };
    use crate::worktree::test_support::{commit_files, init_repo, materialize};
    use querymt::LLMParams;
    use std::path::PathBuf;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    // The worktree binding tests that need a real placement provider run in the
    // worktree package (`querymt-agent-worktree`, module `worktree_binding_tests`):
    // 31 of the 51 (task 8.11, deviations.md DEV-178). The 17 that stay here run
    // with no provider, which is what pins the kernel's no-provider answers, and
    // three run over this scripted placement.

    struct WorktreeFixture {
        materializer: SessionMaterializer,
        storage: Arc<SqliteStorage>,
        repo: tempfile::TempDir,
        _storage_root: tempfile::TempDir,
    }

    /// A scripted placement: canned placements and errors. It allocates no
    /// checkout and writes no registry row; a session it is asked about lives
    /// where it was asked for.
    struct ScriptedPlacement {
        /// `plan_fork` answers a plan; `commit_fork` then fails.
        fork_fails_after_the_copy: bool,
        /// The test fails when `place_new` is asked.
        forbid_place_new: bool,
    }

    #[async_trait::async_trait]
    impl crate::extension::SessionPlacement for ScriptedPlacement {
        async fn place_new(
            &self,
            _: crate::extension::NewSession<'_>,
        ) -> Result<Option<crate::extension::Placement>, Error> {
            assert!(
                !self.forbid_place_new,
                "the kernel's lineage check answers before any provider call"
            );
            Ok(None)
        }
        async fn place_loaded(
            &self,
            _: crate::extension::LoadedSession<'_>,
            _: Option<&crate::extension::Placement>,
        ) -> Result<Option<crate::extension::Placement>, Error> {
            Ok(None)
        }
        async fn bind_new(&self, _: &crate::extension::Placement, _: &str) -> Result<(), Error> {
            Ok(())
        }
        async fn in_managed_checkout(
            &self,
            _: &str,
            _: Option<&std::path::Path>,
        ) -> Result<bool, Error> {
            Ok(false)
        }
        async fn resolve_bound(
            &self,
            _: &str,
            _: Option<&std::path::Path>,
        ) -> Result<Option<crate::extension::Placement>, Error> {
            Ok(None)
        }
        async fn plan_fork(
            &self,
            source: crate::extension::ForkSource<'_>,
        ) -> Result<Option<crate::extension::ForkPlan>, Error> {
            if !self.fork_fails_after_the_copy {
                return Ok(None);
            }
            let intent = crate::session::store::PendingForkIsolation {
                source_session_id: source.source_session_id.to_owned(),
                source_cwd: source.source_cwd.map(std::path::Path::to_path_buf).unwrap(),
                options: crate::worktree::WorkspaceCreationOptions {
                    execution: crate::worktree::ExecutionMode::Worktree,
                    baseline: crate::worktree::BaselineMode::CurrentWorkingTree,
                    base_ref: None,
                },
                handoff_workspace_id: None,
            };
            Ok(Some(crate::extension::ForkPlan::new((), intent)))
        }
        async fn commit_fork(
            &self,
            _: crate::extension::ForkPlan,
            _: &str,
        ) -> Result<crate::extension::Placement, Error> {
            Err(Error::internal_error().data("scripted: allocation failed after the copy"))
        }
        async fn release(
            &self,
            _: &crate::extension::Placement,
            _: &str,
            _: &Error,
        ) -> Result<(), Error> {
            Ok(())
        }
    }

    /// A fixture with no placement provider: the composition has no worktree
    /// extension.
    async fn worktree_fixture() -> WorktreeFixture {
        worktree_fixture_inner(None).await
    }

    /// A fixture whose composition has this scripted placement.
    async fn worktree_fixture_placed(placement: ScriptedPlacement) -> WorktreeFixture {
        worktree_fixture_inner(Some(Arc::new(placement))).await
    }

    async fn worktree_fixture_inner(
        placement: Option<Arc<dyn crate::extension::SessionPlacement>>,
    ) -> WorktreeFixture {
        let storage_root = tempfile::TempDir::new().unwrap();
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("create sqlite storage")
                .with_run_lease_root(storage_root.path().join("run-leases")),
        );
        let provider_inner = Arc::new(Mutex::new(MockLlmProvider::new()));
        let shared = SharedLlmProvider {
            inner: provider_inner,
            tools: vec![].into_boxed_slice(),
        };
        let factory = Arc::new(TestProviderFactory::new(shared));
        let (plugin_registry, _plugin_dir) = mock_plugin_registry(factory).expect("registry");
        let provider = Arc::new(SessionProvider::new(
            Arc::new(plugin_registry),
            storage.clone(),
            LLMParams::new().provider("mock").model("mock-model"),
        ));

        let repo = init_repo();
        commit_files(repo.path(), "initial", &[("README.md", "hello\n")]);
        materialize(repo.path(), &[("README.md", "hello\n")]);

        let builder =
            AgentConfigBuilder::from_provider(storage.clone(), provider, storage.event_journal())
                .with_tool_policy(ToolPolicy::ProviderOnly);
        let config = Arc::new(builder.build());
        if let Some(placement) = placement {
            config
                .turn_ports
                .store(Arc::new(TurnPorts::placing(placement)));
        }
        let materializer = SessionMaterializer::new(config);
        WorktreeFixture {
            materializer,
            storage,
            repo,
            _storage_root: storage_root,
        }
    }

    fn worktree_meta(value: &serde_json::Value) -> serde_json::Map<String, serde_json::Value> {
        let mut meta = serde_json::Map::new();
        meta.insert(
            "querymt".to_string(),
            serde_json::json!({ crate::worktree::SESSION_WORKSPACE_META_KEY: value }),
        );
        meta
    }

    fn isolation_meta() -> serde_json::Map<String, serde_json::Value> {
        worktree_meta(&serde_json::json!({ "execution": "worktree" }))
    }

    #[tokio::test]
    async fn requested_isolation_fails_closed_without_a_workspace_service() {
        let fx = worktree_fixture().await;
        let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(isolation_meta());
        let err = match fx.materializer.prepare_new_session(req).await {
            Err(err) => err,
            Ok(_) => panic!("isolation without a service must fail closed"),
        };
        let rendered = format!("{err:?}");
        assert!(
            rendered.contains("no workspace service"),
            "diagnostic: {rendered}"
        );
    }

    #[tokio::test]
    async fn load_reconciles_orphaned_run_before_registering_actor() {
        use crate::session::projection::EventJournal;
        let fx = worktree_fixture_placed(ScriptedPlacement {
            fork_fails_after_the_copy: false,
            forbid_place_new: false,
        })
        .await;
        let req = NewSessionRequest::new(fx.repo.path().to_path_buf());
        let session_id = fx
            .materializer
            .prepare_new_session(req)
            .await
            .expect("session prepares")
            .session_id
            .clone();
        crate::session::run_reconcile::fixtures::seed(
            &fx.storage,
            &session_id,
            querymt_agent_core::events::AgentEventKind::RunStarted {
                run_id: "orphan".into(),
                origin: "interactive".into(),
            },
        )
        .await;

        let load = LoadSessionRequest::new(SessionId::from(session_id.clone()), PathBuf::new());
        let _prepared = fx
            .materializer
            .prepare_load_session(load, None)
            .await
            .unwrap();

        let interrupted = fx
            .storage
            .load_session_stream(&session_id, None, None)
            .await
            .unwrap()
            .into_iter()
            .filter(|e| {
                matches!(&e.kind, querymt_agent_core::events::AgentEventKind::RunCompleted { run_id, outcome, .. }
                    if run_id == "orphan" && outcome == "interrupted")
            })
            .count();
        assert_eq!(interrupted, 1);
    }

    #[tokio::test]
    async fn finalize_session_persists_setup_events_before_returning() {
        use crate::session::projection::EventJournal;
        let fx = worktree_fixture().await;
        let prepared = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
            .await
            .expect("session prepares");
        fx.materializer
            .finalize_session(&prepared)
            .await
            .expect("session finalizes");

        // Read immediately, with no sleep: queued setup events must already be
        // persisted when finalization returns.
        let kinds = fx
            .storage
            .load_session_stream(&prepared.session_id, None, None)
            .await
            .unwrap()
            .into_iter()
            .map(|e| e.kind)
            .collect::<Vec<_>>();
        assert!(
            kinds.iter().any(|k| matches!(
                k,
                querymt_agent_core::events::AgentEventKind::SessionConfigured { .. }
            )),
            "SessionConfigured must be persisted before finalize_session returns: {kinds:?}"
        );
    }

    /// Every `provider_changed` stored for the session, as
    /// `(provider, model, config_id, provider_node_id)`.
    async fn stored_selections(
        fx: &WorktreeFixture,
        session_id: &str,
    ) -> Vec<(String, String, i64, Option<String>)> {
        use crate::session::projection::EventJournal;
        fx.storage
            .load_session_stream(session_id, None, None)
            .await
            .unwrap()
            .into_iter()
            .filter_map(|e| match e.kind {
                querymt_agent_core::events::AgentEventKind::ProviderChanged {
                    provider,
                    model,
                    config_id,
                    provider_node_id,
                    ..
                } => Some((provider, model, config_id, provider_node_id)),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn new_session_records_its_selection() {
        let fx = worktree_fixture().await;
        let prepared = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
            .await
            .expect("session prepares");
        fx.materializer.finalize_session(&prepared).await.unwrap();
        assert_eq!(
            stored_selections(&fx, &prepared.session_id).await.len(),
            1,
            "exactly one selection is stored"
        );
    }

    #[tokio::test]
    async fn loading_a_session_does_not_repeat_the_selection() {
        let fx = worktree_fixture().await;
        let prepared = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
            .await
            .expect("session prepares");
        fx.materializer.finalize_session(&prepared).await.unwrap();
        let first = stored_selections(&fx, &prepared.session_id).await;
        assert_eq!(first.len(), 1);

        for _ in 0..2 {
            let load = LoadSessionRequest::new(
                SessionId::from(prepared.session_id.clone()),
                PathBuf::new(),
            );
            let loaded = fx
                .materializer
                .prepare_load_session(load, None)
                .await
                .unwrap();
            let PreparedSessionResult::Prepared(loaded) = loaded else {
                panic!("a local session prepares");
            };
            fx.materializer.finalize_session(&loaded).await.unwrap();
        }
        assert_eq!(stored_selections(&fx, &prepared.session_id).await, first);
    }

    #[tokio::test]
    async fn a_load_with_a_different_selection_records_it() {
        let fx = worktree_fixture().await;
        let prepared = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
            .await
            .expect("session prepares");
        // The journal's latest selection names another model.
        crate::session::run_reconcile::fixtures::seed(
            &fx.storage,
            &prepared.session_id,
            querymt_agent_core::events::AgentEventKind::ProviderChanged {
                provider: "mock".into(),
                model: "older-model".into(),
                config_id: 999,
                context_limit: None,
                provider_node_id: None,
                model_id: None,
            },
        )
        .await;
        fx.materializer.finalize_session(&prepared).await.unwrap();
        let stored = stored_selections(&fx, &prepared.session_id).await;
        assert_eq!(stored.len(), 2, "{stored:?}");
        assert_ne!(stored[1].2, 999);
    }

    /// A load records the id a recipe's session reports, not its weights file.
    #[tokio::test]
    async fn a_load_records_the_reported_model_id() {
        use crate::agent::session_control::SessionControlState;
        use crate::extension::{ModelSelection, ModelSelectionRequest, SelectionAnswer};
        use crate::session::projection::EventJournal;

        struct RecipeIds;
        #[async_trait::async_trait]
        impl ModelSelection for RecipeIds {
            async fn select(&self, _: &ModelSelectionRequest) -> SelectionAnswer {
                SelectionAnswer::NotMine
            }
            fn owns(&self, model: &str) -> bool {
                model.starts_with("recipe:")
            }
        }

        let fx = worktree_fixture().await;
        let prepared = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
            .await
            .expect("session prepares");
        let config = &fx.materializer.config;
        let ports = crate::extension::scripted_commands_tests::selecting(Arc::new(RecipeIds));
        config.turn_ports.store(Arc::new(ports));
        let store = config.provider.history_store();
        let stored = store.get_session_llm_config(&prepared.session_id).await;
        let mut binding = config_binding(stored.unwrap().unwrap(), None);
        binding.model_id = format!("{}/recipe:r", binding.provider);
        let state = SessionControlState {
            revision: 1,
            active_mode: crate::agent::core::AgentMode::Build,
            reasoning_effort: None,
            effective_model: binding.clone(),
            mode_models: HashMap::from([("build".to_string(), binding.clone())]),
        };
        store
            .commit_session_control(&prepared.session_id, 0, &state)
            .await
            .unwrap();

        fx.materializer.finalize_session(&prepared).await.unwrap();

        let last = fx.storage.last_provider_changed(&prepared.session_id).await;
        let AgentEventKind::ProviderChanged { model_id, .. } = last.unwrap().unwrap().kind else {
            panic!("a selection is stored");
        };
        assert_eq!(model_id, Some(binding.model_id));
    }

    /// Start a session with `servers`, finalize it and return the stored
    /// `session_configured` event as it is read back from the session store.
    async fn stored_session_configured(
        servers: Vec<McpServer>,
    ) -> (Vec<querymt_agent_core::events::McpServerInfo>, String) {
        use crate::session::projection::EventJournal;
        let fx = worktree_fixture().await;
        let prepared = fx
            .materializer
            .prepare_new_session(
                NewSessionRequest::new(fx.repo.path().to_path_buf()).mcp_servers(servers),
            )
            .await
            .expect("session prepares (failing client servers are skipped)");
        fx.materializer.finalize_session(&prepared).await.unwrap();
        let stored = fx
            .storage
            .load_session_stream(&prepared.session_id, None, None)
            .await
            .unwrap()
            .into_iter()
            .find_map(|e| match e.kind {
                querymt_agent_core::events::AgentEventKind::SessionConfigured {
                    mcp_servers,
                    ..
                } => Some(mcp_servers),
                _ => None,
            })
            .expect("a stored session_configured event");
        let json = serde_json::to_string(&stored).unwrap();
        (stored, json)
    }

    /// Covers mcp-server-connection / Stdio server in the session event.
    #[tokio::test]
    async fn stdio_server_in_the_session_event() {
        let api = McpServer::Stdio(
            crate::acp::protocol::McpServerStdio::new("api", "/bin/false")
                .args(vec!["--token=abc123".to_string()])
                .env(vec![crate::acp::protocol::EnvVariable::new(
                    "API_KEY",
                    "secret123",
                )]),
        );
        let (stored, json) = stored_session_configured(vec![api]).await;
        assert_eq!(stored.len(), 1);
        assert_eq!(stored[0].name, "api");
        assert_eq!(stored[0].env_names, Some(vec!["API_KEY".to_string()]));
        assert!(
            !json.contains("abc123") && !json.contains("secret123"),
            "{json}"
        );
    }

    /// Covers mcp-server-connection / HTTP server in the session event.
    #[tokio::test]
    async fn http_server_in_the_session_event() {
        let docs = McpServer::Http(
            crate::acp::protocol::McpServerHttp::new("docs", "http://localhost:1/mcp?key=abc123")
                .headers(vec![crate::acp::protocol::HttpHeader::new(
                    "Authorization",
                    "Bearer token123",
                )]),
        );
        let (stored, json) = stored_session_configured(vec![docs]).await;
        assert_eq!(stored[0].url.as_deref(), Some("http://localhost:1/mcp"));
        assert_eq!(
            stored[0].header_names,
            Some(vec!["Authorization".to_string()])
        );
        assert!(
            !json.contains("abc123") && !json.contains("token123"),
            "{json}"
        );
    }

    #[tokio::test]
    async fn resume_without_cwd_uses_the_stored_session_cwd() {
        let fx = worktree_fixture().await;
        let stored = fx.repo.path().to_path_buf();
        let session_id = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(stored.clone()))
            .await
            .expect("session prepares")
            .session_id;

        let resume = ResumeSessionRequest::new(SessionId::from(session_id), PathBuf::new());
        let resumed = match fx
            .materializer
            .prepare_resume_session(resume, None)
            .await
            .expect("resume without cwd")
        {
            PreparedSessionResult::Prepared(prepared) => prepared,
            PreparedSessionResult::AlreadyRegistered(_) => panic!("session was never registered"),
        };
        assert_eq!(resumed.cwd.as_deref(), Some(stored.as_path()));
    }

    async fn assert_new_session_rejected(servers: Vec<McpServer>, needle: &str) {
        let fx = worktree_fixture().await;
        let before = fx.storage.list_sessions().await.unwrap().len();
        let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).mcp_servers(servers);
        let err = match fx.materializer.prepare_new_session(req).await {
            Err(err) => err,
            Ok(_) => panic!("the request must be rejected"),
        };
        assert_eq!(err.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
        assert!(format!("{err:?}").contains(needle), "{err:?}");
        assert_eq!(
            fx.storage.list_sessions().await.unwrap().len(),
            before,
            "a rejected request must not create a session"
        );
    }

    /// Covers session-mcp-servers / Duplicate names on new session.
    #[tokio::test]
    async fn duplicate_names_on_new_session() {
        let docs_stdio = McpServer::Stdio(crate::acp::protocol::McpServerStdio::new(
            "docs",
            "/bin/false",
        ));
        let docs_http = McpServer::Http(crate::acp::protocol::McpServerHttp::new(
            "docs",
            "http://127.0.0.1:1/mcp",
        ));
        assert_new_session_rejected(vec![docs_stdio, docs_http], "docs").await;
    }

    /// Covers mcp-server-connection / Invalid client-supplied server.
    #[tokio::test]
    async fn mixed_list_fails_atomically() {
        use crate::acp::protocol::{McpServerAcp, McpServerAcpId};
        use crate::agent::native_mcp::{
            NativeMcpFailure, NativeMcpOperation, NativeMcpPort, NativeMcpScope,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};
        use tokio_util::sync::CancellationToken;

        #[derive(Default)]
        struct CountingPort(AtomicUsize);

        #[async_trait::async_trait]
        impl NativeMcpPort for CountingPort {
            fn check_registrations(&self, declarations: &[McpServerAcp]) -> Result<(), Error> {
                if declarations
                    .iter()
                    .any(|server| server.server_id.0.as_ref() == "rebound")
                {
                    return Err(Error::invalid_params().data("Conflicting native MCP registration"));
                }
                Ok(())
            }

            fn admit_registrations(&self, _: &[McpServerAcp]) -> Result<(), Error> {
                panic!("invalid mixed setup must not reserve registrations");
            }

            async fn request(
                &self,
                _: &McpServerAcpId,
                _: NativeMcpOperation,
            ) -> Result<serde_json::Value, NativeMcpFailure> {
                self.0.fetch_add(1, Ordering::Relaxed);
                Err(NativeMcpFailure::InvalidCarrier)
            }
        }

        let fx = worktree_fixture().await;
        let runtime = crate::agent::handle::AgentRuntime::from_config_uninstalled(
            fx.materializer.config.clone(),
        );
        let port = Arc::new(CountingPort::default());
        let scope = NativeMcpScope::new(port.clone(), CancellationToken::new());
        let native = |name, id: &str| McpServer::Acp(McpServerAcp::new(name, id.to_owned()));
        let peer = crate::config::McpServerConfig::stdio("peer", "/bin/false").to_acp();
        let before = fx.storage.list_sessions().await.unwrap().len();
        for invalid in [
            native("other", ""),
            native("peer", "p2"),
            native("other", "p1"),
            native("other", "rebound"),
        ] {
            let req = NewSessionRequest::new(fx.repo.path().to_path_buf()).mcp_servers(vec![
                peer.clone(),
                native("native", "p1"),
                invalid,
            ]);
            let err = runtime
                .new_session_scoped(req, Some(&scope))
                .await
                .unwrap_err();
            assert_eq!(err.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
            assert_eq!(fx.storage.list_sessions().await.unwrap().len(), before);
            assert_eq!(port.0.load(Ordering::Relaxed), 0);
        }
    }

    #[tokio::test]
    async fn invalid_client_supplied_server() {
        // A working server before the invalid one must not be connected
        // either: validation runs first.
        let ok = crate::config::McpServerConfig::stdio("fine", "/bin/false").to_acp();
        let bad = crate::config::McpServerConfig::http("bad-sock", "http://localhost/mcp")
            .with_socket_path("")
            .to_acp();
        assert_new_session_rejected(vec![ok.clone(), bad], "bad-sock").await;
        // A header the socket transport manages itself is invalid settings
        // too, not a connection failure to skip.
        let reserved = crate::config::McpServerConfig::http("sock-accept", "http://localhost/mcp")
            .with_socket_path("/tmp/qmt-test.sock")
            .with_headers([("Accept".to_string(), "text/plain".to_string())].into())
            .to_acp();
        assert_new_session_rejected(vec![ok.clone(), reserved], "sock-accept").await;
        let bad_header = crate::config::McpServerConfig::http("bad-header", "http://localhost/mcp")
            .with_headers([("X-Key".to_string(), "a\nb".to_string())].into())
            .to_acp();
        assert_new_session_rejected(vec![ok, bad_header], "bad-header").await;
    }

    /// Covers mcp-server-connection / Client-supplied server requests OAuth.
    #[tokio::test]
    async fn client_supplied_server_requests_oauth() {
        let server = crate::config::McpServerConfig::http("other", "https://other.test/mcp")
            .with_auth(crate::config::McpAuth::oauth(["read"]))
            .to_acp();
        assert_new_session_rejected(
            vec![server],
            "OAuth MCP servers must be declared in the agent configuration: other",
        )
        .await;
    }

    fn user_message(session_id: &str, id: &str) -> querymt_agent_core::model::AgentMessage {
        let mut message = querymt_agent_core::model::AgentMessage::new(
            session_id.to_string(),
            querymt::chat::ChatRole::User,
        );
        message.id = id.to_string();
        message
    }

    async fn seed_history(storage: &SqliteStorage, session_id: &str, ids: &[&str]) {
        for id in ids {
            storage
                .add_message(session_id, user_message(session_id, id))
                .await
                .expect("history seeded");
        }
    }

    #[tokio::test]
    async fn isolated_fork_without_a_workspace_service_fails_closed() {
        let fx = worktree_fixture().await;
        let req = NewSessionRequest::new(fx.repo.path().to_path_buf());
        let source = fx
            .materializer
            .prepare_new_session(req)
            .await
            .expect("local source prepares");
        let source_id = source.session_id.clone();
        drop(source);
        seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;
        let sessions_before = fx.storage.list_sessions().await.unwrap().len();

        let err = match fx
            .materializer
            .prepare_fork_session(
                ForkSessionRequest::new(
                    SessionId::from(source_id.clone()),
                    fx.repo.path().to_path_buf(),
                )
                .meta(isolation_meta()),
            )
            .await
        {
            Err(err) => err,
            Ok(_) => panic!("isolation without a service must fail closed"),
        };
        assert!(
            format!("{err:?}").contains("no workspace service"),
            "diagnostic: {err:?}"
        );
        // The request failed closed BEFORE the conversation copy: no fork
        // row was created and the source history is untouched.
        assert_eq!(
            fx.storage.list_sessions().await.unwrap().len(),
            sessions_before,
            "an unhonorable fork request must not create a session row"
        );
    }

    /// An invalid fork request fails closed before any conversation copy:
    /// no fork row, no copied messages, and the source session untouched.
    #[tokio::test]
    async fn pending_fork_provisioning_is_not_runnable_as_local() {
        let fx = worktree_fixture().await;
        let source = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
            .await
            .unwrap();
        let source_id = source.session_id.clone();
        let source_cwd = source.cwd.clone().unwrap();
        drop(source);
        seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;

        let intent = crate::session::store::PendingForkIsolation {
            source_session_id: source_id.clone(),
            source_cwd: source_cwd.clone(),
            options: crate::worktree::SessionCreationOptions::isolated_worktree(
                crate::worktree::BaselineMode::CurrentWorkingTree,
            )
            .to_workspace_options(),
            handoff_workspace_id: None,
        };
        // Stop at the actual copy transaction boundary, before any workspace
        // exists. Both history and intent must already be durable here.
        let fork_id = fx
            .storage
            .fork_session_with_isolation_intent(
                &source_id,
                "msg-1",
                crate::session::domain::ForkOrigin::User,
                Some(intent.clone()),
            )
            .await
            .unwrap();
        assert_eq!(fx.storage.get_history(&fork_id).await.unwrap().len(), 1);
        assert_eq!(
            fx.storage
                .get_pending_fork_isolation(&fork_id)
                .await
                .unwrap(),
            Some(intent)
        );
        assert!(
            fx.storage
                .workspace_repository()
                .unwrap()
                .get_workspace_by_session(&fork_id)
                .await
                .unwrap()
                .is_none()
        );
        assert!(
            fx.storage.complete_fork_isolation(&fork_id).await.is_err(),
            "an unbound fork cannot release its startup barrier"
        );

        // A fresh materializer without an isolation service must still reject
        // the pending fork rather than treating it as a legacy local session.
        let restarted = SessionMaterializer::new(fx.materializer.config.clone());
        let load = LoadSessionRequest::new(SessionId::from(fork_id.clone()), PathBuf::new());
        let err = match restarted.prepare_load_session(load, None).await {
            Err(err) => err,
            Ok(_) => panic!("a pending fork must not be loadable"),
        };
        assert!(
            format!("{err:?}").contains("fork isolation is pending"),
            "{err:?}"
        );
        let resume = ResumeSessionRequest::new(SessionId::from(fork_id.clone()), source_cwd);
        assert!(
            restarted
                .prepare_resume_session(resume, None)
                .await
                .is_err()
        );
        let listed = fx.storage.list_sessions().await.unwrap();
        assert!(listed.iter().any(|session| session.public_id == fork_id));
        assert!(
            fx.storage
                .get_pending_fork_isolation(&fork_id)
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn failed_fork_allocation_retains_pending_intent() {
        let fx = worktree_fixture_placed(ScriptedPlacement {
            fork_fails_after_the_copy: true,
            forbid_place_new: false,
        })
        .await;
        // Git cannot materialize an empty directory in the child checkout,
        // so allocation fails after the conversation copy has committed.
        let cwd = fx.repo.path().join("empty-session-cwd");
        std::fs::create_dir(&cwd).unwrap();
        let source = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(cwd.clone()))
            .await
            .unwrap();
        let source_id = source.session_id.clone();
        drop(source);
        seed_history(fx.storage.as_ref(), &source_id, &["msg-1"]).await;
        assert!(
            fx.materializer
                .prepare_fork_session(
                    ForkSessionRequest::new(SessionId::from(source_id.clone()), cwd)
                        .meta(isolation_meta()),
                )
                .await
                .is_err()
        );
        let sessions = fx.storage.list_sessions().await.unwrap();
        assert_eq!(sessions.len(), 2);
        let fork = sessions.iter().find(|s| s.public_id != source_id).unwrap();
        assert_eq!(
            fx.storage.get_history(&fork.public_id).await.unwrap().len(),
            1
        );
        assert!(
            fx.storage
                .get_pending_fork_isolation(&fork.public_id)
                .await
                .unwrap()
                .is_some()
        );
        let restarted = SessionMaterializer::new(fx.materializer.config.clone());
        assert!(
            restarted
                .prepare_load_session(
                    LoadSessionRequest::new(
                        SessionId::from(fork.public_id.clone()),
                        PathBuf::new()
                    ),
                    None,
                )
                .await
                .is_err()
        );
    }

    /// Injected owner-binding failure after a successful allocation: the
    /// fork compensates the unused workspace to `Failed`, the pending intent
    /// survives, load/resume (including on a fresh materializer) refuse to
    /// run the fork anywhere — least of all the source checkout — and the
    /// listing exposes the pending-isolation state (11.4/11.5).
    #[tokio::test]
    async fn unknown_lineage_source_is_rejected_before_allocation() {
        let fx = worktree_fixture_placed(ScriptedPlacement {
            fork_fails_after_the_copy: false,
            forbid_place_new: true,
        })
        .await;
        let meta = worktree_meta(&serde_json::json!({
            "execution": "worktree",
            "sourceSessionId": "no-such-session",
        }));
        let err = match fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()).meta(meta))
            .await
        {
            Err(err) => err,
            Ok(_) => panic!("an unknown source session must be rejected"),
        };
        assert!(format!("{err:?}").contains("does not exist"), "{err:?}");
        let registry = fx.storage.workspace_repository().unwrap();
        assert!(registry.list_workspaces().await.unwrap().is_empty());
        assert!(fx.storage.list_sessions().await.unwrap().is_empty());
    }

    async fn cursor_source(fx: &WorktreeFixture, ids: &[&str]) -> String {
        let source = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
            .await
            .expect("local source prepares");
        let source_id = source.session_id.clone();
        drop(source);
        seed_history(fx.storage.as_ref(), &source_id, ids).await;
        source_id
    }

    fn fork_request(
        source_id: &str,
        cursor: Option<&str>,
        hint: Option<&str>,
    ) -> ForkSessionRequest {
        let mut req = ForkSessionRequest::new(
            SessionId::from(source_id.to_owned()),
            std::path::PathBuf::from("/tmp"),
        );
        if let Some(cursor) = cursor {
            req.cursor_id = Some(cursor.to_owned().into());
        }
        if let Some(hint) = hint {
            let mut meta = serde_json::Map::new();
            meta.insert(
                "querymt".to_string(),
                serde_json::json!({ "message_id": hint }),
            );
            req = req.meta(meta);
        }
        req
    }

    /// How many messages the fork `response` holds.
    async fn forked_messages(
        fx: &WorktreeFixture,
        response: &crate::acp::protocol::ForkSessionResponse,
    ) -> usize {
        fx.storage
            .get_history(&response.session_id.to_string())
            .await
            .expect("fork history")
            .len()
    }

    async fn assert_rejected_without_a_fork(
        fx: &WorktreeFixture,
        source_id: &str,
        cursor: &str,
        hint: Option<&str>,
    ) {
        let sessions_before = fx.storage.list_sessions().await.unwrap().len();
        let error = match fx
            .materializer
            .prepare_fork_session(fork_request(source_id, Some(cursor), hint))
            .await
        {
            Err(error) => error,
            Ok(_) => panic!("cursor `{cursor}` must be rejected"),
        };
        assert_eq!(
            error.code,
            agent_client_protocol::ErrorCode::new(-32602),
            "{error:?}"
        );
        assert_eq!(
            fx.storage.list_sessions().await.unwrap().len(),
            sessions_before,
            "no fork session exists afterwards"
        );
    }

    /// Scenario "Fork at an agent message cursor": the fork keeps the source
    /// history through the anchored message, that message included.
    #[tokio::test]
    async fn fork_at_an_agent_message_cursor() {
        let fx = worktree_fixture().await;
        let source_id = cursor_source(&fx, &["msg-1", "msg-2", "msg-3", "msg-4"]).await;

        let response = fx
            .materializer
            .prepare_fork_session(fork_request(&source_id, Some("m:msg-2"), None))
            .await
            .expect("fork at the cursor");

        let history = fx
            .storage
            .get_history(&response.session_id.to_string())
            .await
            .expect("fork history");
        assert_eq!(history.len(), 2, "through msg-2 and nothing after it");
        assert!(
            history.iter().all(|message| message.id != "msg-2"),
            "the fork's messages have their own ids"
        );
        // Forking at the message through the hint gives the same boundary.
        let hinted = fx
            .materializer
            .prepare_fork_session(fork_request(&source_id, None, Some("msg-2")))
            .await
            .expect("fork at the hint");
        assert_eq!(forked_messages(&fx, &hinted).await, 2);
    }

    /// Scenario "Message id hint still works".
    #[tokio::test]
    async fn message_id_hint_still_works() {
        let fx = worktree_fixture().await;
        let source_id = cursor_source(&fx, &["msg-1", "msg-2", "msg-3"]).await;

        let response = fx
            .materializer
            .prepare_fork_session(fork_request(&source_id, None, Some("msg-1")))
            .await
            .expect("fork at the hint");

        assert_eq!(forked_messages(&fx, &response).await, 1);
    }

    /// Scenario "Cursor takes precedence over the message id hint".
    #[tokio::test]
    async fn cursor_takes_precedence_over_the_message_id_hint() {
        let fx = worktree_fixture().await;
        let source_id = cursor_source(&fx, &["msg-1", "msg-2", "msg-3"]).await;

        let response = fx
            .materializer
            .prepare_fork_session(fork_request(&source_id, Some("m:msg-3"), Some("msg-1")))
            .await
            .expect("fork at the cursor");

        assert_eq!(forked_messages(&fx, &response).await, 3, "the cursor wins");
    }

    /// The `message_id` hint follows the same rule as a cursor: it must be a
    /// message of the source session, so a fork is never cut at another
    /// session's message.
    #[tokio::test]
    async fn message_id_hint_from_another_session_is_rejected() {
        let fx = worktree_fixture().await;
        let a = cursor_source(&fx, &["a-1", "a-2"]).await;
        let _b = cursor_source(&fx, &["b-1", "b-2"]).await;
        let sessions_before = fx.storage.list_sessions().await.unwrap().len();

        for hint in ["b-2", "never-existed"] {
            let error = match fx
                .materializer
                .prepare_fork_session(fork_request(&a, None, Some(hint)))
                .await
            {
                Err(error) => error,
                Ok(_) => panic!("hint `{hint}` must be rejected"),
            };
            assert_eq!(error.code, agent_client_protocol::ErrorCode::new(-32602));
        }
        assert_eq!(
            fx.storage.list_sessions().await.unwrap().len(),
            sessions_before,
            "no fork session exists afterwards"
        );
    }

    /// Scenario "Unknown cursor is rejected": it does not decode, or it names
    /// a message the source never had. Neither falls back to a whole fork.
    #[tokio::test]
    async fn unknown_cursor_is_rejected() {
        let fx = worktree_fixture().await;
        let source_id = cursor_source(&fx, &["msg-1", "msg-2"]).await;

        for cursor in ["m:never-announced", "x:msg-1", "msg-1", "m:", ""] {
            assert_rejected_without_a_fork(&fx, &source_id, cursor, None).await;
        }
        // A valid hint does not rescue an invalid cursor.
        assert_rejected_without_a_fork(&fx, &source_id, "m:never-announced", Some("msg-1")).await;
    }

    /// Scenario "Non-forkable cursor is rejected": tool-call, thought and
    /// compaction anchors.
    #[tokio::test]
    async fn non_forkable_cursor_is_rejected() {
        let fx = worktree_fixture().await;
        let source_id = cursor_source(&fx, &["msg-1", "msg-2"]).await;

        for cursor in ["c:call-1", "t:msg-1", "k:cmp-1"] {
            assert_rejected_without_a_fork(&fx, &source_id, cursor, None).await;
        }
    }

    /// Scenario "Cursor from another session is rejected": a forkable cursor
    /// of session `b` means nothing on session `a`.
    #[tokio::test]
    async fn cursor_from_another_session_is_rejected() {
        let fx = worktree_fixture().await;
        let a = cursor_source(&fx, &["a-1", "a-2"]).await;
        let b = cursor_source(&fx, &["b-1", "b-2"]).await;

        assert_rejected_without_a_fork(&fx, &a, "m:b-2", None).await;
        // The same cursor works on the session that has the message.
        let response = fx
            .materializer
            .prepare_fork_session(fork_request(&b, Some("m:b-2"), None))
            .await
            .expect("fork on the owning session");
        assert_eq!(forked_messages(&fx, &response).await, 2);
    }
}

#[cfg(test)]
mod repository_warmup_tests {
    use super::*;
    use crate::agent::agent_config_builder::AgentConfigBuilder;
    use crate::agent::core::ToolPolicy;
    use crate::config::{
        RepositoryKnowledgeDeliveryOverride, RepositoryKnowledgeDeliverySettings,
        RepositoryKnowledgeSettings,
    };
    use crate::session::backend::StorageBackend as _;
    use crate::session::provider::SessionProvider;
    use crate::session::sqlite_storage::SqliteStorage;
    use crate::test_utils::{
        MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
    };
    use querymt::LLMParams;
    use querymt_agent_knowledge::RepositoryKnowledgeRegistry;
    use std::sync::Arc;
    use tokio::sync::Mutex;

    struct Fx {
        materializer: SessionMaterializer,
        registry: Arc<RepositoryKnowledgeRegistry>,
        repo: tempfile::TempDir,
        cache: tempfile::TempDir,
        _plugins: tempfile::TempDir,
    }

    /// An agent over a registry whose profile delivery is `profile`, with its
    /// own delivery `over`ride, and a checkout that has a knowledge manifest.
    async fn fixture(
        profile: RepositoryKnowledgeDeliverySettings,
        over: RepositoryKnowledgeDeliveryOverride,
    ) -> Fx {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let shared = SharedLlmProvider {
            inner: Arc::new(Mutex::new(MockLlmProvider::new())),
            tools: vec![].into_boxed_slice(),
        };
        let factory = Arc::new(TestProviderFactory::new(shared));
        let (plugin_registry, plugins) = mock_plugin_registry(factory).expect("registry");
        let provider = Arc::new(SessionProvider::new(
            Arc::new(plugin_registry),
            storage.clone(),
            LLMParams::new().provider("mock").model("mock-model"),
        ));
        let repo = tempfile::tempdir().unwrap();
        for (path, body) in [
            (".git/HEAD", "ref: refs/heads/main\n"),
            (
                ".qmt/knowledge.toml",
                "version = 1\n[documents]\ninclude = [\"docs/**/*.md\"]\n",
            ),
            (
                "docs/arch.md",
                "# Architecture\n\nThe scheduler dispatches tasks.\n",
            ),
        ] {
            let target = repo.path().join(path);
            std::fs::create_dir_all(target.parent().unwrap()).unwrap();
            std::fs::write(target, body).unwrap();
        }
        let cache = tempfile::tempdir().unwrap();
        let registry = RepositoryKnowledgeRegistry::from_settings_in(
            &RepositoryKnowledgeSettings {
                delivery: profile,
                ..RepositoryKnowledgeSettings::enabled()
            },
            cache.path().join("config"),
        )
        .expect("registry");
        let config =
            AgentConfigBuilder::from_provider(storage.clone(), provider, storage.event_journal())
                .with_tool_policy(ToolPolicy::ProviderOnly)
                .with_repository_knowledge(Some(registry.clone()))
                .with_repository_delivery_override(over)
                .build();
        Fx {
            materializer: SessionMaterializer::new(Arc::new(config)),
            registry,
            repo,
            cache,
            _plugins: plugins,
        }
    }

    fn files_below(dir: &std::path::Path) -> usize {
        std::fs::read_dir(dir)
            .into_iter()
            .flatten()
            .flatten()
            .map(|entry| {
                let path = entry.path();
                if path.is_dir() { files_below(&path) } else { 1 }
            })
            .sum()
    }

    async fn create_session(fx: &Fx) {
        use crate::acp::protocol::NewSessionRequest;
        let prepared = fx
            .materializer
            .prepare_new_session(NewSessionRequest::new(fx.repo.path().to_path_buf()))
            .await
            .expect("session prepares");
        // The warm-up starts when the session is finalized.
        fx.materializer
            .finalize_session_with_index(&prepared, true)
            .await
            .expect("session finalizes");
    }

    #[tokio::test]
    async fn delegate_with_orientation_warms_its_checkout() {
        // Profile stages are off; this agent's own override turns one on.
        let fx = fixture(
            Default::default(),
            RepositoryKnowledgeDeliveryOverride {
                orientation: Some(true),
                ..Default::default()
            },
        )
        .await;
        create_session(&fx).await;
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(15);
        while files_below(fx.cache.path()) == 0 && std::time::Instant::now() < deadline {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert!(
            files_below(fx.cache.path()) > 0,
            "the checkout's index appears"
        );
    }

    #[tokio::test]
    async fn delegate_that_opted_out_does_not_warm_its_checkout() {
        // The profile has orientation on; this agent opts out of both stages.
        let fx = fixture(
            RepositoryKnowledgeDeliverySettings {
                orientation: true,
                ..Default::default()
            },
            RepositoryKnowledgeDeliveryOverride {
                orientation: Some(false),
                index_context: Some(false),
                ..Default::default()
            },
        )
        .await;
        create_session(&fx).await;
        assert!(!fx.registry.is_warming(Some(fx.repo.path())));
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        assert_eq!(files_below(fx.cache.path()), 0, "no index was built");
    }
}

/// [`SessionMaterializer::prepare_new_session_with_workspace`] for the tests of
/// `querymt-agent-worktree` (the preallocated-delegate tests and their helper). Forwarding only:
/// same arguments, same return type.
#[cfg(any(test, feature = "test-support"))]
#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl SessionMaterializer {
    // Reason: a test-support wrapper after the test module, so the kernel check counts no line of it (DEV-140).
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(
        clippy::items_after_test_module,
        reason = "test-support item after the test mod"
    )]
    pub async fn prepare_new_session_with_workspace_for_tests(
        &self,
        req: NewSessionRequest,
        preallocated: Option<PreallocatedWorkspace>,
    ) -> Result<PreparedSession, Error> {
        self.prepare_new_session_with_workspace(req, preallocated, None)
            .await
    }

    // Reason: a test-support accessor after the test module, so the kernel check counts no line of it (DEV-140).
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(
        clippy::items_after_test_module,
        reason = "test-support item after the test mod"
    )]
    pub fn config_for_tests(&self) -> &Arc<KernelContext> {
        &self.config
    }
}
