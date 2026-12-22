//! Remote session connection coordinator (plan §2).
//!
//! One canonical recovery algorithm for remote session connectivity, shared
//! by UI attach, extension attach, and future operation-recovery callers.
//! The coordinator owns:
//!
//! - bookmark lookup and validation (durable identity),
//! - existing attachment reuse (no preflight RTT for healthy attachments),
//! - per-session single-flight synchronization (recovery gate),
//! - scoped DHT lookup with node-manager resume fallback,
//! - handoff resolution,
//! - bounded control health verification,
//! - merged bookmark persistence,
//! - structured outcomes and tracing.
//!
//! The registry mutex is never used as the recovery lock; recovery is
//! serialized per session by [`RemoteConnectGate`]. Transactional
//! prepare/commit/cleanup attachment internals arrive in Phase 4 — until
//! then all funnel through the single `SessionRegistry::attach_remote_session`
//! path used here.

// `derive` copies an item's `allow` onto the impls it generates, where an item-level `expect`
// cannot reach, so the two `allow(dead_code)` enums below are covered from the module.
#![expect(
    clippy::allow_attributes,
    reason = "the `dead_code` allows below fire in some build configurations only, and `derive` copies them onto generated impls"
)]

use super::*;
use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::handle::remote_mesh::RemoteMeshInternalExt as _;
use crate::handle::remote_nodes::RemoteNodesExt as _;
use crate::handle::remote_session_load::RemoteSessionLoadInternalExt as _;
use crate::handle::remote_sessions::RemoteSessionsExt as _;
use crate::handle::remote_sessions::RemoteSessionsInternalExt as _;

use querymt_agent_kernel::error::AgentError;
use querymt_agent_kernel::session::store::{RemoteSessionBookmark, RemoteSessionBookmarkUpdate};
use std::collections::HashMap;
use std::time::{Duration, Instant};
use tracing::Instrument;

/// Shared slot used to hand a prepared-but-uncommitted attachment candidate
/// back to the connect coordinator when the connect budget cancels the
/// in-flight recovery future. Parking the candidate keeps it reachable after
/// the future is dropped, so the coordinator can run the full async teardown
/// (remote forwarder unsubscribe + relay unlink) that plain `Drop` cannot.
type PreparedCandidateSlot =
    std::sync::Arc<std::sync::Mutex<Option<crate::attachments::PreparedRemoteAttachment>>>;

/// How long a first-time attach may spend looking up the owner's display
/// label; the node id is used when the lookup takes longer.
const REMOTE_NODE_LABEL_BUDGET: Duration = Duration::from_millis(1_000);

/// A candidate attachment that passed its health check and whose bookmark is
/// saved, waiting to be installed outside the connect budget.
pub(crate) struct VerifiedRemoteAttachment {
    prepared: crate::attachments::PreparedRemoteAttachment,
    expected_attachment_id: Option<u64>,
    outcome: RemoteConnectOutcome,
    bookmark: RemoteSessionBookmark,
    backfill_sink: std::sync::Arc<querymt_agent_services::event_sink::EventSink>,
    sync_cursor: Option<i64>,
    windowed: bool,
}

/// A session actor found on its owner, and how it was found.
pub(crate) struct LocatedRemoteActor {
    remote_ref: kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
    preferred_scope: Option<crate::scope::MeshScopeId>,
    outcome: RemoteConnectOutcome,
}

// ── Reason / outcome / result types ─────────────────────────────────────

/// Why a connect attempt is running. Drives timeout budgets and default
/// attachment-replacement semantics.
//
// Some variants are only constructed by Phase 6/8 callers (operation recovery,
// offline-first open, startup reattach) and this module's own tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[cfg_attr(not(test), allow(dead_code, reason = "unused in some build configs"))]
pub(crate) enum RemoteConnectReason {
    /// Opening a session view (interactive, latency-sensitive).
    Open,
    /// User-driven reconnect; expected to fix a broken attachment.
    ExplicitReconnect,
    /// An operation failed against the current attachment.
    OperationRecovery,
    /// Startup reattachment of bookmarked sessions.
    StartupReattach,
    /// Attaching the session a delegation opened on a remote member.
    Delegation,
    /// Extension-level attach request (`remote/attachSession`,
    /// `remote/createSession`). The attach of a session that already has a
    /// bookmark is a repair reconnect: it runs as [`Self::ExplicitReconnect`]
    /// with [`RemoteReplacePolicy::ReplaceCurrent`] (decided under the gate).
    ExtensionAttach,
}

impl RemoteConnectReason {
    pub(crate) fn as_str(self) -> &'static str {
        match self {
            Self::Open => "open",
            Self::ExplicitReconnect => "explicit_reconnect",
            Self::OperationRecovery => "operation_recovery",
            Self::StartupReattach => "startup_reattach",
            Self::Delegation => "delegation",
            Self::ExtensionAttach => "extension_attach",
        }
    }

    /// Replacement semantics used by the plan-shaped 3-arg entry point.
    ///
    /// `ExplicitReconnect` always reinstalls (the user asked to fix the
    /// attachment). `OperationRecovery` also forces replacement — Phase 6
    /// callers should prefer [`RemoteReplacePolicy::ReplaceIfMatches`] to
    /// stay generation-exact. Open-time and first-attach paths reuse.
    pub(crate) fn default_replace_policy(self) -> RemoteReplacePolicy {
        match self {
            Self::Open | Self::StartupReattach | Self::ExtensionAttach | Self::Delegation => {
                RemoteReplacePolicy::ReuseIfPresent
            }
            Self::ExplicitReconnect | Self::OperationRecovery => {
                RemoteReplacePolicy::ReplaceCurrent
            }
        }
    }

    /// Total budget for the recovery stages (lookup/resume/attach/health).
    /// The reuse fast path is never budget-bound. Each reason is separately
    /// overridable via env so operators can tune per environment.
    pub(crate) fn connect_budget(self) -> Duration {
        let (env_var, default_ms) = match self {
            Self::Open => ("QUERYMT_REMOTE_CONNECT_OPEN_BUDGET_MS", 5_000),
            Self::ExplicitReconnect => ("QUERYMT_REMOTE_CONNECT_RECONNECT_BUDGET_MS", 15_000),
            Self::OperationRecovery => ("QUERYMT_REMOTE_CONNECT_OPERATION_BUDGET_MS", 10_000),
            Self::StartupReattach => ("QUERYMT_REMOTE_CONNECT_STARTUP_BUDGET_MS", 10_000),
            Self::Delegation => ("QUERYMT_REMOTE_CONNECT_DELEGATION_BUDGET_MS", 10_000),
            Self::ExtensionAttach => ("QUERYMT_REMOTE_CONNECT_ATTACH_BUDGET_MS", 15_000),
        };
        let timeout_ms = std::env::var(env_var)
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(default_ms);
        Duration::from_millis(timeout_ms)
    }
}

/// The DHT lookup stage may use `1 / DHT_LOOKUP_BUDGET_DIVISOR` of the connect
/// budget; the rest is kept for the node-manager resume and the attach.
const DHT_LOOKUP_BUDGET_DIVISOR: u32 = 3;

#[cfg(test)]
tokio::task_local! {
    /// Makes the directory lookup of the test task that scopes it never
    /// complete. The flag records that the lookup was reached.
    static STALL_DIRECTORY_LOOKUP: Arc<std::sync::atomic::AtomicBool>;
    /// Makes every history sync of a load in the test task that scopes it
    /// fail as if the owner's connection closed. Counts the attempts.
    static FAIL_HISTORY_SYNC: Arc<std::sync::atomic::AtomicUsize>;
}

/// Whether an already-installed attachment may satisfy a connect request.
//
// `ReplaceCurrent`/`ReplaceIfMatches` are used by Phase 6 recovery callers and
// this module's own tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(dead_code, reason = "unused in some build configs")]
pub(crate) enum RemoteReplacePolicy {
    /// Reuse the installed attachment, if any, without a network round trip.
    ReuseIfPresent,
    /// Tear down whatever is currently installed and re-attach.
    ReplaceCurrent,
    /// Invalidate only if the installed attachment is exactly `generation`
    /// (relay actor id); a newer generation satisfies the request.
    ReplaceIfMatches(u64),
}

pub(crate) use querymt_agent_kernel::extension::{
    ConnectedRemoteSession, RemoteConnectOutcome, RemoteSessionConnectError,
};

/// Whether this failure should extend the per-session retry cooldown.
pub(crate) fn counts_toward_cooldown(error: &RemoteSessionConnectError) -> bool {
    matches!(
        error,
        RemoteSessionConnectError::NodeUnavailable { .. }
            | RemoteSessionConnectError::RecoveryFailed { .. }
            | RemoteSessionConnectError::TimedOut { .. }
            | RemoteSessionConnectError::HealthCheckFailed { .. }
    )
}

// ── Full options form ───────────────────────────────────────────────────

/// Extended options for callers that already hold resolved pieces of remote
/// state (extension attach) or generation knowledge (operation recovery).
pub(crate) struct RemoteConnectOptions<'a> {
    pub(crate) node_hint: Option<&'a str>,
    pub(crate) peer_label: Option<&'a str>,
    pub(crate) preferred_scope: Option<crate::scope::MeshScopeId>,
    pub(crate) reason: RemoteConnectReason,
    pub(crate) replace: RemoteReplacePolicy,
    /// Pre-resolved handoff from a create/resume response. Skips DHT lookup
    /// and node-manager resume entirely.
    pub(crate) handoff: Option<crate::node_manager::SessionHandoff>,
    /// The caller will load a recent window: a fresh attachment fetches the
    /// recent tail first and fills older history afterwards.
    pub(crate) windowed: bool,
    /// Recorded on the bookmark when the attach is confirmed. `Delegation`
    /// marks a session a delegation opened.
    pub(crate) fork_origin: Option<querymt_agent_kernel::session::domain::ForkOrigin>,
}

// ── Per-session failure cooldown ────────────────────────────────────────

const CONNECT_COOLDOWN_BASE_MS: u64 = 2_000;
const CONNECT_COOLDOWN_MAX_MS: u64 = 60_000;
/// An explicit user-driven reconnect waits at most this long after a failure.
const EXPLICIT_RECONNECT_COOLDOWN_MAX_MS: u64 = 2_000;

/// Failure state for one session: when it last failed and how long to back off.
#[derive(Debug, Clone, Copy)]
pub(crate) struct ConnectCooldown {
    failures: u32,
    failed_at: Instant,
    wait: Duration,
    owner_unreachable: bool,
}

/// Per-session retry cooldowns, independent of the single-flight gates.
pub(crate) type RemoteConnectCooldownMap =
    Arc<parking_lot::Mutex<HashMap<String, ConnectCooldown>>>;

/// Exponential backoff (2s, 4s, ... capped at 60s) with up to 20% jitter.
fn connect_cooldown_wait(failures: u32) -> Duration {
    let exponent = failures.saturating_sub(1).min(5);
    let base = CONNECT_COOLDOWN_BASE_MS
        .saturating_mul(1u64 << exponent)
        .min(CONNECT_COOLDOWN_MAX_MS);
    let nanos = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.subsec_nanos() as u64)
        .unwrap_or(0);
    let jitter = nanos % (base / 5 + 1);
    Duration::from_millis((base + jitter).min(CONNECT_COOLDOWN_MAX_MS))
}

// ── Per-session single-flight gate ──────────────────────────────────────

/// Per-session recovery gates. Keeps at most one connect/recovery attempt in
/// flight per session; unrelated sessions proceed concurrently. Distinct from
/// the registry mutex: the gate is held across network work, the registry
/// mutex never is (beyond the pre-existing registry internals — Phase 4).
pub(crate) type RemoteConnectGateMap =
    Arc<parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Mutex<()>>>>>;

/// RAII holder for one acquisition of a per-session recovery gate.
/// References and the map entry are retired under the same lock so a woken
/// follower cannot race a still-dropping holder or a newly arriving waiter.
pub(crate) struct RemoteConnectGate {
    session_id: String,
    lock: Option<Arc<tokio::sync::Mutex<()>>>,
    map: RemoteConnectGateMap,
    guard: Option<tokio::sync::OwnedMutexGuard<()>>,
}

impl RemoteConnectGate {
    /// Wait for and hold the gate of `session_id` (any key: mesh joins use
    /// the mesh ID) in `map`.
    pub(crate) async fn acquire(map: &RemoteConnectGateMap, session_id: &str) -> Self {
        let lock = {
            let mut guard = map.lock();
            guard
                .entry(session_id.to_string())
                .or_insert_with(|| Arc::new(tokio::sync::Mutex::new(())))
                .clone()
        };
        let owned_guard = lock.clone().lock_owned().await;
        Self {
            session_id: session_id.to_string(),
            lock: Some(lock),
            map: map.clone(),
            guard: Some(owned_guard),
        }
    }
}

pub(crate) trait RemoteConnectInternalExt {
    /// Hold `session_id`'s remote connection gate: no connect, reconnect or
    /// attachment install of the session runs until the gate drops. A
    /// permanent delete holds it (after the materialization guard) through
    /// the delete and the attachment cleanup.
    async fn lock_remote_connect(&self, session_id: &str) -> RemoteConnectGate;
}

impl RemoteConnectInternalExt for AgentRuntime {
    async fn lock_remote_connect(&self, session_id: &str) -> RemoteConnectGate {
        RemoteConnectGate::acquire(&self.remote_state().connect_gates, session_id).await
    }
}

impl Drop for RemoteConnectGate {
    fn drop(&mut self) {
        let mut map = self.map.lock();
        // Release all of this holder's references while the map is locked.
        // A woken follower cannot retire the entry before these refs disappear.
        drop(self.guard.take());
        drop(self.lock.take());
        if map
            .get(&self.session_id)
            .is_some_and(|entry| Arc::strong_count(entry) == 1)
        {
            map.remove(&self.session_id);
        }
    }
}

/// What one connect attempt owes once it has a result: the span fields, the
/// cooldown bookkeeping and, last, the release of the session's gate.
///
/// The attempt owns it until the attachment is committed. The commit then
/// runs in a detached task (see [`AgentRuntime::commit_remote_attachment`])
/// and takes the scope along, so a caller that is cancelled meanwhile neither
/// frees the gate for a racing connect before the install is done nor loses
/// the outcome.
pub(crate) struct ConnectScope {
    session_id: String,
    started: Instant,
    span: tracing::Span,
    cooldowns: RemoteConnectCooldownMap,
    gate: RemoteConnectGate,
}

impl ConnectScope {
    /// Record the outcome before the gate is released; otherwise the next
    /// failed attempt can race ahead of its predecessor's cooldown.
    fn finish(self, result: &Result<ConnectedRemoteSession, RemoteSessionConnectError>) {
        self.span
            .record("elapsed_ms", self.started.elapsed().as_millis() as u64);
        record_connect_outcome(&self.cooldowns, &self.session_id, result);
        match result {
            Ok(connected) => {
                self.span.record("outcome", connected.outcome.as_str());
                self.span.record("attachment_id", connected.attachment_id);
            }
            Err(err) => {
                self.span.record("error", err.code());
            }
        }
        drop(self.gate);
    }
}

/// Success clears the cooldown; transport-level failures extend it.
fn record_connect_outcome(
    cooldowns: &RemoteConnectCooldownMap,
    session_id: &str,
    result: &Result<ConnectedRemoteSession, RemoteSessionConnectError>,
) {
    let mut cooldowns = cooldowns.lock();
    match result {
        Ok(connected) if connected.outcome != RemoteConnectOutcome::Reused => {
            cooldowns.remove(session_id);
        }
        Err(error) if counts_toward_cooldown(error) => {
            let failures = cooldowns
                .get(session_id)
                .map_or(1, |state| state.failures.saturating_add(1));
            cooldowns.insert(
                session_id.to_string(),
                ConnectCooldown {
                    failures,
                    failed_at: Instant::now(),
                    wait: connect_cooldown_wait(failures),
                    owner_unreachable: error.owner_unreachable(),
                },
            );
        }
        _ => {}
    }
}

// ── Coordinator ─────────────────────────────────────────────────────────

pub(crate) trait RemoteConnectCoordinatorInternalExt {
    /// Plan §2 entry point: ensure a connected attachment exists for a remote
    /// session, recovering it when necessary, with the reason's default
    /// replacement policy (operation recovery, resume, history sync and
    /// startup reattach).
    async fn ensure_remote_session_connected(
        &self,
        session_id: &str,
        node_hint: Option<&str>,
        reason: RemoteConnectReason,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;
    /// Replace an attachment that failed at the transport level.
    ///
    /// Removes generation `attachment_id` (if it is still the installed one)
    /// and connects again with [`RemoteReplacePolicy::ReplaceIfMatches`], so
    /// a newer generation installed meanwhile by another caller is reused
    /// instead of being torn down. Callers decide whether to repeat their
    /// request on the returned attachment.
    async fn replace_failed_remote_attachment(
        &self,
        session_id: &str,
        attachment_id: u64,
        node_hint: Option<&str>,
        windowed: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;
    /// Full coordinator entry point for callers with extra context
    /// (handoff from resume/create, explicit replacement policy).
    ///
    /// Every caller reaches the recovery stages through this one boxed
    /// future, so their own frames hold a pointer instead of the whole
    /// (large, in unoptimized builds) recovery state.
    fn connect_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        options: RemoteConnectOptions<'a>,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<ConnectedRemoteSession, RemoteSessionConnectError>,
    >;
    /// [`Self::connect_remote_session`] that also stops at `deadline`: the
    /// wait for the connect gate and the recovery share it with the reason's
    /// own budget, whichever ends first.
    fn connect_remote_session_until<'a>(
        &'a self,
        session_id: &'a str,
        options: RemoteConnectOptions<'a>,
        deadline: Option<tokio::time::Instant>,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<ConnectedRemoteSession, RemoteSessionConnectError>,
    >;
    async fn connect_remote_session_unboxed(
        &self,
        session_id: &str,
        options: RemoteConnectOptions<'_>,
        cap: Option<tokio::time::Instant>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;
    /// Reject a connect attempt while the session is inside its failure
    /// cooldown. Explicit user reconnects only wait a short, capped time.
    fn check_connect_cooldown(
        &self,
        session_id: &str,
        reason: RemoteConnectReason,
    ) -> Result<(), RemoteSessionConnectError>;
    /// The session's cooldown entry and the time left of it for a connect
    /// with `reason`; `None` when the session is not cooling down. The lock
    /// is released before returning, so callers never hold it across an
    /// `.await`.
    fn connect_cooldown_remaining(
        &self,
        session_id: &str,
        reason: RemoteConnectReason,
    ) -> Option<(ConnectCooldown, Duration)>;
    /// How long a load of `session_id` is refused connects for, after a
    /// failed connect: the time the session's cooldown has left.
    fn load_retry_after(&self, session_id: &str) -> Option<Duration>;
    /// The recovery behind the gate. `scope` is taken (and finished by the
    /// commit task) when an attachment is committed; otherwise the caller
    /// finishes it with this result.
    async fn connect_remote_session_gated(
        &self,
        session_id: &str,
        options: RemoteConnectOptions<'_>,
        cap: Option<tokio::time::Instant>,
        scope: &mut Option<ConnectScope>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;
    /// Whether a reusable attachment may be kept. An attachment whose
    /// connection to the owner was lost is first checked with the owner: it
    /// stays if the owner still serves the session and still delivers events to
    /// this attachment, and is replaced if the owner answers "not running" (it
    /// restarted, or the id belongs to another actor) or "not subscribed". Any
    /// other failure leaves the attachment marked and is returned. The check is
    /// network work, so it respects the session's connect cooldown.
    async fn verify_reused_attachment(
        &self,
        session_id: &str,
        session_ref: &Arc<dyn SessionEndpoint>,
        snapshot: &crate::attachments::RemoteAttachmentSnapshot,
        reason: RemoteConnectReason,
        deadline: tokio::time::Instant,
    ) -> Result<bool, RemoteSessionConnectError>;
    /// Recovery stages: handoff short-circuit → scoped DHT lookup →
    /// node-manager resume. Each candidate attach is health-verified; a failed
    /// DHT candidate falls through to resume rather than failing the connect.
    async fn recover_remote_attachment(
        &self,
        session_id: &str,
        options: RemoteConnectOptions<'_>,
        mesh: crate::MeshHandle,
        node_id: String,
        bookmark: Option<RemoteSessionBookmark>,
        prepared_slot: &PreparedCandidateSlot,
    ) -> Result<VerifiedRemoteAttachment, RemoteSessionConnectError>;
    /// Install an attachment via the registry and verify the control path
    /// with a bounded health check. On health failure the candidate is torn
    /// down (bookmark preserved) and a typed error returned, so a
    /// half-connected attachment is never reported as connected.
    async fn attach_and_verify_remote(
        &self,
        session_id: &str,
        located: LocatedRemoteActor,
        bookmark: &RemoteSessionBookmark,
        prepared_slot: &PreparedCandidateSlot,
        windowed: bool,
    ) -> Result<VerifiedRemoteAttachment, RemoteSessionConnectError>;
    /// Install a verified candidate and start its backfill.
    ///
    /// Runs after the connect budget: once the candidate is verified and its
    /// bookmark saved, the install, the release of the replaced generation and
    /// the backfill start always complete, so a slow cleanup can neither leave
    /// an installed attachment reported as timed out nor skip its backfill.
    ///
    /// The commit runs in its own task. The connect budget does not cover it,
    /// but a caller's own deadline (the history authorization, a request
    /// timeout) does cancel the caller's future; without the task, that could
    /// drop the candidate while it waits for the registry lock, leaving only
    /// the synchronous `Drop` cleanup (the owner's subscription and the relay
    /// link would stay behind), or drop the replaced generation's cleanup
    /// half-way. Dropping the caller's future detaches the task instead.
    async fn commit_remote_attachment(
        &self,
        session_id: &str,
        verified: VerifiedRemoteAttachment,
        scope: Option<ConnectScope>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;
    /// The body of [`Self::commit_remote_attachment`]; needs only the registry,
    /// so it can run detached from the handle.
    async fn commit_verified_attachment(
        registry: std::sync::Arc<
            tokio::sync::Mutex<querymt_agent_kernel::agent::session_registry::SessionRegistry>,
        >,
        remote: std::sync::Arc<crate::attachments::RemoteState>,
        session_id: String,
        verified: VerifiedRemoteAttachment,
        scope: Option<ConnectScope>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;
    async fn install_verified_attachment(
        registry: std::sync::Arc<
            tokio::sync::Mutex<querymt_agent_kernel::agent::session_registry::SessionRegistry>,
        >,
        remote: &crate::attachments::RemoteState,
        session_id: &str,
        verified: VerifiedRemoteAttachment,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError>;
    /// Make a connected remote session's recent history local before a load
    /// reads the journal (the sync barrier).
    ///
    /// A reused attachment starts no backfill of its own, so an incremental
    /// chunk (`after = highest covered`) is requested here; a fresh attachment
    /// already has a backfill registered, which this waits on. Older history
    /// keeps filling in the background.
    async fn sync_remote_for_load(
        &self,
        session_id: &str,
        connected: &ConnectedRemoteSession,
        windowed: bool,
    ) -> Result<(), querymt_agent_kernel::error::AgentError>;
    async fn authorize_remote_history(
        state: &querymt_agent_kernel::session::remote_sync::RemoteSyncState,
        session_ref: &std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>,
    ) -> Result<(), querymt_agent_kernel::error::AgentError>;
    /// Build candidate metadata without mutating durable state, from the
    /// bookmark the coordinator read under its gate. Persistence is performed
    /// only after attachment health validation, and before the attachment is
    /// reported connected (plan §6). Existing `created_at` is preserved by
    /// `merge_confirmed`; a first write uses the resume-reported creation
    /// time when available.
    fn build_connect_bookmark(
        session_id: &str,
        existing: Option<&RemoteSessionBookmark>,
        update: RemoteSessionBookmarkUpdate,
        fallback_created_at: Option<i64>,
    ) -> RemoteSessionBookmark;
    fn remote_actor_matches_node(
        actor: &kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
        node_id: &str,
    ) -> bool;
    /// Scoped DHT lookup for a session actor across all active scopes.
    /// With `expected_node`, an actor of another node is skipped; without it
    /// (discovery), an actor of this node is, and the lookup does not retry.
    async fn lookup_remote_session_actor(
        mesh: &crate::MeshHandle,
        session_id: &str,
        expected_node: Option<&str>,
    ) -> Result<
        Option<(
            kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
            crate::scope::MeshScopeId,
        )>,
        String,
    >;
    /// Whether a remote connect/recovery attempt is currently in flight for
    /// the session (a held or queued single-flight gate entry).
    fn remote_connect_in_flight(&self, session_id: &str) -> bool;
    /// Display label of a mesh node for a first-time attach: the cached node
    /// info when present, otherwise a mesh listing bounded by
    /// [`REMOTE_NODE_LABEL_BUDGET`]; the node id when neither answers.
    async fn remote_node_label(&self, node_id: &str) -> String;
    /// Bounded health-check timeout for candidate attachments.
    fn remote_connect_health_timeout() -> Duration;
}

impl RemoteConnectCoordinatorInternalExt for AgentRuntime {
    async fn ensure_remote_session_connected(
        &self,
        session_id: &str,
        node_hint: Option<&str>,
        reason: RemoteConnectReason,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        self.connect_remote_session(
            session_id,
            RemoteConnectOptions {
                node_hint,
                peer_label: None,
                preferred_scope: None,
                reason,
                replace: reason.default_replace_policy(),
                handoff: None,
                windowed: false,
                fork_origin: None,
            },
        )
        .await
    }

    async fn replace_failed_remote_attachment(
        &self,
        session_id: &str,
        attachment_id: u64,
        node_hint: Option<&str>,
        windowed: bool,
        deadline: Option<tokio::time::Instant>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        let stale = {
            let mut registry = self.registry.lock().await;
            self.remote_state().attachments().invalidate_if_current(
                &mut registry,
                session_id,
                attachment_id,
            )
        };
        if let Some(stale) = stale {
            crate::attachments::cleanup_installed_remote_attachment(stale, false).await;
        }
        self.connect_remote_session_until(
            session_id,
            RemoteConnectOptions {
                node_hint,
                peer_label: None,
                preferred_scope: None,
                reason: RemoteConnectReason::OperationRecovery,
                replace: RemoteReplacePolicy::ReplaceIfMatches(attachment_id),
                handoff: None,
                windowed,
                fork_origin: None,
            },
            deadline,
        )
        .await
    }

    fn connect_remote_session<'a>(
        &'a self,
        session_id: &'a str,
        options: RemoteConnectOptions<'a>,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<ConnectedRemoteSession, RemoteSessionConnectError>,
    > {
        self.connect_remote_session_until(session_id, options, None)
    }

    fn connect_remote_session_until<'a>(
        &'a self,
        session_id: &'a str,
        options: RemoteConnectOptions<'a>,
        deadline: Option<tokio::time::Instant>,
    ) -> futures_util::future::BoxFuture<
        'a,
        Result<ConnectedRemoteSession, RemoteSessionConnectError>,
    > {
        Box::pin(self.connect_remote_session_unboxed(session_id, options, deadline))
    }

    async fn connect_remote_session_unboxed(
        &self,
        session_id: &str,
        options: RemoteConnectOptions<'_>,
        cap: Option<tokio::time::Instant>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        let started = Instant::now();
        let span = tracing::info_span!(
            "remote.session.connect",
            session_id,
            reason = options.reason.as_str(),
            node_hint = options.node_hint.unwrap_or(""),
            outcome = tracing::field::Empty,
            attachment_id = tracing::field::Empty,
            elapsed_ms = tracing::field::Empty,
            error = tracing::field::Empty,
        );
        let gate = match cap {
            Some(cap) => tokio::time::timeout_at(
                cap,
                RemoteConnectGate::acquire(&self.remote_state().connect_gates, session_id),
            )
            .await
            .map_err(|_| RemoteSessionConnectError::TimedOut {
                budget_ms: options.reason.connect_budget().as_millis() as u64,
            })?,
            None => {
                RemoteConnectGate::acquire(&self.remote_state().connect_gates, session_id).await
            }
        };
        let mut scope = Some(ConnectScope {
            session_id: session_id.to_string(),
            started,
            span: span.clone(),
            cooldowns: self.remote_state().connect_cooldowns.clone(),
            gate,
        });
        let result = self
            .connect_remote_session_gated(session_id, options, cap, &mut scope)
            .instrument(span)
            .await;
        // Still ours unless the commit task took it over and finished it.
        if let Some(scope) = scope {
            scope.finish(&result);
        }
        result
    }

    fn check_connect_cooldown(
        &self,
        session_id: &str,
        reason: RemoteConnectReason,
    ) -> Result<(), RemoteSessionConnectError> {
        let Some((state, remaining)) = self.connect_cooldown_remaining(session_id, reason) else {
            return Ok(());
        };
        let retry_after_ms = (remaining.as_millis() as u64).max(1);
        log::debug!(
            "remote session {} connect: cooling down after {} failures (reason={}, retry in {}ms)",
            session_id,
            state.failures,
            reason.as_str(),
            retry_after_ms,
        );
        Err(RemoteSessionConnectError::CoolingDown {
            session_id: session_id.to_string(),
            retry_after_ms,
            owner_unreachable: state.owner_unreachable,
        })
    }

    fn connect_cooldown_remaining(
        &self,
        session_id: &str,
        reason: RemoteConnectReason,
    ) -> Option<(ConnectCooldown, Duration)> {
        let state = self
            .remote_state()
            .connect_cooldowns
            .lock()
            .get(session_id)
            .copied()?;
        let wait = if reason == RemoteConnectReason::ExplicitReconnect {
            state
                .wait
                .min(Duration::from_millis(EXPLICIT_RECONNECT_COOLDOWN_MAX_MS))
        } else {
            state.wait
        };
        let remaining = wait.checked_sub(state.failed_at.elapsed())?;
        (!remaining.is_zero()).then_some((state, remaining))
    }

    fn load_retry_after(&self, session_id: &str) -> Option<Duration> {
        self.connect_cooldown_remaining(session_id, RemoteConnectReason::Open)
            .map(|(_, remaining)| remaining)
    }

    async fn connect_remote_session_gated(
        &self,
        session_id: &str,
        mut options: RemoteConnectOptions<'_>,
        cap: Option<tokio::time::Instant>,
        scope: &mut Option<ConnectScope>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        use querymt_agent_kernel::session::location::{SessionLocation, resolve_session_location};
        let store = self.config.provider.history_store();
        let bookmark = match resolve_session_location(store.as_ref(), session_id)
            .await
            .map_err(|e| RemoteSessionConnectError::BookmarkLookupFailed {
                session_id: session_id.to_string(),
                message: e.to_string(),
            })? {
            SessionLocation::Local | SessionLocation::Conflict { .. } => {
                return Err(RemoteSessionConnectError::LocationConflict {
                    session_id: session_id.to_string(),
                    message: "a local session row exists under this remote session id".to_string(),
                });
            }
            SessionLocation::Remote { bookmark } => Some(bookmark),
            SessionLocation::NotFound => None,
        };
        if let (Some(bookmark), Some(hint)) = (&bookmark, options.node_hint)
            && bookmark.node_id != hint
        {
            return Err(RemoteSessionConnectError::LocationConflict {
                session_id: session_id.to_string(),
                message: "node hint disagrees with the durable remote owner".to_string(),
            });
        }
        let node_id = bookmark
            .as_ref()
            .map(|b| b.node_id.clone())
            .or_else(|| options.node_hint.map(str::to_string))
            .ok_or_else(|| RemoteSessionConnectError::BookmarkMissing {
                session_id: session_id.to_string(),
            })?;
        // A persisted remote identity makes an extension attach a repair
        // reconnect (plan §12): reinstall instead of reusing a possibly
        // broken attachment.
        if options.reason == RemoteConnectReason::ExtensionAttach && bookmark.is_some() {
            options.reason = RemoteConnectReason::ExplicitReconnect;
            options.replace = RemoteReplacePolicy::ReplaceCurrent;
            tracing::Span::current().record("reason", options.reason.as_str());
        }

        // One deadline for the whole connect: the owner check of a reused
        // attachment and the replacement it selects share the reason's budget.
        let budget = options.reason.connect_budget();
        let deadline = {
            let own = tokio::time::Instant::now() + budget;
            cap.map_or(own, |cap| cap.min(own))
        };

        // Attachment reuse/replacement decision. Replacement preparation keeps
        // this generation installed until the candidate is fully validated.
        let existing = {
            let registry = self.registry.lock().await;
            registry.get(session_id).cloned().map(|session_ref| {
                let attachment = self
                    .remote_state()
                    .attachments()
                    .snapshot(&registry, session_id);
                (session_ref, attachment)
            })
        };

        if let Some((session_ref, attachment)) = existing {
            let attachment_id = attachment.as_ref().map(|value| value.attachment_id);
            if !session_ref.is_remote() {
                // Never overwrite a local actor with a remote attachment
                // (plan invariants 1 and 3).
                log::warn!(
                    "remote session {} connect: session id resolves to a local actor; \
                     refusing remote recovery (reason={})",
                    session_id,
                    options.reason.as_str(),
                );
                return Err(RemoteSessionConnectError::LocationConflict {
                    session_id: session_id.to_string(),
                    message: "a local actor is registered under this session id".to_string(),
                });
            }

            let reuse_snapshot = match (options.replace, attachment.as_ref()) {
                (RemoteReplacePolicy::ReuseIfPresent, Some(snapshot)) => Some(snapshot),
                (RemoteReplacePolicy::ReplaceIfMatches(failed), Some(snapshot))
                    if snapshot.attachment_id != failed =>
                {
                    // Stale failure: a newer generation is already installed
                    // (plan §18: "stale invalidation ignored").
                    log::info!(
                        "remote session {} connect: stale invalidation ignored — current \
                         attachment_id={} is newer than failed attachment_id={}",
                        session_id,
                        snapshot.attachment_id,
                        failed,
                    );
                    Some(snapshot)
                }
                // No complete attachment snapshot: fall through to the
                // replacement path instead of unwrapping.
                _ => None,
            };

            if let Some(snapshot) = reuse_snapshot
                && bookmark.is_some()
                && session_ref.remote_node_id() == Some(node_id.as_str())
                && self
                    .verify_reused_attachment(
                        session_id,
                        &session_ref,
                        snapshot,
                        options.reason,
                        deadline,
                    )
                    .await?
            {
                let id = snapshot.attachment_id;
                log::info!(
                    "remote session {} connect: existing attachment reused \
                     (attachment_id={}, remote_actor_id={}, node_id={}, peer_label={}, scope={:?}, reason={})",
                    session_id,
                    id,
                    snapshot.remote_actor_id,
                    snapshot.node_id.as_deref().unwrap_or(""),
                    snapshot.peer_label,
                    snapshot.matched_scope,
                    options.reason.as_str(),
                );
                debug_assert_eq!(snapshot.session_ref.is_remote(), session_ref.is_remote());
                return Ok(ConnectedRemoteSession {
                    session_ref,
                    attachment_id: id,
                    bookmark,
                    outcome: RemoteConnectOutcome::Reused,
                });
            }

            log::info!(
                "remote session {} connect: preparing replacement while keeping current attachment \
                 (attachment_id={:?}, reason={})",
                session_id,
                attachment_id,
                options.reason.as_str(),
            );
        }

        let mesh = self
            .mesh()
            .ok_or_else(|| RemoteSessionConnectError::MeshUnavailable {
                node_id: node_id.clone(),
            })?;

        self.ensure_attachment_watch_task(&mesh);

        // Network work starts here: refuse if this session failed recently.
        self.check_connect_cooldown(session_id, options.reason)?;

        // ── Bounded recovery, within what the owner check left of the budget.
        let prepared_slot: PreparedCandidateSlot = std::sync::Arc::new(std::sync::Mutex::new(None));
        let state = self.config.event_sink.remote_sync(session_id, &node_id);
        let recovery = tokio::time::timeout_at(
            deadline,
            self.recover_remote_attachment(
                session_id,
                options,
                mesh,
                node_id,
                bookmark,
                &prepared_slot,
            ),
        )
        .await;

        match recovery {
            Ok(Err(RemoteSessionConnectError::AccessDenied)) => {
                state.note_history_denial();
                Err(RemoteSessionConnectError::AccessDenied)
            }
            Ok(Err(error)) => Err(error),
            Ok(Ok(verified)) => {
                self.commit_remote_attachment(session_id, verified, scope.take())
                    .await
            }
            Err(_) => {
                // The budget cancelled the recovery future. Any candidate it
                // had already prepared is parked in the slot: abort it
                // explicitly so cancellation still unsubscribes the remote
                // forwarder and unlinks the relay (plain Drop only kills the
                // relay and deregisters its DHT names). The old generation
                // stays installed.
                let parked = prepared_slot
                    .lock()
                    .expect("prepared candidate slot poisoned")
                    .take();
                if let Some(prepared) = parked {
                    crate::attachments::abort_prepared_remote_attachment(prepared).await;
                }
                Err(RemoteSessionConnectError::TimedOut {
                    budget_ms: budget.as_millis() as u64,
                })
            }
        }
    }

    async fn verify_reused_attachment(
        &self,
        session_id: &str,
        session_ref: &Arc<dyn SessionEndpoint>,
        snapshot: &crate::attachments::RemoteAttachmentSnapshot,
        reason: RemoteConnectReason,
        deadline: tokio::time::Instant,
    ) -> Result<bool, RemoteSessionConnectError> {
        use querymt_remote::RemoteTransportFailureKind;
        if !snapshot.unverified {
            return Ok(true);
        }
        self.check_connect_cooldown(session_id, reason)?;
        let attachment_id = snapshot.attachment_id;
        let span = tracing::info_span!(
            "remote.session.attach.verify",
            session_id,
            attachment_id,
            result = tracing::field::Empty,
        );
        async {
            let status = tokio::time::timeout_at(
                deadline,
                snapshot
                    .remote
                    .verify_attachment(attachment_id, snapshot.relay_dht_name.clone()),
            )
            .await;
            let span = tracing::Span::current();
            let Ok(status) = status else {
                span.record("result", "timed_out");
                return Err(RemoteSessionConnectError::TimedOut {
                    budget_ms: reason.connect_budget().as_millis() as u64,
                });
            };
            match status {
                Ok(status) if status.subscribed => {
                    span.record("result", "kept");
                    // A connection loss recorded while the owner answered
                    // keeps the mark: the next use verifies again.
                    self.remote_state().attachments().mark_verified(
                        session_id,
                        attachment_id,
                        snapshot.outages,
                    );
                    Ok(true)
                }
                Ok(_) => {
                    span.record("result", "delivery_ended");
                    log::info!(
                        "remote session {session_id} connect: owner ended event delivery to \
                         attachment_id={attachment_id}; replacing it"
                    );
                    Ok(false)
                }
                Err(AgentError::MeshAccessDenied) => {
                    span.record("result", "access_denied");
                    // Recorded as the recovery path records its denials.
                    if let Some(node) = session_ref.remote_node_id() {
                        self.config
                            .event_sink
                            .remote_sync(session_id, node)
                            .note_history_denial();
                    }
                    Err(RemoteSessionConnectError::AccessDenied)
                }
                Err(AgentError::RemoteNodeUpgradeRequired { node }) => {
                    span.record("result", "upgrade_required");
                    Err(RemoteSessionConnectError::RemoteNodeUpgradeRequired { node })
                }
                Err(error) => match error.transport_failure() {
                    Some(failure)
                        if failure.kind == RemoteTransportFailureKind::ActorUnavailable =>
                    {
                        span.record("result", "actor_not_running");
                        log::info!(
                            "remote session {session_id} connect: owner no longer runs the actor \
                             of attachment_id={attachment_id}; replacing it"
                        );
                        Ok(false)
                    }
                    failure => {
                        span.record("result", "failed");
                        Err(RemoteSessionConnectError::HealthCheckFailed {
                            session_id: session_id.to_string(),
                            transport: failure.cloned(),
                            message: error.to_string(),
                        })
                    }
                },
            }
        }
        .instrument(span)
        .await
    }

    #[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
    async fn recover_remote_attachment(
        &self,
        session_id: &str,
        options: RemoteConnectOptions<'_>,
        mesh: crate::MeshHandle,
        node_id: String,
        bookmark: Option<RemoteSessionBookmark>,
        prepared_slot: &PreparedCandidateSlot,
    ) -> Result<VerifiedRemoteAttachment, RemoteSessionConnectError> {
        let peer_label = match bookmark
            .as_ref()
            .map(|b| b.peer_label.clone())
            .or_else(|| options.peer_label.map(str::to_owned))
        {
            Some(label) => label,
            // First-time attach without a label: look it up, bounded, since
            // the label is cosmetic and must not spend the connect budget.
            None => self.remote_node_label(&node_id).await,
        };

        // Pre-resolved handoff (extension attach from create/resume response).
        if let Some(handoff) = options.handoff {
            let remote_ref = self
                .resolve_handoff(session_id, &node_id, handoff)
                .await
                .map_err(|e| {
                    if e.code == agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND {
                        RemoteSessionConnectError::SessionNotFoundOnHost {
                            session_id: session_id.to_string(),
                            node_id: node_id.clone(),
                            message: format!("handoff resolution failed: {}", e.message),
                        }
                    } else {
                        RemoteSessionConnectError::RecoveryFailed {
                            transport: None,
                            message: format!("handoff resolution failed: {}", e.message),
                        }
                    }
                })?;
            let merged = Self::build_connect_bookmark(
                session_id,
                bookmark.as_ref(),
                RemoteSessionBookmarkUpdate {
                    node_id: Some(node_id.clone()),
                    peer_label: Some(peer_label.clone()),
                    fork_origin: options.fork_origin.clone(),
                    ..Default::default()
                },
                None,
            );
            return self
                .attach_and_verify_remote(
                    session_id,
                    LocatedRemoteActor {
                        remote_ref,
                        preferred_scope: options.preferred_scope,
                        outcome: RemoteConnectOutcome::Resumed,
                    },
                    &merged,
                    prepared_slot,
                    options.windowed,
                )
                .await;
        }

        // A first attach keeps what the owner's listing reported, so the
        // bookmark still shows (and cwd-filters) the session while the owner
        // is unreachable. Owner-confirmed metadata and an existing bookmark win.
        let (listed_cwd, listed_title) = bookmark
            .is_none()
            .then(|| self.remote_state().listed_session_owners.get(session_id))
            .flatten()
            .filter(|listed| listed.node_id == node_id)
            .map_or((None, None), |listed| (listed.cwd, listed.title));

        // Stage 1: scoped DHT lookup.
        let lookup_span = tracing::info_span!(
            "remote.session.lookup",
            session_id,
            node_id = node_id.as_str(),
        );
        // A lookup error only means this stage found nothing; resume follows.
        // The lookup gets a share of the budget, not all of it: a slow DHT
        // must not leave the resume stage (which asks the owner directly and
        // answers in tens of milliseconds) without time.
        let lookup_budget = options.reason.connect_budget() / DHT_LOOKUP_BUDGET_DIVISOR;
        let dht_hit = match tokio::time::timeout(
            lookup_budget,
            Self::lookup_remote_session_actor(&mesh, session_id, Some(&node_id))
                .instrument(lookup_span),
        )
        .await
        {
            Ok(found) => found.ok().flatten(),
            Err(_) => {
                tracing::info!(
                    session_id,
                    lookup_budget_ms = u64::try_from(lookup_budget.as_millis()).unwrap_or(u64::MAX),
                    "dht lookup budget exhausted; resuming through the node manager"
                );
                None
            }
        };

        if let Some((remote_ref, matched_scope)) = dht_hit {
            let merged = Self::build_connect_bookmark(
                session_id,
                bookmark.as_ref(),
                RemoteSessionBookmarkUpdate {
                    node_id: Some(node_id.clone()),
                    peer_label: Some(peer_label.clone()),
                    cwd: listed_cwd.clone(),
                    title: listed_title.clone(),
                    fork_origin: options.fork_origin.clone(),
                },
                None,
            );
            match self
                .attach_and_verify_remote(
                    session_id,
                    LocatedRemoteActor {
                        remote_ref,
                        preferred_scope: Some(matched_scope),
                        outcome: RemoteConnectOutcome::Reattached,
                    },
                    &merged,
                    prepared_slot,
                    options.windowed,
                )
                .await
            {
                Ok(verified) => return Ok(verified),
                Err(RemoteSessionConnectError::AccessDenied) => {
                    return Err(RemoteSessionConnectError::AccessDenied);
                }
                Err(err) => {
                    log::warn!(
                        "remote session {} connect: DHT-published actor failed validation ({}); \
                         falling back to node-manager resume",
                        session_id,
                        err,
                    );
                }
            }
        }

        // Stage 2: node-manager resume.
        let resume_span = tracing::info_span!(
            "remote.session.resume",
            session_id,
            node_id = node_id.as_str(),
        );
        let resumed = async {
            let node_manager = self.find_node_manager(&node_id).await.map_err(|e| {
                RemoteSessionConnectError::NodeUnavailable {
                    node_id: node_id.clone(),
                    transport: None,
                    message: e.message,
                }
            })?;
            self.resume_remote_session(&node_manager, session_id.to_string())
                .await
                .map_err(|e| {
                    // The host explicitly reports the session is absent (plain
                    // `SessionNotFound` from resume, or `RemoteSessionNotFound`
                    // from lookup paths): structural answer, not a transient
                    // recovery failure. Both map to ACP -32002 like the pre-
                    // coordinator pass-through did.
                    if matches!(e, AgentError::MeshAccessDenied) {
                        RemoteSessionConnectError::AccessDenied
                    } else if matches!(
                        e,
                        AgentError::SessionNotFound { .. }
                            | AgentError::RemoteSessionNotFound { .. }
                    ) {
                        RemoteSessionConnectError::SessionNotFoundOnHost {
                            session_id: session_id.to_string(),
                            node_id: node_id.clone(),
                            message: e.to_string(),
                        }
                    } else {
                        let transport = e.transport_failure().cloned();
                        RemoteSessionConnectError::RecoveryFailed {
                            transport,
                            message: e.to_string(),
                        }
                    }
                })
        }
        .instrument(resume_span)
        .await?;

        log::info!(
            "remote session {} connect: node-manager resume returned handoff on node {} \
             (fresh cwd={}, fresh title={})",
            session_id,
            node_id,
            resumed.cwd.is_some(),
            resumed.title.is_some(),
        );

        let remote_ref = self
            .resolve_handoff(session_id, &node_id, resumed.handoff)
            .await
            .map_err(|e| {
                if e.code == agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND {
                    RemoteSessionConnectError::SessionNotFoundOnHost {
                        session_id: session_id.to_string(),
                        node_id: node_id.clone(),
                        message: format!("handoff resolution failed after resume: {}", e.message),
                    }
                } else {
                    RemoteSessionConnectError::RecoveryFailed {
                        transport: None,
                        message: format!("handoff resolution failed after resume: {}", e.message),
                    }
                }
            })?;

        let merged = Self::build_connect_bookmark(
            session_id,
            bookmark.as_ref(),
            RemoteSessionBookmarkUpdate {
                node_id: Some(node_id.clone()),
                peer_label: Some(peer_label.clone()),
                cwd: resumed.cwd.or(listed_cwd),
                title: resumed.title.or(listed_title),
                fork_origin: options.fork_origin.clone(),
            },
            Some(resumed.created_at),
        );
        self.attach_and_verify_remote(
            session_id,
            LocatedRemoteActor {
                remote_ref,
                preferred_scope: None,
                outcome: RemoteConnectOutcome::Resumed,
            },
            &merged,
            prepared_slot,
            options.windowed,
        )
        .await
    }

    async fn attach_and_verify_remote(
        &self,
        session_id: &str,
        located: LocatedRemoteActor,
        bookmark: &RemoteSessionBookmark,
        prepared_slot: &PreparedCandidateSlot,
        windowed: bool,
    ) -> Result<VerifiedRemoteAttachment, RemoteSessionConnectError> {
        let LocatedRemoteActor {
            remote_ref,
            preferred_scope,
            outcome,
        } = located;
        if !Self::remote_actor_matches_node(&remote_ref, &bookmark.node_id) {
            return Err(RemoteSessionConnectError::LocationConflict {
                session_id: session_id.to_string(),
                message: "remote actor peer disagrees with the durable owner".to_string(),
            });
        }
        let (context, expected_attachment_id, outage_epoch) = {
            let registry = self.registry.lock().await;
            let state = self.remote_state();
            // The context takes the attachments' lock itself, so it is read
            // before this call holds it.
            let context = state.prepare_context(&registry);
            let attachments = state.attachments();
            (
                context,
                attachments.attachment_id(session_id),
                attachments.outage_epoch(),
            )
        };
        let backfill_sink = context.event_sink.clone();
        // Read before the subscription starts: live events arriving after it
        // must not move the cursor past history the backfill still needs.
        let sync_cursor = backfill_sink
            .journal()
            .remote_sync_cursor(session_id, &bookmark.node_id)
            .await
            .map_err(|error| RemoteSessionConnectError::RecoveryFailed {
                transport: None,
                message: error.to_string(),
            })?;
        let prepare_span = tracing::info_span!(
            "remote.session.attach.prepare",
            session_id,
            node_id = bookmark.node_id.as_str(),
            previous_attachment_id = ?expected_attachment_id,
        );
        let mut prepared = crate::attachments::prepare_remote_attachment(
            context,
            session_id.to_string(),
            remote_ref,
            bookmark.peer_label.clone(),
            self.mesh(),
            preferred_scope,
            Some(bookmark.node_id.clone()),
        )
        .instrument(prepare_span)
        .await
        .map_err(|error| match error {
            AgentError::MeshAccessDenied => RemoteSessionConnectError::AccessDenied,
            AgentError::RemoteNodeUpgradeRequired { node } => {
                RemoteSessionConnectError::RemoteNodeUpgradeRequired { node }
            }
            error => RemoteSessionConnectError::HealthCheckFailed {
                session_id: session_id.to_string(),
                transport: None,
                message: error.to_string(),
            },
        })?;
        // A connection loss recorded from here on may have ended this
        // candidate's connection after its health check.
        prepared.observe_outages(outage_epoch);
        let session_ref = prepared.session_ref().clone();
        let attachment_id = prepared.attachment_id();

        // Park the candidate while the health check and the bookmark save are
        // awaited: if the connect budget cancels this future meanwhile, the
        // coordinator finds the candidate in the slot and runs the full async
        // teardown (remote unsubscribe + unlink) instead of the Drop-only
        // partial cleanup.
        {
            let mut parked = prepared_slot
                .lock()
                .expect("prepared candidate slot poisoned");
            debug_assert!(parked.is_none(), "prepared candidate slot must be empty");
            *parked = Some(prepared);
        }

        let health_timeout = Self::remote_connect_health_timeout();
        let state = backfill_sink.remote_sync(session_id, &bookmark.node_id);
        let health = tokio::time::timeout(
            health_timeout,
            Self::authorize_remote_history(&state, &session_ref),
        )
        .await;
        let saved = if matches!(health, Ok(Ok(_))) {
            self.config
                .provider
                .history_store()
                .save_remote_session_bookmark(bookmark)
                .await
        } else {
            Ok(())
        };
        // No await from here on: once the candidate leaves the slot it is
        // returned (or aborted) without another cancellation point.
        let prepared = prepared_slot
            .lock()
            .expect("prepared candidate slot poisoned")
            .take()
            .expect("prepared candidate parked before health check");
        let failure = match health {
            Ok(Ok(())) => match saved {
                Ok(()) => None,
                Err(error) => Some(RemoteSessionConnectError::BookmarkSaveFailed {
                    session_id: session_id.to_string(),
                    message: error.to_string(),
                }),
            },
            Ok(Err(AgentError::MeshAccessDenied)) => Some(RemoteSessionConnectError::AccessDenied),
            Ok(Err(AgentError::RemoteNodeUpgradeRequired { node })) => {
                Some(RemoteSessionConnectError::RemoteNodeUpgradeRequired { node })
            }
            Ok(Err(error)) => {
                log::warn!(
                    "remote session {} connect: candidate attachment_id={} failed health check: {}",
                    session_id,
                    attachment_id,
                    error,
                );
                Some(RemoteSessionConnectError::HealthCheckFailed {
                    session_id: session_id.to_string(),
                    transport: error.transport_failure().cloned(),
                    message: error.to_string(),
                })
            }
            Err(_) => {
                log::warn!(
                    "remote session {} connect: candidate attachment_id={} health check timed out after {}ms",
                    session_id,
                    attachment_id,
                    health_timeout.as_millis(),
                );
                Some(RemoteSessionConnectError::HealthCheckFailed {
                    session_id: session_id.to_string(),
                    transport: Self::remote_health_check_timeout_error(health_timeout)
                        .transport_failure()
                        .cloned(),
                    message: format!(
                        "control health check timed out after {}ms",
                        health_timeout.as_millis()
                    ),
                })
            }
        };
        if let Some(error) = failure {
            // The candidate is out of the slot: a cancellation during this
            // teardown leaves only the Drop cleanup, as before installation.
            crate::attachments::abort_prepared_remote_attachment(prepared).await;
            return Err(error);
        }
        Ok(VerifiedRemoteAttachment {
            prepared,
            expected_attachment_id,
            outcome,
            bookmark: bookmark.clone(),
            backfill_sink,
            sync_cursor,
            windowed,
        })
    }

    async fn commit_remote_attachment(
        &self,
        session_id: &str,
        verified: VerifiedRemoteAttachment,
        scope: Option<ConnectScope>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        // The task is part of this connect, so it keeps the connect span as
        // its parent; the long-running backfill it starts opens its own.
        let task = tokio::spawn(
            Self::commit_verified_attachment(
                self.registry.clone(),
                self.remote_state().clone(),
                session_id.to_string(),
                verified,
                scope,
            )
            .in_current_span(),
        );
        task.await.unwrap_or_else(|error| {
            // The task died before finishing its scope; dropping it released
            // the gate, and the failure is reported to this caller only.
            Err(RemoteSessionConnectError::RecoveryFailed {
                transport: None,
                message: format!("attachment commit task failed: {error}"),
            })
        })
    }

    async fn commit_verified_attachment(
        registry: std::sync::Arc<
            tokio::sync::Mutex<querymt_agent_kernel::agent::session_registry::SessionRegistry>,
        >,
        remote: std::sync::Arc<crate::attachments::RemoteState>,
        session_id: String,
        verified: VerifiedRemoteAttachment,
        scope: Option<ConnectScope>,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        let result =
            Self::install_verified_attachment(registry, &remote, &session_id, verified).await;
        // Even when the caller is gone: record the outcome, then release the
        // gate, so a connect that was waiting on it sees the installed
        // generation instead of racing the commit.
        if let Some(scope) = scope {
            scope.finish(&result);
        }
        result
    }

    async fn install_verified_attachment(
        registry: std::sync::Arc<
            tokio::sync::Mutex<querymt_agent_kernel::agent::session_registry::SessionRegistry>,
        >,
        remote: &crate::attachments::RemoteState,
        session_id: &str,
        verified: VerifiedRemoteAttachment,
    ) -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        let VerifiedRemoteAttachment {
            prepared,
            expected_attachment_id,
            outcome,
            bookmark,
            backfill_sink,
            sync_cursor,
            windowed,
        } = verified;
        let session_ref = prepared.session_ref().clone();
        let attachment_id = prepared.attachment_id();
        let commit_span = tracing::info_span!(
            "remote.session.attach.commit",
            session_id,
            node_id = bookmark.node_id.as_str(),
            attachment_id,
            previous_attachment_id = ?expected_attachment_id,
        );
        let commit = async {
            let mut registry = registry.lock().await;
            // The attachment's sync state is captured with the commit, before
            // the registry lock drops: the barrier and the backfill below use
            // this same state even if a removal replaces the cached one
            // meanwhile (its writes then fail as superseded). A reattach
            // after a dismissal still gets a fresh state here.
            remote
                .attachments()
                .install(&mut registry, prepared, expected_attachment_id)
                .map(|old| {
                    (
                        old,
                        backfill_sink.remote_sync(session_id, &bookmark.node_id),
                    )
                })
        }
        .instrument(commit_span)
        .await;
        let (old, sync_state) = match commit {
            Ok(committed) => committed,
            Err(boxed) => {
                let (prepared, conflict) = *boxed;
                crate::attachments::abort_prepared_remote_attachment(prepared).await;
                return Err(RemoteSessionConnectError::RecoveryFailed {
                    transport: None,
                    message: format!(
                        "attachment generation changed before commit (expected={:?}, current={:?})",
                        conflict.expected_attachment_id, conflict.current_attachment_id
                    ),
                });
            }
        };

        // Cursor-based backfill (plan §16): the live subscription was
        // established during prepare, so newly generated events cannot be
        // lost; historical pages after the last persisted source cursor are
        // recovered with overlap-safe deduplication. Spawn-and-forget so
        // connect latency never waits on backfill volume. It is not
        // instrumented with the connect span: it outlives the connect and
        // opens its own `remote.session.sync` root span.
        //
        // The sync is registered before the spawn so a load racing the task
        // start still waits on the barrier (see `RemoteSyncState::wait_synced`).
        // The attachment is live: a same-id session deleted earlier may emit
        // local events again.
        backfill_sink.reopen_session(session_id);
        let sync_guard = sync_state.begin_sync();
        let backfill = crate::event_backfill::RemoteSync::with_state(
            backfill_sink,
            sync_state,
            session_ref.clone(),
            &bookmark.peer_label,
        );
        tokio::spawn(backfill.backfill(attachment_id, sync_cursor, windowed, Some(sync_guard)));

        if let Some(old) = old {
            crate::attachments::cleanup_installed_remote_attachment(old, true).await;
        }
        log::info!(
            "remote session {} connect: attachment committed (attachment_id={}, outcome={}, node={})",
            session_id,
            attachment_id,
            outcome.as_str(),
            bookmark.node_id,
        );
        Ok(ConnectedRemoteSession {
            session_ref,
            attachment_id,
            bookmark: Some(bookmark),
            outcome,
        })
    }

    async fn sync_remote_for_load(
        &self,
        session_id: &str,
        connected: &ConnectedRemoteSession,
        windowed: bool,
    ) -> Result<(), querymt_agent_kernel::error::AgentError> {
        #[cfg(test)]
        if FAIL_HISTORY_SYNC
            .try_with(|attempts| attempts.fetch_add(1, std::sync::atomic::Ordering::SeqCst))
            .is_ok()
        {
            return Err(
                querymt_agent_kernel::error::AgentError::from_transport_failure(
                    querymt_remote::RemoteTransportFailure::new(
                        querymt_remote::RemoteTransportFailureKind::ConnectionClosed,
                        querymt_remote::DeliveryCertainty::NotDelivered,
                        "history request failed",
                    ),
                ),
            );
        }
        let Some(bookmark) = connected.bookmark.as_ref() else {
            return Ok(());
        };
        let sink = self.config.event_sink.clone();
        let state = sink.remote_sync(session_id, &bookmark.node_id);
        if connected.outcome == RemoteConnectOutcome::Reused {
            let sync = crate::event_backfill::RemoteSync::with_state(
                sink,
                state.clone(),
                connected.session_ref.clone(),
                &bookmark.peer_label,
            );
            // `open` sends at least one chunk request, which the owner
            // authorises: its success is the history authorisation of this
            // load, its denial is recorded by the request itself.
            let generation = state.denial_generation();
            sync.open(windowed).await?;
            state.note_history_authorization(generation);
            if state.history_denied() {
                return Err(querymt_agent_kernel::error::AgentError::MeshAccessDenied);
            }
            // The fill outlives this load: a root span of its own, linked to
            // the load that started it instead of keeping the load's span open.
            let fill_span = tracing::info_span!(
                parent: None,
                "remote.session.fill",
                session_id,
                node_id = bookmark.node_id.as_str(),
            );
            fill_span.follows_from(tracing::Span::current());
            tokio::spawn(
                async move {
                    if let Err(error) = sync.fill().await {
                        tracing::warn!(%error, "background history fill failed");
                    }
                }
                .instrument(fill_span),
            );
        }
        state.wait_synced().await;
        // A fresh attachment passed the access check moments ago; a denial its
        // backfill met since then is recorded in `state`.
        if state.history_denied() {
            Err(querymt_agent_kernel::error::AgentError::MeshAccessDenied)
        } else {
            Ok(())
        }
    }

    async fn authorize_remote_history(
        state: &querymt_agent_kernel::session::remote_sync::RemoteSyncState,
        session_ref: &std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>,
    ) -> Result<(), querymt_agent_kernel::error::AgentError> {
        use querymt_agent_kernel::error::AgentError;

        let generation = state.denial_generation();
        let result = session_ref.check_history_access().await;
        match &result {
            Ok(()) if session_ref.is_remote() => state.note_history_authorization(generation),
            Err(AgentError::MeshAccessDenied) => state.note_history_denial(),
            _ => {}
        }
        if result.is_ok() && state.history_denied() {
            return Err(AgentError::MeshAccessDenied);
        }
        result
    }

    fn build_connect_bookmark(
        session_id: &str,
        existing: Option<&RemoteSessionBookmark>,
        update: RemoteSessionBookmarkUpdate,
        fallback_created_at: Option<i64>,
    ) -> RemoteSessionBookmark {
        match existing {
            Some(bookmark) => {
                log::debug!(
                    "remote session {} connect: merging bookmark metadata",
                    session_id
                );
                bookmark.clone().merge_confirmed(update)
            }
            None => RemoteSessionBookmark {
                session_id: session_id.to_string(),
                node_id: update.node_id.unwrap_or_default(),
                peer_label: update.peer_label.unwrap_or_default(),
                cwd: update.cwd,
                created_at: fallback_created_at.unwrap_or_else(|| {
                    std::time::SystemTime::now()
                        .duration_since(std::time::UNIX_EPOCH)
                        .map(|d| d.as_secs() as i64)
                        .unwrap_or(0)
                }),
                title: update.title,
                fork_origin: update.fork_origin,
            },
        }
    }

    fn remote_actor_matches_node(
        actor: &kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
        node_id: &str,
    ) -> bool {
        actor
            .id()
            .peer_id()
            .is_some_and(|peer| peer.to_string() == node_id)
    }

    async fn lookup_remote_session_actor(
        mesh: &crate::MeshHandle,
        session_id: &str,
        expected_node: Option<&str>,
    ) -> Result<
        Option<(
            kameo::actor::RemoteActorRef<crate::session_gateway::SessionGateway>,
            crate::scope::MeshScopeId,
        )>,
        String,
    > {
        #[cfg(test)]
        if STALL_DIRECTORY_LOOKUP
            .try_with(|reached| reached.store(true, std::sync::atomic::Ordering::SeqCst))
            .is_ok()
        {
            std::future::pending::<()>().await;
        }
        let runtime = crate::MeshRuntimeHandle::from(mesh.clone());
        let mut last_error = None;
        for scope in runtime.active_scopes() {
            let dht_name = crate::scope::scoped_session(&scope, session_id);
            let result = if expected_node.is_some() {
                runtime
                    .lookup_actor::<crate::session_gateway::SessionGateway>(dht_name)
                    .await
            } else {
                // Discovery must distinguish a miss from a timeout. The
                // transport's retry backoff alone can exceed its lookup budget.
                runtime
                    .lookup_actor_no_retry::<crate::session_gateway::SessionGateway>(dht_name)
                    .await
            };
            match result {
                Ok(Some(found)) => {
                    if let Some(node_id) = expected_node {
                        if !Self::remote_actor_matches_node(&found, node_id) {
                            tracing::warn!(session_id, node_id, actor = %found.id(), "ignoring DHT actor from another peer");
                            continue;
                        }
                    } else if found
                        .id()
                        .peer_id()
                        .is_none_or(|peer| peer == mesh.peer_id())
                    {
                        continue;
                    }
                    log::debug!(
                        "remote session {} connect: DHT publication found (scope matched)",
                        session_id
                    );
                    return Ok(Some((found, scope)));
                }
                Ok(None) => {}
                Err(e) => {
                    log::debug!(
                        "remote session {} connect: scoped DHT lookup error: {}; trying next scope",
                        session_id,
                        e
                    );
                    last_error = Some(e.to_string());
                }
            }
        }
        last_error.map_or(Ok(None), Err)
    }

    fn remote_connect_in_flight(&self, session_id: &str) -> bool {
        self.remote_state()
            .connect_gates
            .lock()
            .contains_key(session_id)
    }

    async fn remote_node_label(&self, node_id: &str) -> String {
        let cache_key = Self::peer_cache_key(node_id.parse().ok(), 0);
        if let Some(info) = self.get_cached_remote_node(&cache_key)
            && info.node_id.to_string() == node_id
        {
            return info.hostname;
        }
        tokio::time::timeout(REMOTE_NODE_LABEL_BUDGET, self.list_remote_nodes())
            .await
            .ok()
            .and_then(|nodes| {
                nodes
                    .into_iter()
                    .find(|n| n.node_id.to_string() == node_id)
                    .map(|n| n.hostname)
            })
            .unwrap_or_else(|| node_id.to_string())
    }

    fn remote_connect_health_timeout() -> Duration {
        let timeout_ms = std::env::var("QUERYMT_REMOTE_CONNECT_HEALTH_TIMEOUT_MS")
            .ok()
            .and_then(|v| v.parse::<u64>().ok())
            .filter(|v| *v > 0)
            .unwrap_or(5_000);
        Duration::from_millis(timeout_ms)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_helpers::SessionActorMeshExt as _;
    use kameo::actor::Spawn;
    use querymt::LLMParams;
    use querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder;
    use querymt_agent_kernel::agent::core::{SessionRuntime, ToolPolicy};
    use querymt_agent_kernel::agent::session_actor::SessionActor;
    use querymt_agent_kernel::send_agent::SendAgent as _;
    use querymt_agent_kernel::session::backend::StorageBackend;
    use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
    use querymt_agent_kernel::test_utils::{
        MockLlmProvider, SharedLlmProvider, TestProviderFactory, mock_plugin_registry,
    };

    async fn handle_with_real_storage() -> (AgentRuntime, Arc<SqliteStorage>, tempfile::TempDir) {
        let provider = Arc::new(tokio::sync::Mutex::new(MockLlmProvider::new()));
        let shared = SharedLlmProvider {
            inner: provider,
            tools: vec![].into_boxed_slice(),
        };
        let factory = Arc::new(TestProviderFactory::new(shared));
        let (plugin_registry, temp_dir) = mock_plugin_registry(factory).expect("plugin registry");
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        let builder = AgentConfigBuilder::new(
            Arc::new(plugin_registry),
            storage.clone(),
            LLMParams::new().provider("mock").model("mock-model"),
        )
        .with_tool_policy(ToolPolicy::ProviderOnly);
        let config = Arc::new(builder.build());
        (
            crate::extension::handle_with_mesh(config),
            storage,
            temp_dir,
        )
    }

    fn test_bookmark(session_id: &str, node_id: &str) -> RemoteSessionBookmark {
        RemoteSessionBookmark {
            session_id: session_id.to_string(),
            node_id: node_id.to_string(),
            peer_label: "test-node".to_string(),
            cwd: Some("/remote/work".to_string()),
            created_at: 1_700_000_000,
            title: Some("remote session".to_string()),
            fork_origin: None,
        }
    }

    fn gate_map_len(map: &RemoteConnectGateMap) -> usize {
        map.lock().len()
    }

    // ── Pure/type-level tests ───────────────────────────────────────────

    #[test]
    fn reason_codes_are_stable() {
        assert_eq!(RemoteConnectReason::Open.as_str(), "open");
        assert_eq!(
            RemoteConnectReason::ExplicitReconnect.as_str(),
            "explicit_reconnect"
        );
        assert_eq!(
            RemoteConnectReason::OperationRecovery.as_str(),
            "operation_recovery"
        );
        assert_eq!(
            RemoteConnectReason::StartupReattach.as_str(),
            "startup_reattach"
        );
        assert_eq!(
            RemoteConnectReason::ExtensionAttach.as_str(),
            "extension_attach"
        );
        assert_eq!(RemoteConnectOutcome::Reused.as_str(), "reused");
        assert_eq!(RemoteConnectOutcome::Reattached.as_str(), "reattached");
        assert_eq!(RemoteConnectOutcome::Resumed.as_str(), "resumed");
    }

    #[test]
    fn default_replace_policy_forces_only_reconnect_and_operation_recovery() {
        assert_eq!(
            RemoteReplacePolicy::ReuseIfPresent,
            RemoteConnectReason::Open.default_replace_policy()
        );
        assert_eq!(
            RemoteReplacePolicy::ReuseIfPresent,
            RemoteConnectReason::StartupReattach.default_replace_policy()
        );
        assert_eq!(
            RemoteReplacePolicy::ReuseIfPresent,
            RemoteConnectReason::ExtensionAttach.default_replace_policy()
        );
        assert_eq!(
            RemoteReplacePolicy::ReplaceCurrent,
            RemoteConnectReason::ExplicitReconnect.default_replace_policy()
        );
        assert_eq!(
            RemoteReplacePolicy::ReplaceCurrent,
            RemoteConnectReason::OperationRecovery.default_replace_policy()
        );
    }

    #[test]
    fn connect_budget_defaults_are_bounded_and_reason_specific() {
        // Only assert defaults when the operator overrides are absent.
        if std::env::var("QUERYMT_REMOTE_CONNECT_OPEN_BUDGET_MS").is_err() {
            assert_eq!(
                RemoteConnectReason::Open.connect_budget(),
                Duration::from_millis(5_000)
            );
        }
        if std::env::var("QUERYMT_REMOTE_CONNECT_RECONNECT_BUDGET_MS").is_err()
            && std::env::var("QUERYMT_REMOTE_CONNECT_OPERATION_BUDGET_MS").is_err()
        {
            // Explicit reconnect gets a longer budget than open-time recovery.
            assert!(
                RemoteConnectReason::ExplicitReconnect.connect_budget()
                    > RemoteConnectReason::Open.connect_budget()
            );
            assert_eq!(
                RemoteConnectReason::OperationRecovery.connect_budget(),
                Duration::from_millis(10_000)
            );
        }
    }

    #[test]
    fn error_codes_are_stable_and_retriability_is_conservative() {
        assert_eq!(
            RemoteSessionConnectError::BookmarkMissing {
                session_id: "s".into()
            }
            .code(),
            "session_bookmark_missing"
        );
        assert_eq!(
            RemoteSessionConnectError::LocationConflict {
                session_id: "s".into(),
                message: "m".into()
            }
            .code(),
            "session_location_conflict"
        );
        assert_eq!(
            RemoteSessionConnectError::MeshUnavailable {
                node_id: "n".into()
            }
            .code(),
            "remote_node_unavailable"
        );
        assert_eq!(
            RemoteSessionConnectError::RecoveryFailed {
                transport: None,
                message: "m".into()
            }
            .code(),
            "remote_recovery_failed"
        );
        assert_eq!(
            RemoteSessionConnectError::TimedOut { budget_ms: 1_000 }.code(),
            "remote_recovery_timeout"
        );
        assert_eq!(
            RemoteSessionConnectError::SessionNotFoundOnHost {
                session_id: "s".into(),
                node_id: "n".into(),
                message: "m".into()
            }
            .code(),
            "remote_session_not_found_on_host"
        );

        // Structural failures must not be retried blindly.
        assert!(
            !RemoteSessionConnectError::BookmarkMissing {
                session_id: "s".into()
            }
            .is_retriable()
        );
        assert!(
            !RemoteSessionConnectError::LocationConflict {
                session_id: "s".into(),
                message: "m".into()
            }
            .is_retriable()
        );
        assert!(
            !RemoteSessionConnectError::SessionNotFoundOnHost {
                session_id: "s".into(),
                node_id: "n".into(),
                message: "m".into()
            }
            .is_retriable()
        );
        assert!(
            RemoteSessionConnectError::MeshUnavailable {
                node_id: "n".into()
            }
            .is_retriable()
        );
    }

    fn node_unavailable() -> Result<ConnectedRemoteSession, RemoteSessionConnectError> {
        Err(RemoteSessionConnectError::NodeUnavailable {
            node_id: "n".into(),
            transport: None,
            message: "down".into(),
        })
    }

    #[test]
    fn cooldown_wait_grows_exponentially_and_is_capped() {
        let w1 = connect_cooldown_wait(1);
        let w3 = connect_cooldown_wait(3);
        assert!(w1 >= Duration::from_millis(CONNECT_COOLDOWN_BASE_MS));
        assert!(w1 <= Duration::from_millis(CONNECT_COOLDOWN_BASE_MS * 6 / 5));
        assert!(w3 >= Duration::from_millis(CONNECT_COOLDOWN_BASE_MS * 4));
        assert_eq!(
            connect_cooldown_wait(1_000),
            Duration::from_millis(CONNECT_COOLDOWN_MAX_MS)
        );
    }

    #[test]
    fn cooling_down_error_is_retriable_but_does_not_extend_cooldown() {
        let err = RemoteSessionConnectError::CoolingDown {
            session_id: "s".into(),
            retry_after_ms: 1_500,
            owner_unreachable: true,
        };
        assert_eq!(err.code(), "remote_connect_cooling_down");
        assert!(err.is_retriable());
        assert!(!counts_toward_cooldown(&err));
        let acp = err.to_acp_error();
        let data = acp.data.expect("data");
        assert_eq!(data["retry_after_ms"], 1_500);
        assert_eq!(data["retriable"], true);
    }

    /// An incompatible build is reported as such, never retried, and neither
    /// counts toward the cooldown nor reads as an unreachable owner.
    #[test]
    fn incompatible_owner_build_keeps_its_category_and_is_not_retried() {
        let err = RemoteSessionConnectError::RemoteNodeUpgradeRequired {
            node: "old-node".into(),
        };
        assert_eq!(err.code(), "remote_upgrade_required");
        assert!(!err.is_retriable());
        assert!(!counts_toward_cooldown(&err));
        assert!(!err.owner_unreachable());
        assert!(err.transport_failure().is_none());
        let acp = err.to_acp_error();
        let data = acp.data.expect("data");
        assert_eq!(data["category"], "remote_upgrade_required");
        assert_eq!(data["node"], "old-node");
        assert_eq!(data["retriable"], false);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cooldown_blocks_hot_retries_and_preserves_fallback_eligibility() {
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        assert!(
            handle
                .check_connect_cooldown("s1", RemoteConnectReason::Open)
                .is_ok()
        );

        record_connect_outcome(
            &handle.remote_state().connect_cooldowns,
            "s1",
            &node_unavailable(),
        );
        let err = handle
            .check_connect_cooldown("s1", RemoteConnectReason::Open)
            .unwrap_err();
        assert_eq!(err.code(), "remote_connect_cooling_down");
        assert!(err.owner_unreachable());

        record_connect_outcome(
            &handle.remote_state().connect_cooldowns,
            "s1",
            &Err(RemoteSessionConnectError::RecoveryFailed {
                transport: None,
                message: "owner rejected resume".into(),
            }),
        );
        let err = handle
            .check_connect_cooldown("s1", RemoteConnectReason::Open)
            .unwrap_err();
        assert!(!err.owner_unreachable());

        // Other sessions are unaffected.
        assert!(
            handle
                .check_connect_cooldown("s2", RemoteConnectReason::Open)
                .is_ok()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn consecutive_failures_extend_the_cooldown() {
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        record_connect_outcome(
            &handle.remote_state().connect_cooldowns,
            "s1",
            &node_unavailable(),
        );
        let first = handle.remote_state().connect_cooldowns.lock()["s1"];
        record_connect_outcome(
            &handle.remote_state().connect_cooldowns,
            "s1",
            &node_unavailable(),
        );
        let second = handle.remote_state().connect_cooldowns.lock()["s1"];
        assert_eq!(first.failures, 1);
        assert_eq!(second.failures, 2);
        assert!(second.wait > first.wait);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn structural_errors_do_not_start_a_cooldown() {
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        record_connect_outcome(
            &handle.remote_state().connect_cooldowns,
            "s1",
            &Err(RemoteSessionConnectError::BookmarkMissing {
                session_id: "s1".into(),
            }),
        );
        assert!(handle.remote_state().connect_cooldowns.lock().is_empty());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn explicit_reconnect_waits_only_a_short_capped_time() {
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        // Simulate a long-running failure streak.
        handle.remote_state().connect_cooldowns.lock().insert(
            "s1".into(),
            ConnectCooldown {
                failures: 10,
                failed_at: Instant::now()
                    - Duration::from_millis(EXPLICIT_RECONNECT_COOLDOWN_MAX_MS + 100),
                wait: Duration::from_millis(CONNECT_COOLDOWN_MAX_MS),
                owner_unreachable: true,
            },
        );
        // A background retry is still blocked; the user's explicit reconnect is not.
        assert!(
            handle
                .check_connect_cooldown("s1", RemoteConnectReason::Open)
                .is_err()
        );
        assert!(
            handle
                .check_connect_cooldown("s1", RemoteConnectReason::ExplicitReconnect)
                .is_ok()
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn reused_attachment_preserves_failure_cooldown() {
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        record_connect_outcome(
            &handle.remote_state().connect_cooldowns,
            "s1",
            &node_unavailable(),
        );
        let before = handle.remote_state().connect_cooldowns.lock()["s1"];
        let actor = SessionActor::spawn(SessionActor::new(
            handle.config.clone(),
            "s1".into(),
            SessionRuntime::new(
                None,
                std::collections::HashMap::new(),
                querymt_agent_kernel::agent::core::McpToolState::empty(),
            ),
        ));
        let mut result = Ok(ConnectedRemoteSession {
            session_ref: querymt_agent_kernel::agent::local_endpoint::test_endpoint(
                actor.clone(),
                &handle.config,
            ),
            attachment_id: 1,
            bookmark: None,
            outcome: RemoteConnectOutcome::Reused,
        });
        record_connect_outcome(&handle.remote_state().connect_cooldowns, "s1", &result);
        let after = handle.remote_state().connect_cooldowns.lock()["s1"];
        assert_eq!(after.failures, before.failures);
        assert_eq!(after.failed_at, before.failed_at);
        assert_eq!(after.wait, before.wait);
        assert!(
            handle
                .check_connect_cooldown("s1", RemoteConnectReason::OperationRecovery)
                .is_err()
        );
        for outcome in [
            RemoteConnectOutcome::Resumed,
            RemoteConnectOutcome::Reattached,
        ] {
            record_connect_outcome(
                &handle.remote_state().connect_cooldowns,
                "s1",
                &node_unavailable(),
            );
            result.as_mut().unwrap().outcome = outcome;
            record_connect_outcome(&handle.remote_state().connect_cooldowns, "s1", &result);
            assert!(handle.remote_state().connect_cooldowns.lock().is_empty());
        }
        actor.kill();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cooldown_expires_and_success_clears_it() {
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        handle.remote_state().connect_cooldowns.lock().insert(
            "s1".into(),
            ConnectCooldown {
                failures: 2,
                failed_at: Instant::now() - Duration::from_secs(120),
                wait: Duration::from_secs(4),
                owner_unreachable: true,
            },
        );
        assert!(
            handle
                .check_connect_cooldown("s1", RemoteConnectReason::Open)
                .is_ok(),
            "an elapsed cooldown no longer blocks"
        );

        // A successful outcome removes the failure streak entirely.
        let ok = Ok(ConnectedRemoteSession {
            session_ref: querymt_agent_kernel::agent::local_endpoint::test_endpoint(
                SessionActor::spawn(SessionActor::new(
                    handle.config.clone(),
                    "s1".to_string(),
                    SessionRuntime::new(
                        None,
                        std::collections::HashMap::new(),
                        querymt_agent_kernel::agent::core::McpToolState::empty(),
                    ),
                )),
                &handle.config,
            ),
            attachment_id: 1,
            bookmark: None,
            outcome: RemoteConnectOutcome::Resumed,
        });
        record_connect_outcome(&handle.remote_state().connect_cooldowns, "s1", &ok);
        assert!(handle.remote_state().connect_cooldowns.lock().is_empty());
    }

    #[test]
    fn acp_error_carries_structured_payload() {
        let failure = querymt_remote::RemoteTransportFailure {
            kind: querymt_remote::RemoteTransportFailureKind::ConnectionClosed,
            delivery: querymt_remote::DeliveryCertainty::Unknown,
            message: "closed".to_string(),
        };
        let err = RemoteSessionConnectError::NodeUnavailable {
            node_id: "node-1".into(),
            transport: Some(failure),
            message: "dial failed".into(),
        };
        let acp = err.to_acp_error();
        let data = acp.data.expect("structured data present");
        assert_eq!(data["category"], "remote_session_connect");
        assert_eq!(data["code"], "remote_node_unavailable");
        assert_eq!(data["retriable"], true);
        assert_eq!(data["transport_kind"], "connection_closed");
        assert_eq!(data["transport_delivery"], "unknown");
    }

    #[test]
    fn host_side_not_found_maps_to_resource_not_found_acp() {
        let err = RemoteSessionConnectError::SessionNotFoundOnHost {
            session_id: "s-1".into(),
            node_id: "n-1".into(),
            message: "Session not found: s-1".into(),
        };
        let acp = err.to_acp_error();
        assert_eq!(
            acp.code,
            agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND
        );
        assert!(acp.message.contains("not found"));
        assert!(acp.message.contains("s-1"));
        let data = acp.data.expect("structured data present");
        assert_eq!(data["code"], "remote_session_not_found_on_host");
        assert_eq!(data["session_id"], "s-1");
        assert_eq!(data["node_id"], "n-1");
        assert_eq!(data["retriable"], false);
    }

    #[test]
    fn transport_failure_accessor_only_exposes_transport_variants() {
        let failure = querymt_remote::RemoteTransportFailure {
            kind: querymt_remote::RemoteTransportFailureKind::ActorUnavailable,
            delivery: querymt_remote::DeliveryCertainty::NotDelivered,
            message: "m".into(),
        };
        let err = RemoteSessionConnectError::RecoveryFailed {
            transport: Some(failure),
            message: "m".into(),
        };
        let extracted = err.transport_failure().expect("transport present");
        assert!(extracted.proven_not_delivered());
        assert!(
            RemoteSessionConnectError::BookmarkMissing {
                session_id: "s".into()
            }
            .transport_failure()
            .is_none()
        );
    }

    // ── Single-flight gate tests ────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gate_serializes_same_session_and_cleans_up() {
        let map: RemoteConnectGateMap = Default::default();
        let gate_a = RemoteConnectGate::acquire(&map, "session-1").await;
        assert_eq!(gate_map_len(&map), 1);

        let map2 = map.clone();
        let (tx, mut rx) = tokio::sync::oneshot::channel::<()>();
        let waiter = tokio::spawn(async move {
            let _gate_b = RemoteConnectGate::acquire(&map2, "session-1").await;
            let _ = tx.send(());
        });

        // The follower must block while gate_a is held.
        let blocked = tokio::time::timeout(Duration::from_millis(100), &mut rx).await;
        assert!(blocked.is_err(), "follower must wait on the held gate");
        assert_eq!(gate_map_len(&map), 1, "session shares one gate entry");

        drop(gate_a);
        tokio::time::timeout(Duration::from_secs(2), rx)
            .await
            .expect("follower acquires after release")
            .ok();
        waiter.await.expect("waiter task");
        // Both guards dropped: map entry removed.
        assert_eq!(gate_map_len(&map), 0, "gate entry removed after last drop");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn gate_allows_unrelated_sessions_concurrently() {
        let map: RemoteConnectGateMap = Default::default();
        let gate_a = RemoteConnectGate::acquire(&map, "session-1").await;
        // Acquiring a different session must not block.
        let gate_b = tokio::time::timeout(
            Duration::from_millis(200),
            RemoteConnectGate::acquire(&map, "session-2"),
        )
        .await
        .expect("unrelated session proceeds concurrently");
        assert_eq!(gate_map_len(&map), 2);
        drop(gate_a);
        drop(gate_b);
        assert_eq!(gate_map_len(&map), 0);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn attach_and_subscription_transfer_each_event_once_and_replay_matches() {
        use querymt_agent_kernel::session::projection::NewDurableEvent;
        let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
        let (owner, _owner_storage, _t1) = handle_with_real_storage().await;
        let (viewer, viewer_storage, _t2) = handle_with_real_storage().await;
        viewer.set_mesh(mesh.clone());
        let session_id = "once-session";
        let journal = owner.config.event_sink.journal().clone();
        for n in 0..40 {
            journal
                .append_durable(&NewDurableEvent {
                    session_id: session_id.into(),
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    session_seq: None,
                    kind: if n % 2 == 0 {
                        AgentEventKind::RunStarted {
                            run_id: format!("r{n}"),
                            origin: "interactive".into(),
                        }
                    } else {
                        AgentEventKind::PromptReceived {
                            slash_command: None,
                            content: format!("p{n}"),
                            message_id: None,
                        }
                    },
                })
                .await
                .unwrap();
        }
        let actor = spawn_on_mesh(&owner.config, &mesh, session_id).await;
        let remote = crate::test_helpers::fixtures::gateway_ref(&actor).await;
        let peer = mesh.peer_id().to_string();
        viewer_storage
            .session_store()
            .save_remote_session_bookmark(&test_bookmark(session_id, &peer))
            .await
            .unwrap();
        let session_ref = crate::test_helpers::fixtures::with_test_mesh(std::sync::Arc::new(
            crate::RemoteSession::new(remote, "test-node".into(), session_id.into()),
        ))
        .await;

        // Attach: one sync transfers the history.
        let sync = crate::event_backfill::RemoteSync::new(
            viewer.config.event_sink.clone(),
            session_ref.clone(),
            session_id,
            &peer,
            "test-node",
        );
        sync.sync_all(false, None).await.unwrap();
        let (requests, _, inserted) = sync.state().transfers();
        assert_eq!(inserted, 40);

        // Connection subscription / replay: read the journal, no new transfer.
        let endpoint: std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint> =
            session_ref.clone();
        let first = viewer
            .remote_session_events_from_journal(session_id, &endpoint)
            .await
            .unwrap()
            .expect("remote session reads the journal");
        let second = viewer
            .remote_session_events_from_journal(session_id, &endpoint)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            sync.state().transfers().0,
            requests,
            "no extra mesh requests"
        );
        assert_eq!(sync.state().transfers().2, 40, "each event persisted once");
        assert_eq!(first.len(), 40);
        assert_eq!(second.len(), 40);

        // Non-snapshot clients get the same replay as the owner's stream.
        let owner_stream = session_ref.get_event_stream().await.unwrap();
        let strip = |events: &[querymt_agent_core::events::AgentEvent]| {
            events
                .iter()
                .map(|e| (e.seq, serde_json::to_value(&e.kind).unwrap()))
                .collect::<Vec<_>>()
        };
        assert_eq!(strip(&first), strip(&owner_stream));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn unverified_candidates_cannot_write_bookmarks_or_replace_attachment() {
        let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
        let (handle, storage, _tmp) = handle_with_real_storage().await;
        handle.set_mesh(mesh.clone());
        let session_id = "candidate-validation";
        let actor = spawn_on_mesh(&handle.config, &mesh, session_id).await;
        let remote = crate::test_helpers::fixtures::gateway_ref(&actor).await;
        let peer = mesh.peer_id().to_string();
        let bookmark = test_bookmark(session_id, &peer);
        let slot = Arc::new(std::sync::Mutex::new(None));
        let wrong = test_bookmark(session_id, "another-peer");
        let error = handle
            .attach_and_verify_remote(
                session_id,
                LocatedRemoteActor {
                    remote_ref: remote.clone(),
                    preferred_scope: None,
                    outcome: RemoteConnectOutcome::Reattached,
                },
                &wrong,
                &slot,
                false,
            )
            .await
            .err()
            .expect("a candidate of another peer is rejected");
        assert_eq!(error.code(), "session_location_conflict");
        assert!(
            storage
                .session_store()
                .get_remote_session_bookmark(session_id)
                .await
                .unwrap()
                .is_none()
        );
        // DHT entries are scope/session keyed: an actor from a different node
        // must be ignored even if it advertises the requested session name.
        mesh.register_actor(
            crate::test_helpers::fixtures::gateway_of(&actor),
            crate::scope::scoped_session(&crate::scope::MeshScopeId::lan_default(), session_id),
        )
        .await;
        assert!(matches!(
            AgentRuntime::lookup_remote_session_actor(&mesh, session_id, Some("another-peer"))
                .await,
            Ok(None)
        ));
        let attached = handle
            .attach_and_verify_remote(
                session_id,
                LocatedRemoteActor {
                    remote_ref: remote.clone(),
                    preferred_scope: None,
                    outcome: RemoteConnectOutcome::Reattached,
                },
                &bookmark,
                &slot,
                false,
            )
            .await
            .unwrap_or_else(|error| panic!("candidate verification failed: {error}"));
        let attached = handle
            .commit_remote_attachment(session_id, attached, None)
            .await
            .unwrap();
        let other_actor = spawn_on_mesh(&handle.config, &mesh, session_id).await;
        let dead = crate::test_helpers::fixtures::gateway_ref(&other_actor).await;
        other_actor.kill();
        other_actor.wait_for_shutdown().await;
        let mut changed = bookmark.clone();
        changed.title = Some("must not persist".into());
        assert!(
            handle
                .attach_and_verify_remote(
                    session_id,
                    LocatedRemoteActor {
                        remote_ref: dead,
                        preferred_scope: None,
                        outcome: RemoteConnectOutcome::Reattached,
                    },
                    &changed,
                    &slot,
                    false
                )
                .await
                .is_err()
        );
        assert_eq!(
            storage
                .session_store()
                .get_remote_session_bookmark(session_id)
                .await
                .unwrap(),
            Some(bookmark)
        );
        assert_eq!(
            handle.test_remote_attachment_id(session_id).await,
            Some(attached.attachment_id)
        );
    }

    /// A caller deadline that fires while the commit waits for the registry
    /// lock must not drop the verified candidate (which would leave only the
    /// synchronous `Drop` cleanup): the commit completes detached.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn commit_survives_caller_cancellation() {
        let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        handle.set_mesh(mesh.clone());
        let session_id = "commit-cancellation";
        let actor = spawn_on_mesh(&handle.config, &mesh, session_id).await;
        let remote = crate::test_helpers::fixtures::gateway_ref(&actor).await;
        let bookmark = test_bookmark(session_id, &mesh.peer_id().to_string());
        let slot = Arc::new(std::sync::Mutex::new(None));
        let verified = handle
            .attach_and_verify_remote(
                session_id,
                LocatedRemoteActor {
                    remote_ref: remote,
                    preferred_scope: None,
                    outcome: RemoteConnectOutcome::Reattached,
                },
                &bookmark,
                &slot,
                false,
            )
            .await
            .unwrap_or_else(|error| panic!("candidate verification failed: {error}"));
        let attachment_id = verified.prepared.attachment_id();

        // Hold the registry lock so the commit blocks, then cancel the caller.
        let guard = handle.registry.lock().await;
        let cancelled = tokio::time::timeout(
            Duration::from_millis(100),
            handle.commit_remote_attachment(session_id, verified, None),
        )
        .await;
        assert!(cancelled.is_err(), "the commit must be blocked on the lock");
        drop(guard);

        let installed = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if handle.test_remote_attachment_id(session_id).await == Some(attachment_id) {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            installed.is_ok(),
            "the detached commit installs the verified attachment"
        );
    }

    /// A session actor of `session_id` on `mesh`, ready for remote requests.
    ///
    /// The actor exports its routes to the mesh's router when it starts
    /// (`SessionActor::on_start`), and `spawn` does not wait for that: a
    /// request sent before then finds no route and fails as "actor not
    /// running".
    async fn spawn_on_mesh(
        config: &Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
        mesh: &crate::MeshHandle,
        session_id: &str,
    ) -> kameo::actor::ActorRef<SessionActor> {
        let actor = SessionActor::spawn(
            SessionActor::new(
                config.clone(),
                session_id.into(),
                SessionRuntime::new(
                    None,
                    Default::default(),
                    querymt_agent_kernel::agent::core::McpToolState::empty(),
                ),
            )
            .with_mesh(Some(mesh.clone())),
        );
        actor.wait_for_startup().await;
        crate::test_helpers::fixtures::serve_session_with_events(
            mesh,
            &actor,
            config,
            session_id,
            Some(config.event_sink.fanout().clone()),
        );
        actor
    }

    /// A verified candidate for a fresh actor of `session_id` on the test mesh.
    async fn verified_candidate(
        handle: &AgentRuntime,
        mesh: &crate::MeshHandle,
        session_id: &str,
    ) -> VerifiedRemoteAttachment {
        let actor = spawn_on_mesh(&handle.config, mesh, session_id).await;
        let remote = crate::test_helpers::fixtures::gateway_ref(&actor).await;
        let bookmark = test_bookmark(session_id, &mesh.peer_id().to_string());
        let slot = Arc::new(std::sync::Mutex::new(None));
        handle
            .attach_and_verify_remote(
                session_id,
                LocatedRemoteActor {
                    remote_ref: remote,
                    preferred_scope: None,
                    outcome: RemoteConnectOutcome::Reattached,
                },
                &bookmark,
                &slot,
                false,
            )
            .await
            .unwrap_or_else(|error| panic!("candidate verification failed: {error}"))
    }

    /// A caller cancelled while its commit waits for the registry lock must
    /// not free the session's gate: a connect racing the commit would reuse
    /// or replace the generation being installed. The detached commit
    /// records the outcome, then releases the gate.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn cancelled_commit_keeps_the_gate_until_installed() {
        let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        handle.set_mesh(mesh.clone());
        let session_id = "commit-gate";
        let verified = verified_candidate(&handle, &mesh, session_id).await;
        let attachment_id = verified.prepared.attachment_id();

        // A failure recorded earlier; a committed attachment clears it.
        handle.remote_state().connect_cooldowns.lock().insert(
            session_id.to_string(),
            ConnectCooldown {
                failures: 1,
                failed_at: Instant::now(),
                wait: Duration::from_secs(60),
                owner_unreachable: true,
            },
        );
        let gate =
            RemoteConnectGate::acquire(&handle.remote_state().connect_gates, session_id).await;
        let scope = ConnectScope {
            session_id: session_id.to_string(),
            started: Instant::now(),
            span: tracing::Span::none(),
            cooldowns: handle.remote_state().connect_cooldowns.clone(),
            gate,
        };

        let registry_guard = handle.registry.lock().await;
        let cancelled = tokio::time::timeout(
            Duration::from_millis(100),
            handle.commit_remote_attachment(session_id, verified, Some(scope)),
        )
        .await;
        assert!(cancelled.is_err(), "the commit must be blocked on the lock");

        // The caller is gone, the commit is pending: the gate stays held and
        // the outcome is not recorded yet.
        let raced = tokio::time::timeout(
            Duration::from_millis(100),
            RemoteConnectGate::acquire(&handle.remote_state().connect_gates, session_id),
        )
        .await;
        assert!(raced.is_err(), "the gate must outlive the cancelled caller");
        assert!(
            handle
                .remote_state()
                .connect_cooldowns
                .lock()
                .contains_key(session_id)
        );
        drop(registry_guard);

        // The commit finishes: attachment installed, cooldown cleared, gate free.
        let _gate = tokio::time::timeout(
            Duration::from_secs(5),
            RemoteConnectGate::acquire(&handle.remote_state().connect_gates, session_id),
        )
        .await
        .expect("the commit releases the gate when it is done");
        assert_eq!(
            handle.test_remote_attachment_id(session_id).await,
            Some(attachment_id),
            "a connect that waited on the gate sees the installed generation"
        );
        assert!(
            !handle
                .remote_state()
                .connect_cooldowns
                .lock()
                .contains_key(session_id),
            "the detached commit records the outcome"
        );
    }

    /// The remote attach path must fit a 2 MiB thread stack in an unoptimized
    /// build, where every `.await` in an `async fn` gets its own stack slot
    /// and a `match` over awaited handlers sums them (the extension dispatcher
    /// once reached 673 KiB, overflowing on this path). Release builds
    /// overlap those slots, so only debug builds can regress; the test is
    /// gated accordingly. It drives the request on a dedicated thread, as
    /// the stdio / WebSocket transports do for their workers.
    #[cfg(debug_assertions)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn remote_attach_fits_a_small_thread_stack() {
        const STACK_BYTES: usize = 2 * 1024 * 1024;

        let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        handle.set_mesh(mesh.clone());
        let session_id = "stack-guard";
        // An installed attachment plus its saved bookmark: the attach then
        // takes the connect + load path end to end.
        let verified = verified_candidate(&handle, &mesh, session_id).await;
        handle
            .commit_remote_attachment(session_id, verified, None)
            .await
            .unwrap();

        let params = serde_json::json!({
            "session_id": session_id,
            "node_id": mesh.peer_id().to_string(),
        });
        let request = ExtRequest::new(
            "querymt/remote/attachSession",
            Arc::from(serde_json::value::RawValue::from_string(params.to_string()).unwrap()),
        );
        let runtime = tokio::runtime::Handle::current();
        let outcome = std::thread::scope(|scope| {
            std::thread::Builder::new()
                .name("small-stack-attach".into())
                .stack_size(STACK_BYTES)
                .spawn_scoped(scope, || runtime.block_on(handle.ext_method(request)))
                .expect("spawn small-stack thread")
                .join()
        });
        // A stack overflow aborts the process before reaching this point. The
        // attach itself fails here (the test mesh does not publish the owner),
        // which is fine: the extension dispatcher frame, the largest of the
        // regression, is on the stack whatever the outcome. Measured: this
        // passes down to 256 KiB and aborts at 128 KiB.
        let _attach_result = outcome.expect("the attach thread must not panic");
    }

    /// Records each new span's name and its parent's name.
    type SpanAndParent = (String, Option<String>);

    #[derive(Clone, Default)]
    struct SpanParents(Arc<parking_lot::Mutex<Vec<SpanAndParent>>>);

    impl<S> tracing_subscriber::Layer<S> for SpanParents
    where
        S: tracing::Subscriber + for<'a> tracing_subscriber::registry::LookupSpan<'a>,
    {
        fn on_new_span(
            &self,
            attrs: &tracing::span::Attributes<'_>,
            id: &tracing::span::Id,
            ctx: tracing_subscriber::layer::Context<'_, S>,
        ) {
            let parent = ctx
                .span(id)
                .and_then(|span| span.parent())
                .map(|parent| parent.name().to_string());
            self.0
                .lock()
                .push((attrs.metadata().name().to_string(), parent));
        }
    }

    /// The detached commit is part of the connect: its span stays a child of
    /// the connect span instead of becoming a root.
    #[tokio::test]
    async fn commit_task_inherits_the_connect_span() {
        use tracing_subscriber::layer::SubscriberExt;

        let spans = SpanParents::default();
        let _subscriber =
            tracing::subscriber::set_default(tracing_subscriber::registry().with(spans.clone()));
        let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        handle.set_mesh(mesh.clone());
        let session_id = "commit-span";
        let verified = verified_candidate(&handle, &mesh, session_id).await;
        let connect = tracing::info_span!("remote.session.connect");
        handle
            .commit_remote_attachment(session_id, verified, None)
            .instrument(connect)
            .await
            .unwrap();

        let recorded = spans.0.lock().clone();
        let commit = recorded
            .iter()
            .find(|(name, _)| name == "remote.session.attach.commit")
            .unwrap_or_else(|| panic!("commit span not recorded: {recorded:?}"));
        assert_eq!(commit.1.as_deref(), Some("remote.session.connect"));
    }

    #[tokio::test]
    async fn reconnect_discovers_owner_and_replaces_only_the_failed_generation() {
        use crate::scope::{MeshScopeId, scoped_node_manager_for_peer, scoped_session};
        use crate::test_helpers::fixtures::{NodeManagerFixture, get_test_mesh};

        let mesh = get_test_mesh().await;
        let owner = NodeManagerFixture::new_with_mesh().await;
        let (viewer, storage, _dir) = handle_with_real_storage().await;
        viewer.set_mesh(mesh.clone());
        let node_id = mesh.peer_id().to_string();
        let scope = MeshScopeId::lan_default();
        let manager_name = scoped_node_manager_for_peer(&scope, &node_id);
        mesh.register_actor(owner.actor_ref.clone(), manager_name.clone())
            .await;
        let session_id = owner
            .config
            .provider
            .history_store()
            .create_session(Some("owner session".into()), None, None, None)
            .await
            .unwrap()
            .public_id;
        storage
            .session_store()
            .save_remote_session_bookmark(&test_bookmark(&session_id, &node_id))
            .await
            .unwrap();
        let first_event = owner
            .config
            .emit_event_persisted(
                &session_id,
                AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "before attach".into(),
                    message_id: None,
                },
            )
            .await
            .unwrap();

        // A persisted owner session with no live publication must be resumed
        // through the manager registered under that owner's peer ID.
        let first = viewer
            .ensure_remote_session_connected(&session_id, None, RemoteConnectReason::Open)
            .await
            .unwrap();
        assert_eq!(first.outcome, RemoteConnectOutcome::Resumed);
        let current = viewer
            .ensure_remote_session_connected(
                &session_id,
                None,
                RemoteConnectReason::ExplicitReconnect,
            )
            .await
            .unwrap();
        assert_eq!(current.outcome, RemoteConnectOutcome::Reattached);
        assert_ne!(current.attachment_id, first.attachment_id);
        let stale_recovery = viewer
            .connect_remote_session(
                &session_id,
                RemoteConnectOptions {
                    node_hint: None,
                    peer_label: None,
                    preferred_scope: None,
                    reason: RemoteConnectReason::OperationRecovery,
                    replace: RemoteReplacePolicy::ReplaceIfMatches(first.attachment_id),
                    handoff: None,
                    windowed: false,
                    fork_origin: None,
                },
            )
            .await
            .unwrap();
        assert_eq!(stale_recovery.outcome, RemoteConnectOutcome::Reused);
        assert_eq!(stale_recovery.attachment_id, current.attachment_id);

        viewer
            .sync_remote_for_load(&session_id, &current, false)
            .await
            .unwrap();

        // Overflow the forwarder's live queue after persisting a session event.
        // Only unrelated events remain in the queue, so no later matching event
        // can reveal the missing tail. The forwarder's lag notice must recover it.
        use querymt_agent_core::events::{EphemeralEvent, EventEnvelope, EventOrigin};
        let mut live = viewer.config.event_sink.fanout().subscribe();
        let missed = owner
            .config
            .emit_event_persisted(
                &session_id,
                AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "missed live event".into(),
                    message_id: None,
                },
            )
            .await
            .unwrap();
        let unrelated = EventEnvelope::Ephemeral(EphemeralEvent {
            session_id: "unrelated-session".into(),
            session_seq: 0,
            timestamp: missed.timestamp,
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::Cancelled,
        });
        for _ in 0..4096 {
            owner.config.event_sink.fanout().publish(unrelated.clone());
        }
        let recovered = tokio::time::timeout(Duration::from_secs(3), live.recv())
            .await
            .expect("the relay should recover the dropped durable tail")
            .unwrap();
        assert!(matches!(
            recovered.kind(),
            AgentEventKind::PromptReceived { content, .. } if content == "missed live event"
        ));
        let replay = viewer
            .remote_session_events_from_journal(&session_id, &current.session_ref)
            .await
            .unwrap()
            .unwrap();
        let prompts = replay
            .iter()
            .filter_map(|entry| match &entry.kind {
                AgentEventKind::PromptReceived { content, .. } => {
                    Some((entry.seq, content.as_str()))
                }
                _ => None,
            })
            .collect::<Vec<_>>();
        assert_eq!(
            prompts,
            vec![
                (first_event.stream_seq, "before attach"),
                (missed.stream_seq, "missed live event")
            ]
        );

        let attachment = viewer
            .test_take_remote_attachment(&session_id)
            .await
            .unwrap();
        assert_eq!(attachment.attachment_id, current.attachment_id);
        crate::attachments::cleanup_installed_remote_attachment(attachment, true).await;
        mesh.deregister_actor(&scoped_session(&scope, &session_id));
        mesh.deregister_actor(&manager_name);
    }

    /// The owner restarts while this node still holds an attachment to the
    /// old session actor. Loading through that reused attachment must replace
    /// it and load again instead of failing with `remote_transfer_failed`.
    #[tokio::test]
    async fn session_load_after_the_owner_restarted() {
        use crate::scope::{MeshScopeId, scoped_session};
        use crate::test_helpers::fixtures::get_test_mesh;
        use querymt_agent_kernel::session::projection::NewDurableEvent;
        use std::sync::atomic::{AtomicUsize, Ordering};

        // The owner's session is found through its DHT publication only, so
        // the test does not depend on the node-manager name that every test
        // on the shared mesh registers under the same peer id.
        let mesh = get_test_mesh().await;
        let (owner, _owner_storage, _t1) = handle_with_real_storage().await;
        let (viewer, storage, _t2) = handle_with_real_storage().await;
        viewer.set_mesh(mesh.clone());
        let node_id = mesh.peer_id().to_string();
        let session_id = format!("owner-restart-{}", uuid::Uuid::now_v7());
        let published = scoped_session(&MeshScopeId::lan_default(), &session_id);
        owner
            .config
            .event_sink
            .journal()
            .append_durable(&NewDurableEvent {
                session_id: session_id.clone(),
                origin: querymt_agent_core::events::EventOrigin::Local,
                source_node: None,
                source_node_id: None,
                source_seq: None,
                session_seq: None,
                kind: AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "before owner restart".into(),
                    message_id: None,
                },
            })
            .await
            .unwrap();
        let before_restart = spawn_on_mesh(&owner.config, mesh, &session_id).await;
        mesh.register_actor(
            crate::test_helpers::fixtures::gateway_of(&before_restart),
            published.clone(),
        )
        .await;
        storage
            .session_store()
            .save_remote_session_bookmark(&test_bookmark(&session_id, &node_id))
            .await
            .unwrap();

        let first = viewer
            .ensure_remote_session_connected(&session_id, None, RemoteConnectReason::Open)
            .await
            .unwrap();
        assert_eq!(first.outcome, RemoteConnectOutcome::Reattached);
        viewer
            .sync_remote_for_load(&session_id, &first, false)
            .await
            .unwrap();

        // "Restart" the owner: the old session actor is gone and a new one
        // is published under the session's name.
        mesh.deregister_actor(&published);
        before_restart.kill();
        before_restart.wait_for_shutdown().await;
        let after_restart = spawn_on_mesh(&owner.config, mesh, &session_id).await;
        mesh.register_actor(
            crate::test_helpers::fixtures::gateway_of(&after_restart),
            published.clone(),
        )
        .await;

        // The viewer still believes in the old generation (the link death
        // may never be observed across a fast restart).
        let stale = ConnectedRemoteSession {
            session_ref: first.session_ref.clone(),
            attachment_id: first.attachment_id,
            bookmark: first.bookmark.clone(),
            outcome: RemoteConnectOutcome::Reused,
        };
        let dead = stale.session_ref.get_mode().await.unwrap_err();
        assert_eq!(
            dead.transport_failure().map(|failure| failure.kind),
            Some(querymt_remote::RemoteTransportFailureKind::ActorUnavailable),
        );
        assert!(
            dead.transport_failure()
                .is_some_and(|f| f.is_retryable_kind())
        );

        let config_calls = AtomicUsize::new(0);
        let (snapshot, (), config) = viewer
            .load_connected_remote_session(
                &session_id,
                stale,
                None,
                || async {},
                || async {
                    config_calls.fetch_add(1, Ordering::SeqCst);
                    Ok::<Vec<u8>, agent_client_protocol::Error>(vec![1])
                },
            )
            .await
            .unwrap_or_else(|error| panic!("load after owner restart failed: {error:?}"));
        assert!(
            snapshot.to_string().contains("before owner restart"),
            "the snapshot carries the owner's history"
        );
        assert_eq!(config, vec![1]);
        assert_eq!(
            config_calls.load(Ordering::SeqCst),
            1,
            "only the sync step is repeated on the replacement attachment"
        );
        let current = viewer
            .test_remote_attachment_id(&session_id)
            .await
            .expect("a replacement attachment is installed");
        assert_ne!(current, first.attachment_id);

        let attachment = viewer
            .test_take_remote_attachment(&session_id)
            .await
            .unwrap();
        crate::attachments::cleanup_installed_remote_attachment(attachment, true).await;
        mesh.deregister_actor(&published);
        after_restart.kill();
    }

    /// A viewer attached to a session whose owner can be restarted. The owner's
    /// session is found through its DHT publication, so the fixture does not
    /// depend on a node-manager name (see `session_load_after_the_owner_restarted`).
    struct RestartingOwner {
        mesh: crate::MeshHandle,
        owner: AgentRuntime,
        viewer: Arc<AgentRuntime>,
        session_id: String,
        published: String,
        actor: kameo::actor::ActorRef<SessionActor>,
        first: ConnectedRemoteSession,
        _dirs: (tempfile::TempDir, tempfile::TempDir),
    }

    impl RestartingOwner {
        async fn attached() -> Self {
            use crate::scope::{MeshScopeId, scoped_session};
            use querymt_agent_kernel::session::projection::NewDurableEvent;

            let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
            let (owner, _owner_storage, owner_dir) = handle_with_real_storage().await;
            let (viewer, storage, viewer_dir) = handle_with_real_storage().await;
            viewer.set_mesh(mesh.clone());
            let node_id = mesh.peer_id().to_string();
            let session_id = owner
                .config
                .provider
                .history_store()
                .create_session(Some("owner session".into()), None, None, None)
                .await
                .unwrap()
                .public_id;
            let published = scoped_session(&MeshScopeId::lan_default(), &session_id);
            owner
                .config
                .event_sink
                .journal()
                .append_durable(&NewDurableEvent {
                    session_id: session_id.clone(),
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    session_seq: None,
                    kind: AgentEventKind::PromptReceived {
                        slash_command: None,
                        content: "before owner restart".into(),
                        message_id: None,
                    },
                })
                .await
                .unwrap();
            storage
                .session_store()
                .save_remote_session_bookmark(&test_bookmark(&session_id, &node_id))
                .await
                .unwrap();
            let actor = spawn_on_mesh(&owner.config, &mesh, &session_id).await;
            mesh.register_actor(
                crate::test_helpers::fixtures::gateway_of(&actor),
                published.clone(),
            )
            .await;
            let first = viewer
                .ensure_remote_session_connected(&session_id, None, RemoteConnectReason::Open)
                .await
                .unwrap();
            viewer
                .sync_remote_for_load(&session_id, &first, false)
                .await
                .unwrap();
            Self {
                mesh,
                owner,
                viewer: Arc::new(viewer),
                session_id,
                published,
                actor,
                first,
                _dirs: (owner_dir, viewer_dir),
            }
        }

        /// The owner stops serving the session: the old actor is gone.
        async fn stop_owner_actor(&self) {
            self.mesh.deregister_actor(&self.published);
            self.actor.kill();
            self.actor.wait_for_shutdown().await;
        }

        /// The owner restarts: the old actor is gone and a new one is
        /// published under the session's name.
        async fn restart_owner(&mut self) {
            self.stop_owner_actor().await;
            self.actor = spawn_on_mesh(&self.owner.config, &self.mesh, &self.session_id).await;
            self.mesh
                .register_actor(
                    crate::test_helpers::fixtures::gateway_of(&self.actor),
                    self.published.clone(),
                )
                .await;
        }

        async fn installed(&self) -> crate::attachments::RemoteAttachmentSnapshot {
            self.viewer
                .test_remote_attachment(&self.session_id)
                .await
                .expect("an attachment is installed")
        }

        async fn mark_unverified(&self) {
            let node = self.mesh.peer_id().to_string();
            let marked = self
                .viewer
                .test_mark_remote_attachments_unverified(Some(&node))
                .await;
            assert_eq!(marked, 1);
        }

        async fn emit_on_owner(&self, content: &str) {
            self.owner
                .config
                .emit_event_persisted(
                    &self.session_id,
                    AgentEventKind::PromptReceived {
                        slash_command: None,
                        content: content.into(),
                        message_id: None,
                    },
                )
                .await
                .unwrap();
        }

        async fn clean_up(self) {
            if let Some(attachment) = self
                .viewer
                .test_take_remote_attachment(&self.session_id)
                .await
            {
                crate::attachments::cleanup_installed_remote_attachment(attachment, true).await;
            }
            self.mesh.deregister_actor(&self.published);
            self.actor.kill();
        }
    }

    #[tokio::test]
    async fn mode_change_after_the_owner_restarted() {
        use querymt_agent_kernel::agent::core::AgentMode;
        use querymt_agent_kernel::agent::handle::session_operation::SessionOperation;

        let mut fixture = RestartingOwner::attached().await;
        fixture.restart_owner().await;

        fixture
            .viewer
            .execute_session_operation(
                &fixture.session_id,
                SessionOperation::SetMode,
                |session_ref| Box::pin(session_ref.set_mode(AgentMode::Plan)),
            )
            .await
            .unwrap_or_else(|error| panic!("mode change after owner restart failed: {error:?}"));

        assert_eq!(
            fixture
                .actor
                .ask(querymt_agent_kernel::agent::messages::GetMode)
                .await
                .unwrap(),
            AgentMode::Plan
        );
        assert_ne!(
            fixture.installed().await.attachment_id,
            fixture.first.attachment_id
        );
        fixture.clean_up().await;
    }

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl RestartingOwner {
        /// The viewer is left with the bookmark only, as after an open whose
        /// connect budget ran out: the history is served from the local copy
        /// and no attachment is installed.
        async fn detach_viewer(&self) {
            let attachment = self
                .viewer
                .test_take_remote_attachment(&self.session_id)
                .await
                .expect("an attachment to remove");
            crate::attachments::cleanup_installed_remote_attachment(attachment, true).await;
            assert!(
                self.viewer
                    .registry
                    .lock()
                    .await
                    .get(&self.session_id)
                    .is_none(),
                "the viewer has no session actor registered"
            );
        }
    }

    fn option_value(
        options: &[querymt_agent_core::protocol::SessionConfigOption],
        id: &str,
    ) -> String {
        let options = serde_json::to_value(options).expect("serialize options");
        options
            .as_array()
            .and_then(|list| list.iter().find(|option| option["id"] == id))
            .and_then(|option| option["currentValue"].as_str())
            .unwrap_or_else(|| panic!("option {id} with a value in {options}"))
            .to_string()
    }

    fn config_request(
        fixture: &RestartingOwner,
        config_id: &str,
        value: &str,
    ) -> querymt_agent_core::protocol::SetSessionConfigOptionRequest {
        querymt_agent_core::protocol::SetSessionConfigOptionRequest::new(
            fixture.session_id.clone(),
            config_id.to_string(),
            value,
        )
    }

    /// The session of a bookmark whose open could not reach the owner is
    /// connected by the change itself instead of failing as "unknown session".
    #[tokio::test]
    async fn reasoning_effort_change_on_an_unattached_session() {
        use querymt_agent_kernel::send_agent::SendAgent;

        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;

        let response = SendAgent::set_session_config_option(
            &*fixture.viewer,
            config_request(&fixture, "reasoning_effort", "high"),
        )
        .await
        .unwrap_or_else(|error| panic!("effort change on an unattached session: {error:?}"));

        assert_eq!(
            option_value(&response.config_options, "reasoning_effort"),
            "high",
            "the answer carries the owner's state"
        );
        assert_eq!(
            fixture
                .actor
                .ask(querymt_agent_kernel::agent::messages::GetSessionControl)
                .await
                .unwrap()
                .reasoning_effort,
            Some(querymt::chat::ReasoningEffort::High),
            "the owner applied it"
        );
        fixture.installed().await;
        fixture.clean_up().await;
    }

    async fn owner_model_id(fixture: &RestartingOwner) -> String {
        fixture
            .actor
            .ask(querymt_agent_kernel::agent::messages::GetSessionControl)
            .await
            .unwrap()
            .effective_model
            .model_id
    }

    /// Through `session/set_config_option`, as the app sends it.
    #[tokio::test]
    async fn model_change_on_a_session_opened_while_its_owner_was_unreachable() {
        use querymt_agent_kernel::send_agent::SendAgent;

        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        let model = owner_model_id(&fixture).await;

        let response = SendAgent::set_session_config_option(
            &*fixture.viewer,
            config_request(&fixture, "model", &model),
        )
        .await
        .unwrap_or_else(|error| panic!("model change on an unattached session: {error:?}"));
        assert!(
            !option_value(&response.config_options, "model").is_empty(),
            "the answer carries the owner's model"
        );
        fixture.installed().await;
        fixture.clean_up().await;
    }

    /// `session/set_model` shares the connecting path.
    #[tokio::test]
    async fn model_selection_through_session_set_model_on_an_unattached_session() {
        use querymt_agent_kernel::send_agent::SendAgent;

        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        let model = owner_model_id(&fixture).await;

        SendAgent::set_session_model(
            &*fixture.viewer,
            querymt_agent_core::protocol::SetSessionModelRequest::new(
                fixture.session_id.clone(),
                model.clone(),
            ),
        )
        .await
        .unwrap_or_else(|error| panic!("set_model on an unattached session: {error:?}"));
        fixture.installed().await;
        fixture.clean_up().await;
    }

    /// The answer to a mode change carries the owner's state: the mode just
    /// set and the owner's reasoning effort, read back from no one else.
    #[tokio::test]
    async fn mode_change_answer_reflects_the_owner() {
        use querymt_agent_kernel::send_agent::SendAgent;

        let fixture = RestartingOwner::attached().await;
        fixture
            .actor
            .ask(querymt_agent_kernel::agent::messages::SetReasoningEffort {
                effort: Some(querymt::chat::ReasoningEffort::High),
            })
            .await
            .unwrap();

        let response = SendAgent::set_session_config_option(
            &*fixture.viewer,
            config_request(&fixture, "mode", "review"),
        )
        .await
        .unwrap_or_else(|error| panic!("mode change failed: {error:?}"));

        assert_eq!(option_value(&response.config_options, "mode"), "review");
        assert_eq!(
            option_value(&response.config_options, "reasoning_effort"),
            "high"
        );
        assert!(!option_value(&response.config_options, "model").is_empty());
        fixture.clean_up().await;
    }

    /// A session that is neither registered nor bookmarked is still rejected
    /// as invalid params, not routed anywhere.
    #[tokio::test]
    async fn configuration_change_for_an_unknown_session() {
        use querymt_agent_kernel::send_agent::SendAgent;

        let fixture = RestartingOwner::attached().await;
        let error = SendAgent::set_session_config_option(
            &*fixture.viewer,
            querymt_agent_core::protocol::SetSessionConfigOptionRequest::new(
                "no-such-session",
                "reasoning_effort",
                "high",
            ),
        )
        .await
        .expect_err("an unknown session is refused");
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
        assert_eq!(
            error
                .data
                .as_ref()
                .and_then(|data| data.get("code"))
                .and_then(serde_json::Value::as_str),
            Some("session_not_found"),
            "{error:?}"
        );
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn llm_parameters_on_an_unattached_session() {
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;

        fixture
            .viewer
            .set_llm_config(
                &fixture.session_id,
                LLMParams::new().provider("mock").model("mock-llm-params"),
            )
            .await
            .unwrap_or_else(|error| panic!("llm parameters on an unattached session: {error:?}"));

        let config = fixture
            .actor
            .ask(querymt_agent_kernel::agent::messages::GetLlmConfig)
            .await
            .unwrap()
            .expect("the owner stored a configuration");
        assert_eq!(config.model, "mock-llm-params", "the owner applied it");
        fixture.installed().await;
        fixture.clean_up().await;
    }

    /// Send `method` as the app does and return the response's JSON.
    async fn ext_json(
        fixture: &RestartingOwner,
        method: &str,
        params: serde_json::Value,
    ) -> serde_json::Value {
        use querymt_agent_kernel::send_agent::SendAgent;

        let raw = serde_json::value::RawValue::from_string(params.to_string()).unwrap();
        let response = SendAgent::ext_method(
            &*fixture.viewer,
            querymt_agent_core::protocol::ExtRequest::new(method, raw.into()),
        )
        .await
        .unwrap_or_else(|error| panic!("{method}: {error:?}"));
        serde_json::from_str(response.0.get()).expect("valid JSON")
    }

    /// The owner refuses (it has no snapshot backend): its reason is reported,
    /// not "Session not found".
    #[tokio::test]
    async fn undo_on_an_unattached_session() {
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;

        let response = ext_json(
            &fixture,
            "querymt/session/undo",
            serde_json::json!({"session_id": fixture.session_id, "message_id": "m-1"}),
        )
        .await;

        assert_eq!(response["success"], false, "{response}");
        let message = response["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("No snapshot backend configured"),
            "the owner's refusal is reported: {response}"
        );
        fixture.installed().await;
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn redo_on_an_unattached_session() {
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;

        let response = ext_json(
            &fixture,
            "querymt/session/redo",
            serde_json::json!({"session_id": fixture.session_id}),
        )
        .await;

        assert_eq!(response["success"], false, "{response}");
        let message = response["message"].as_str().unwrap_or_default();
        assert!(
            message.contains("No snapshot backend configured")
                || message.contains("Nothing to redo"),
            "the owner's refusal is reported: {response}"
        );
        fixture.installed().await;
        fixture.clean_up().await;
    }

    /// The owner receives input queued through the Rust API: its event
    /// stream shows the prompt, which only the owner can emit. The Rust API's
    /// `AgentSession::steer` and `queue` (the root's) call
    /// `execute_session_operation(.., SubmitInput { has_key: false }, ..)`
    /// on the viewer; this test makes those calls itself.
    #[tokio::test]
    async fn steering_through_the_agent_api_on_an_unattached_session() {
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_kernel::agent::handle::session_operation::SessionOperation;

        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        let mut owner_events = fixture.owner.config.subscribe_events();

        // Steering needs a run in progress; the owner answers that itself,
        // which proves the call reached it.
        let error = fixture
            .viewer
            .execute_session_operation(
                &fixture.session_id,
                SessionOperation::SubmitInput { has_key: false },
                |session| {
                    let session_id = fixture.session_id.clone();
                    let prompt = vec![querymt_agent_kernel::acp::protocol::ContentBlock::Text(
                        querymt_agent_kernel::acp::protocol::TextContent::new("steer me"),
                    )];
                    Box::pin(async move {
                        session
                            .steer(session_id, "no-such-run".to_string(), prompt)
                            .await
                    })
                },
            )
            .await
            .map_err(|error| anyhow::anyhow!(error.into_acp_error().to_string()))
            .expect_err("the idle owner refuses to steer");
        assert!(
            !error.to_string().contains("unknown session"),
            "the owner answered, not the viewer's registry: {error}"
        );
        fixture.installed().await;

        fixture.detach_viewer().await;
        fixture
            .viewer
            .execute_session_operation(
                &fixture.session_id,
                SessionOperation::SubmitInput { has_key: false },
                |session| {
                    let session_id = fixture.session_id.clone();
                    let prompt = vec![querymt_agent_kernel::acp::protocol::ContentBlock::Text(
                        querymt_agent_kernel::acp::protocol::TextContent::new(
                            "queued through the api",
                        ),
                    )];
                    Box::pin(async move { session.queue(session_id, prompt).await })
                },
            )
            .await
            .map_err(|error| anyhow::anyhow!(error.into_acp_error().to_string()))
            .unwrap();
        let saw_prompt = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let envelope = owner_events.recv().await.expect("owner event stream");
                if envelope.session_id() != fixture.session_id {
                    continue;
                }
                if let AgentEventKind::PromptReceived { content, .. } = envelope.kind()
                    && content.contains("queued through the api")
                {
                    return;
                }
            }
        })
        .await;
        assert!(saw_prompt.is_ok(), "the owner received the queued input");
        fixture.installed().await;
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn owner_still_offline_when_the_model_is_changed() {
        use querymt_agent_kernel::send_agent::SendAgent;

        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        fixture.stop_owner_actor().await;
        let local_copy_before = fixture
            .viewer
            .config
            .provider
            .history_store()
            .get_session_llm_config(&fixture.session_id)
            .await
            .ok()
            .flatten();

        let error = SendAgent::set_session_config_option(
            &*fixture.viewer,
            config_request(&fixture, "model", "mock/mock-model"),
        )
        .await
        .expect_err("the owner does not answer");

        let data = error.data.as_ref().expect("typed error data");
        assert_eq!(data["category"], "remote_session_connect", "{error:?}");
        assert_eq!(data["retriable"], true, "{error:?}");
        let local_copy_after = fixture
            .viewer
            .config
            .provider
            .history_store()
            .get_session_llm_config(&fixture.session_id)
            .await
            .ok()
            .flatten();
        assert!(
            fixture
                .viewer
                .registry
                .lock()
                .await
                .get(&fixture.session_id)
                .is_none(),
            "the change was not carried out on a local actor"
        );
        assert_eq!(
            local_copy_before.map(|config| (config.provider, config.model)),
            local_copy_after.map(|config| (config.provider, config.model)),
            "the local copy's model is unchanged"
        );
        fixture.clean_up().await;
    }

    /// The catalog of a remote session is the remote one (none of this node's
    /// commands) whether or not an attachment is installed. The viewer's own
    /// registry, loaded from its folder at startup, holds `explain`.
    #[tokio::test]
    async fn remote_session_opened_while_its_owner_was_unreachable() {
        use querymt_agent_kernel::extension::scripted_commands_tests::ScriptedCommands;

        fn catalog_names(
            notification: &querymt_agent_core::protocol::SessionNotification,
        ) -> Vec<String> {
            serde_json::to_value(notification).expect("serialize catalog")["update"]
                ["availableCommands"]
                .as_array()
                .expect("availableCommands")
                .iter()
                .map(|command| command["name"].as_str().expect("command name").to_string())
                .collect()
        }

        let fixture = RestartingOwner::attached().await;
        // The viewer's own provider of commands holds `explain`.
        ScriptedCommands::new(&[("explain", "EXPLAIN: $ARGUMENTS")])
            .install_on(&fixture.viewer.config);

        let mut attached = catalog_names(
            &fixture
                .viewer
                .slash_command_catalog(&fixture.session_id)
                .await,
        );
        fixture.detach_viewer().await;
        let mut detached = catalog_names(
            &fixture
                .viewer
                .slash_command_catalog(&fixture.session_id)
                .await,
        );

        assert!(!attached.contains(&"explain".to_string()), "{attached:?}");
        assert!(!detached.contains(&"explain".to_string()), "{detached:?}");
        attached.sort();
        detached.sort();
        assert_eq!(detached, attached, "the same built-ins as while attached");
        assert!(!detached.is_empty(), "built-ins are advertised");
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn first_load_and_resume_discover_the_listed_owner() {
        use crate::scope::{MeshScopeId, scoped_session};
        use crate::test_helpers::fixtures::get_test_mesh;
        use querymt_agent_core::protocol::{LoadSessionRequest, ResumeSessionRequest};
        use querymt_agent_kernel::send_agent::SendAgent;

        let mesh = get_test_mesh().await;
        let (owner, _, _owner_dir) = handle_with_real_storage().await;
        let session_id = owner
            .config
            .provider
            .history_store()
            .create_session(None, None, None, None)
            .await
            .unwrap()
            .public_id;
        let node_id = mesh.peer_id().to_string();
        let published = scoped_session(&MeshScopeId::lan_default(), &session_id);
        let actor = spawn_on_mesh(&owner.config, mesh, &session_id).await;
        mesh.register_actor(
            crate::test_helpers::fixtures::gateway_of(&actor),
            published.clone(),
        )
        .await;

        for resume_first in [false, true] {
            let (viewer, storage, _viewer_dir) = handle_with_real_storage().await;
            viewer.set_mesh(mesh.clone());
            // Same loopback peer as the owner in this fixture; the ACP list
            // feeds the hint in production (covered by the agent tests).
            viewer.remote_state().listed_session_owners.insert(
                session_id.clone(),
                crate::attachments::ListedSessionOwner {
                    node_id: node_id.clone(),
                    cwd: Some("/listed/cwd".into()),
                    title: Some("Listed title".into()),
                },
            );
            let store = storage.session_store();
            assert!(
                store
                    .get_remote_session_bookmark(&session_id)
                    .await
                    .unwrap()
                    .is_none()
            );
            if resume_first {
                SendAgent::resume_session(
                    &viewer,
                    ResumeSessionRequest::new(session_id.clone(), std::path::PathBuf::new()),
                )
                .await
                .unwrap();
                assert!(
                    store
                        .get_remote_session_bookmark(&session_id)
                        .await
                        .unwrap()
                        .is_some()
                );
            }
            let response = SendAgent::load_session(
                &viewer,
                LoadSessionRequest::new(session_id.clone(), std::path::PathBuf::new()),
            )
            .await
            .unwrap();
            assert_eq!(remote_attachment(&response).unwrap()["state"], "attached");
            assert_eq!(response.meta.unwrap()["nodeId"], node_id);
            let bookmark = store
                .get_remote_session_bookmark(&session_id)
                .await
                .unwrap()
                .unwrap();
            assert_eq!(bookmark.node_id, node_id);
            // The DHT attach confirms no metadata; the listed values fill it,
            // so the bookmark fallback listing keeps cwd and title.
            assert_eq!(bookmark.cwd.as_deref(), Some("/listed/cwd"));
            assert_eq!(bookmark.title.as_deref(), Some("Listed title"));
            assert!(store.get_session(&session_id).await.unwrap().is_none());
            viewer
                .detach_remote_session_attachment(&session_id, true)
                .await;
        }
        mesh.deregister_actor(&published);
        actor.kill();
    }

    #[tokio::test]
    async fn first_load_reports_an_unreachable_listed_owner_without_bookmarking_it() {
        use crate::test_helpers::fixtures::{get_test_mesh, random_node_id};
        use querymt_agent_core::protocol::LoadSessionRequest;

        let (viewer, storage, temp) = handle_with_real_storage().await;
        viewer.set_mesh(get_test_mesh().await.clone());
        let id = uuid::Uuid::now_v7().to_string();
        let node_id = random_node_id();
        viewer.remote_state().listed_session_owners.insert(
            id.clone(),
            crate::attachments::ListedSessionOwner {
                node_id: node_id.clone(),
                cwd: None,
                title: None,
            },
        );
        let request = LoadSessionRequest::new(id.clone(), temp.path().to_owned());
        let error = viewer.load_session(request.clone()).await.unwrap_err();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INTERNAL_ERROR);
        assert!(error.message.contains("is unavailable"), "{error:?}");
        let data = error.data.unwrap();
        assert_eq!(data["sessionId"], id);
        assert_eq!(data["node_id"], node_id);
        assert!(
            storage
                .session_store()
                .get_remote_session_bookmark(&id)
                .await
                .unwrap()
                .is_none()
        );

        let error = viewer.load_session(request).await.unwrap_err();
        let data = error.data.unwrap();
        assert_eq!(data["code"], "remote_connect_cooling_down");
        assert_eq!(data["sessionId"], id);
    }

    #[tokio::test]
    async fn first_load_distinguishes_lookup_timeout_from_an_unknown_id() {
        use crate::test_helpers::fixtures::get_test_mesh;
        use querymt_agent_core::protocol::LoadSessionRequest;
        use std::sync::atomic::{AtomicBool, Ordering};

        let (viewer, _, temp) = handle_with_real_storage().await;
        viewer.set_mesh(get_test_mesh().await.clone());
        let id = uuid::Uuid::now_v7().to_string();
        let request = LoadSessionRequest::new(id.clone(), temp.path().to_owned());
        let missing = viewer.load_session(request.clone()).await.unwrap_err();
        assert_eq!(
            missing.code,
            agent_client_protocol::ErrorCode::RESOURCE_NOT_FOUND,
            "{missing:?}"
        );
        assert!(missing.message.contains("reachable mesh peer"));
        assert_eq!(missing.data.unwrap()["sessionId"], id);

        let reached = Arc::new(AtomicBool::new(false));
        let timed_out = STALL_DIRECTORY_LOOKUP
            .scope(reached.clone(), viewer.load_session(request))
            .await
            .unwrap_err();
        assert!(reached.load(Ordering::SeqCst));
        assert_eq!(
            timed_out.code,
            agent_client_protocol::ErrorCode::INTERNAL_ERROR
        );
        assert!(timed_out.message.contains("lookup timed out"));
        assert_eq!(timed_out.data.unwrap()["sessionId"], id);
    }

    /// The directory lookup never completes; the open still attaches, through
    /// the owner's node manager, within the open budget.
    #[tokio::test]
    async fn slow_directory_lookup_on_open() {
        use crate::scope::{MeshScopeId, scoped_node_manager_for_peer};
        use crate::test_helpers::fixtures::{NodeManagerFixture, get_test_mesh};
        use std::sync::atomic::{AtomicBool, Ordering};

        let mesh = get_test_mesh().await;
        let owner = NodeManagerFixture::new_with_mesh().await;
        let (viewer, storage, _dir) = handle_with_real_storage().await;
        viewer.set_mesh(mesh.clone());
        let node_id = mesh.peer_id().to_string();
        let manager_name = scoped_node_manager_for_peer(&MeshScopeId::lan_default(), &node_id);
        mesh.register_actor(owner.actor_ref.clone(), manager_name.clone())
            .await;
        // Persisted on the owner, published nowhere: only the resume serves it.
        let session_id = owner
            .config
            .provider
            .history_store()
            .create_session(Some("owner session".into()), None, None, None)
            .await
            .unwrap()
            .public_id;
        storage
            .session_store()
            .save_remote_session_bookmark(&test_bookmark(&session_id, &node_id))
            .await
            .unwrap();

        let reached = Arc::new(AtomicBool::new(false));
        let started = Instant::now();
        let connected = STALL_DIRECTORY_LOOKUP
            .scope(
                reached.clone(),
                viewer.ensure_remote_session_connected(
                    &session_id,
                    None,
                    RemoteConnectReason::Open,
                ),
            )
            .await
            .expect("the open resumes the session after the lookup share");

        assert!(reached.load(Ordering::SeqCst), "the lookup was stalled");
        assert_eq!(connected.outcome, RemoteConnectOutcome::Resumed);
        assert!(
            started.elapsed() < RemoteConnectReason::Open.connect_budget(),
            "attached within the open budget"
        );
        assert!(
            viewer.test_remote_attachment(&session_id).await.is_some(),
            "an attachment is installed"
        );
        if let Some(attachment) = viewer.test_take_remote_attachment(&session_id).await {
            crate::attachments::cleanup_installed_remote_attachment(attachment, true).await;
        }
        mesh.deregister_actor(&manager_name);
    }

    use querymt_agent_services::test_helpers::warn_capture::WarnEvents;

    #[tokio::test]
    async fn owner_unreachable_on_open() {
        use querymt_agent_kernel::send_agent::SendAgent;

        let warnings = WarnEvents::default();
        let _subscriber = warnings.install();
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        fixture.stop_owner_actor().await;

        // A windowed load is served from the local journal when the owner
        // cannot be reached.
        let mut meta = serde_json::Map::new();
        meta.insert(
            querymt_agent_core::meta::QUERYMT_META_NAMESPACE.into(),
            serde_json::json!({ "loadWindow": {} }),
        );
        let request = querymt_agent_core::protocol::LoadSessionRequest::new(
            fixture.session_id.clone(),
            std::path::PathBuf::new(),
        )
        .meta(meta);
        SendAgent::load_session(&*fixture.viewer, request)
            .await
            .expect("the load is served from the local copy");

        let recorded = warnings.events();
        let serving: Vec<_> = recorded
            .iter()
            .filter(|fields| {
                fields
                    .get("message")
                    .is_some_and(|message| message.contains("owner unreachable on open"))
            })
            .collect();
        assert_eq!(serving.len(), 1, "one warning: {recorded:?}");
        let fields = serving[0];
        assert!(
            fields
                .get("session_id")
                .is_some_and(|value| value.contains(&fixture.session_id)),
            "{fields:?}"
        );
        assert!(
            fields
                .get("node_id")
                .is_some_and(|value| value.contains(&fixture.mesh.peer_id().to_string())),
            "{fields:?}"
        );
        assert!(fields.contains_key("error"), "{fields:?}");
        fixture.clean_up().await;
    }

    // ── Attachment state of a load, last-known options ──────────────────

    async fn load_response(
        fixture: &RestartingOwner,
    ) -> querymt_agent_core::protocol::LoadSessionResponse {
        use querymt_agent_kernel::send_agent::SendAgent;
        SendAgent::load_session(
            &*fixture.viewer,
            querymt_agent_core::protocol::LoadSessionRequest::new(
                fixture.session_id.clone(),
                std::path::PathBuf::new(),
            ),
        )
        .await
        .unwrap_or_else(|error| panic!("load of the remote session failed: {error:?}"))
    }

    /// `_meta.querymt.remoteAttachment` of a load response.
    fn remote_attachment(
        response: &querymt_agent_core::protocol::LoadSessionResponse,
    ) -> Option<serde_json::Value> {
        response
            .meta
            .as_ref()?
            .get(querymt_agent_core::meta::QUERYMT_META_NAMESPACE)?
            .get("remoteAttachment")
            .cloned()
    }

    #[tokio::test]
    async fn load_of_a_reachable_remote_session_reports_attached() {
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;

        let response = load_response(&fixture).await;

        let state = remote_attachment(&response).expect("a remote load reports its attachment");
        assert_eq!(state["state"], "attached", "{state}");
        assert_eq!(state["nodeId"], fixture.mesh.peer_id().to_string());
        assert_eq!(state["nodeLabel"], "test-node");
        assert!(state.get("reason").is_none() && state.get("retryAfterMs").is_none());
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn load_with_the_owner_unreachable_reports_detached() {
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        fixture.stop_owner_actor().await;

        let response = load_response(&fixture).await;

        let state = remote_attachment(&response).expect("a remote load reports its attachment");
        assert_eq!(state["state"], "detached", "{state}");
        assert_eq!(state["reason"], "owner_unreachable");
        assert_eq!(state["nodeId"], fixture.mesh.peer_id().to_string());
        let snapshot = &response.meta.as_ref().unwrap()
            [querymt_agent_protocol_types::names::SESSION_LOAD_SNAPSHOT_RESPONSE_KEY];
        assert_eq!(snapshot["history"]["stale"], true, "{snapshot}");
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn load_during_a_connect_cooldown_reports_when_to_retry() {
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        fixture.stop_owner_actor().await;
        load_response(&fixture).await;

        let response = load_response(&fixture).await;

        let state = remote_attachment(&response).expect("a remote load reports its attachment");
        assert_eq!(state["state"], "detached", "{state}");
        assert!(
            state["retryAfterMs"].as_u64().is_some_and(|ms| ms > 0),
            "{state}"
        );
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn local_session_wins_over_a_listed_owner_but_not_over_a_bookmark() {
        use crate::test_helpers::fixtures::{get_test_mesh, random_node_id};
        use querymt_agent_kernel::session::domain_schedule::ScheduleOrigin;

        let (handle, storage, tmp) = handle_with_real_storage().await;
        handle.set_mesh(get_test_mesh().await.clone());
        let advertised_owner = random_node_id();
        let session = handle
            .config
            .provider
            .create_peer_session(
                ScheduleOrigin::Peer {
                    host: "owner".into(),
                    peer: "creator".into(),
                },
                &handle.config.execution_config_snapshot(),
            )
            .await
            .unwrap();
        let session_id = &session.session().public_id;
        handle.remote_state().listed_session_owners.insert(
            session_id.clone(),
            crate::attachments::ListedSessionOwner {
                node_id: advertised_owner.clone(),
                cwd: None,
                title: None,
            },
        );
        let request = querymt_agent_core::protocol::LoadSessionRequest::new(
            session_id.clone(),
            tmp.path().to_owned(),
        );
        let response = handle.load_session(request.clone()).await.unwrap();
        assert!(remote_attachment(&response).is_none());

        storage
            .session_store()
            .save_remote_session_bookmark(&test_bookmark(session_id, &advertised_owner))
            .await
            .unwrap();
        let error = handle.load_session(request).await.unwrap_err();
        assert_eq!(error.code, agent_client_protocol::ErrorCode::INVALID_PARAMS);
        assert_eq!(
            error.data.unwrap()["message"],
            "Session ID exists both locally and remotely"
        );
    }

    #[expect(
        clippy::multiple_inherent_impl,
        reason = "baseline debt; split, do not copy"
    )]
    impl RestartingOwner {
        /// The owner records a configuration and a model change, and the
        /// viewer's local copy takes them over.
        async fn record_owner_config(&self) {
            for kind in [
                AgentEventKind::SessionConfigChanged {
                    mode: querymt_agent_kernel::agent::core::AgentMode::Plan,
                    reasoning_effort: Some("high".into()),
                    reasoning_effort_levels: None,
                },
                AgentEventKind::ProviderChanged {
                    provider: "anthropic".into(),
                    model: "claude-sonnet-4".into(),
                    config_id: 1,
                    context_limit: None,
                    provider_node_id: Some("nas".into()),
                    model_id: None,
                },
            ] {
                self.owner
                    .config
                    .emit_event_persisted(&self.session_id, kind)
                    .await
                    .unwrap();
            }
            // Only a reused attachment pulls the owner's new events on a
            // sync: for the fresh `first` attachment the sync just waits on a
            // backfill that is already done, and the events would arrive
            // through the live relay, racing the detach that follows.
            let connected = self
                .viewer
                .ensure_remote_session_connected(&self.session_id, None, RemoteConnectReason::Open)
                .await
                .unwrap();
            assert_eq!(connected.outcome, RemoteConnectOutcome::Reused);
            self.viewer
                .sync_remote_for_load(&self.session_id, &connected, false)
                .await
                .unwrap();
        }
    }

    #[tokio::test]
    async fn detached_load_shows_the_last_model() {
        let fixture = RestartingOwner::attached().await;
        fixture.record_owner_config().await;
        fixture.detach_viewer().await;
        fixture.stop_owner_actor().await;

        let response = load_response(&fixture).await;
        let config = response.config_options.clone().unwrap_or_default();

        assert_eq!(remote_attachment(&response).unwrap()["state"], "detached");
        assert_eq!(option_value(&config, "mode"), "plan");
        assert_eq!(option_value(&config, "reasoning_effort"), "high");
        assert_eq!(option_value(&config, "model"), "anthropic/claude-sonnet-4");
        let options = serde_json::to_value(&config).unwrap();
        let model = options
            .as_array()
            .and_then(|list| list.iter().find(|option| option["id"] == "model"))
            .unwrap();
        assert_eq!(model["_meta"]["querymt"]["modelEntry"]["node_id"], "nas");
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn detached_load_without_recorded_configuration() {
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        fixture.stop_owner_actor().await;

        let response = load_response(&fixture).await;

        assert_eq!(remote_attachment(&response).unwrap()["state"], "detached");
        assert!(
            response
                .config_options
                .is_none_or(|options| options.is_empty())
        );
        fixture.clean_up().await;
    }

    /// The attachment is installed but the owner fails the history request,
    /// so the transcript is the local copy: the load is attached and stale.
    #[tokio::test]
    async fn history_sync_fails_on_a_working_attachment() {
        use std::sync::atomic::{AtomicUsize, Ordering};

        let fixture = RestartingOwner::attached().await;
        let attempts = Arc::new(AtomicUsize::new(0));

        let response = FAIL_HISTORY_SYNC
            .scope(attempts.clone(), load_response(&fixture))
            .await;

        assert!(
            attempts.load(Ordering::SeqCst) >= 1,
            "the history sync was attempted"
        );
        let state = remote_attachment(&response).expect("a remote load reports its attachment");
        assert_eq!(state["state"], "attached", "{state}");
        let snapshot = &response.meta.as_ref().unwrap()
            [querymt_agent_protocol_types::names::SESSION_LOAD_SNAPSHOT_RESPONSE_KEY];
        assert_eq!(snapshot["history"]["stale"], true, "{snapshot}");
        fixture.installed().await;
        fixture.clean_up().await;
    }

    /// `_querymt/remote/attachSession` over the extension dispatcher.
    async fn attach_session(fixture: &RestartingOwner) -> serde_json::Value {
        let params = serde_json::json!({
            "session_id": fixture.session_id,
            "node_id": fixture.mesh.peer_id().to_string(),
        });
        let request = ExtRequest::new(
            "querymt/remote/attachSession",
            Arc::from(serde_json::value::RawValue::from_string(params.to_string()).unwrap()),
        );
        let response = fixture
            .viewer
            .ext_method(request)
            .await
            .unwrap_or_else(|error| panic!("attachSession failed: {error:?}"));
        serde_json::from_str(response.0.get()).expect("attachSession answers JSON")
    }

    #[tokio::test]
    async fn attach_while_the_owner_is_still_unreachable() {
        let fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        fixture.stop_owner_actor().await;

        let info = attach_session(&fixture).await;

        assert_eq!(info["attached"], false, "{info}");
        assert!(
            fixture
                .viewer
                .registry
                .lock()
                .await
                .get(&fixture.session_id)
                .is_none(),
            "no attachment is installed"
        );
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn attach_after_the_owner_is_back() {
        let mut fixture = RestartingOwner::attached().await;
        fixture.detach_viewer().await;
        fixture.stop_owner_actor().await;
        let detached = load_response(&fixture).await;
        assert_eq!(remote_attachment(&detached).unwrap()["state"], "detached");

        fixture.restart_owner().await;
        // The failed open started a cooldown; the test does not wait it out.
        fixture
            .viewer
            .remote_state()
            .connect_cooldowns
            .lock()
            .clear();
        let info = attach_session(&fixture).await;

        assert_eq!(info["attached"], true, "{info}");
        let options = info["config_options"].as_array().expect("options");
        for id in ["mode", "reasoning_effort", "model"] {
            assert!(
                options.iter().any(|option| option["id"] == id),
                "option {id} in {info}"
            );
        }
        fixture.installed().await;
        fixture.clean_up().await;
    }

    /// The owner's actor is gone and no replacement can be made (the owner
    /// publishes nothing under the session's name): the error of the failed
    /// replacement is returned and the operation is not repeated. A durable
    /// "session not found on host" answer needs the owner's node manager and is
    /// covered with the resume stage.
    #[tokio::test]
    async fn failed_replacement_is_returned_without_a_repeat() {
        use querymt_agent_kernel::agent::core::AgentMode;
        use querymt_agent_kernel::agent::handle::session_operation::{
            SessionOperation, SessionOperationError,
        };
        use std::sync::atomic::{AtomicUsize, Ordering};

        let fixture = RestartingOwner::attached().await;
        fixture.stop_owner_actor().await;

        let attempts = AtomicUsize::new(0);
        let result = fixture
            .viewer
            .execute_session_operation(
                &fixture.session_id,
                SessionOperation::SetMode,
                |session_ref| {
                    attempts.fetch_add(1, Ordering::SeqCst);
                    Box::pin(session_ref.set_mode(AgentMode::Plan))
                },
            )
            .await;
        assert!(
            matches!(result, Err(SessionOperationError::Connect(_))),
            "the error of the failed replacement is returned: {result:?}"
        );
        assert_eq!(
            attempts.load(Ordering::SeqCst),
            1,
            "no repeat without a replacement"
        );
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn attachment_not_used_after_the_outage() {
        let fixture = RestartingOwner::attached().await;
        let (events, rx) = tokio::sync::broadcast::channel(8);
        fixture
            .viewer
            .remote_state()
            .attachment_watch_started
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let watch = tokio::spawn(crate::handle::remote_mesh::watch_attachments(
            rx,
            fixture.viewer.registry.clone(),
            fixture.viewer.remote_state().clone(),
        ));
        // Another peer's connection ending changes nothing: events are
        // handled in order, so once the owner's is seen the first was too.
        events
            .send(crate::mesh::PeerEvent::Expired(libp2p::PeerId::random()))
            .unwrap();
        events
            .send(crate::mesh::PeerEvent::Expired(*fixture.mesh.peer_id()))
            .unwrap();
        tokio::time::timeout(Duration::from_secs(3), async {
            while !fixture.installed().await.unverified {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the attachment is marked unverified");
        let installed = fixture.installed().await;
        assert_eq!(installed.attachment_id, fixture.first.attachment_id);
        assert!(installed.unverified);
        assert_eq!(
            installed.outages, 1,
            "only the owner's connection loss was counted"
        );
        watch.abort();
        fixture.clean_up().await;
    }

    /// An unverified attachment whose session stopped on the owner: the owner
    /// answers "actor not running" and the attaching agent replaces it.
    #[tokio::test]
    async fn attachment_check_after_the_session_stopped() {
        let mut fixture = RestartingOwner::attached().await;
        let installed = fixture.installed().await;
        fixture.mark_unverified().await;
        let snapshot = fixture.installed().await;
        assert!(snapshot.unverified);

        // The session stops; the owner has not withdrawn its routes.
        fixture.stop_owner_actor().await;
        let error = snapshot
            .remote
            .verify_attachment(installed.attachment_id, installed.relay_dht_name.clone())
            .await
            .unwrap_err();
        let failure = error.transport_failure().expect("a typed refusal");
        assert_eq!(
            failure.kind,
            querymt_remote::RemoteTransportFailureKind::ActorUnavailable
        );
        assert!(failure.proven_not_delivered());

        let keep = fixture
            .viewer
            .verify_reused_attachment(
                &fixture.session_id,
                &snapshot.session_ref,
                &snapshot,
                RemoteConnectReason::Open,
                tokio::time::Instant::now() + Duration::from_secs(5),
            )
            .await
            .expect("the check answers");
        assert!(!keep, "the attachment is replaced");

        // The full reconnect: the owner serves the session again, and the
        // attaching agent replaces the attachment it could not verify.
        fixture.restart_owner().await;
        let connected = fixture
            .viewer
            .ensure_remote_session_connected(&fixture.session_id, None, RemoteConnectReason::Open)
            .await
            .unwrap();
        assert_ne!(connected.outcome, RemoteConnectOutcome::Reused);
        assert_ne!(connected.attachment_id, installed.attachment_id);
        assert_eq!(
            fixture.installed().await.attachment_id,
            connected.attachment_id
        );
        fixture.clean_up().await;
    }

    /// Loads `session_id` on `owner` as a node does (materialize, register,
    /// finalize). A node in a mesh serves it through a gateway.
    async fn load_on_owner(
        owner: &AgentRuntime,
        session_id: &str,
    ) -> kameo::actor::ActorRef<SessionActor> {
        use querymt_agent_kernel::agent::session_materializer::PreparedSessionResult;
        let PreparedSessionResult::Prepared(prepared) = owner
            .session_materializer
            .prepare_resume_session(
                querymt_agent_core::protocol::ResumeSessionRequest::new(
                    querymt_agent_core::protocol::SessionId::from(session_id.to_owned()),
                    std::path::PathBuf::new(),
                ),
                Some(&owner.registry),
            )
            .await
            .unwrap()
        else {
            panic!("the session is prepared on its owner");
        };
        querymt_agent_kernel::agent::session_registry::register_prepared_session(
            &owner.registry,
            &prepared,
        )
        .await;
        owner
            .session_materializer
            .finalize_session(&prepared)
            .await
            .unwrap();
        prepared.actor_ref.clone()
    }

    /// Waits until `session_id` is found on the mesh under the gateway
    /// `gateway`.
    async fn wait_for_lookup(
        mesh: &crate::MeshHandle,
        session_id: &str,
        node_id: &str,
        gateway: kameo::actor::ActorId,
    ) {
        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let Ok(Some((found, _))) =
                    AgentRuntime::lookup_remote_session_actor(mesh, session_id, Some(node_id)).await
                    && found.id() == gateway
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the session is published under its gateway");
    }

    /// Session loaded again on the owner, as the attaching agent sees it: the
    /// reference from before the unload is refused as "actor not running", not
    /// delivered, and the attachment is replaced once.
    #[tokio::test]
    async fn session_loaded_again_on_the_owner_replaces_the_attachment_once() {
        let mesh = crate::test_helpers::fixtures::get_test_mesh().await.clone();
        let (owner, _owner_storage, _owner_dir) = handle_with_real_storage().await;
        let (viewer, storage, _viewer_dir) = handle_with_real_storage().await;
        owner.set_mesh(mesh.clone());
        viewer.set_mesh(mesh.clone());
        let node_id = mesh.peer_id().to_string();
        let session_id = owner
            .config
            .provider
            .history_store()
            .create_session(Some("owner session".into()), None, None, None)
            .await
            .unwrap()
            .public_id;
        storage
            .session_store()
            .save_remote_session_bookmark(&test_bookmark(&session_id, &node_id))
            .await
            .unwrap();

        let actor = load_on_owner(&owner, &session_id).await;
        let before = owner
            .session_gateway_id(&session_id)
            .await
            .expect("the loaded session has a gateway");
        wait_for_lookup(&mesh, &session_id, &node_id, before).await;
        let first = viewer
            .ensure_remote_session_connected(&session_id, None, RemoteConnectReason::Open)
            .await
            .unwrap();
        first.session_ref.get_mode().await.unwrap();

        // Unload, then load again on the owner.
        owner
            .registry
            .lock()
            .await
            .remove_local_if_same_actor(&session_id, actor.id());
        actor.kill();
        actor.wait_for_shutdown().await;
        load_on_owner(&owner, &session_id).await;
        let after = owner
            .session_gateway_id(&session_id)
            .await
            .expect("the reloaded session has a gateway");
        assert_ne!(before, after);
        wait_for_lookup(&mesh, &session_id, &node_id, after).await;

        // The reference from before the unload.
        let error = first.session_ref.get_mode().await.unwrap_err();
        let failure = error.transport_failure().expect("a typed refusal");
        assert_eq!(
            failure.kind,
            querymt_remote::RemoteTransportFailureKind::ActorUnavailable
        );
        assert!(failure.proven_not_delivered(), "{error:?}");

        // Two callers that saw the failure: the attachment is replaced once.
        let replaced = viewer
            .replace_failed_remote_attachment(&session_id, first.attachment_id, None, false, None)
            .await
            .unwrap();
        assert_ne!(replaced.attachment_id, first.attachment_id);
        replaced.session_ref.get_mode().await.unwrap();
        let again = viewer
            .replace_failed_remote_attachment(&session_id, first.attachment_id, None, false, None)
            .await
            .unwrap();
        assert_eq!(again.attachment_id, replaced.attachment_id);
        assert_eq!(again.outcome, RemoteConnectOutcome::Reused);

        if let Some(attachment) = viewer.test_take_remote_attachment(&session_id).await {
            crate::attachments::cleanup_installed_remote_attachment(attachment, true).await;
        }
        owner.clear_mesh();
    }

    #[tokio::test]
    async fn owner_restarted_while_a_session_was_attached() {
        let mut fixture = RestartingOwner::attached().await;
        let mut live = fixture.viewer.config.event_sink.fanout().subscribe();
        fixture.mark_unverified().await;
        fixture.restart_owner().await;
        fixture.emit_on_owner("after owner restart").await;

        let connected = fixture
            .viewer
            .ensure_remote_session_connected(&fixture.session_id, None, RemoteConnectReason::Open)
            .await
            .unwrap();
        assert_ne!(connected.outcome, RemoteConnectOutcome::Reused);
        assert_ne!(connected.attachment_id, fixture.first.attachment_id);
        let (snapshot, (), ()) = fixture
            .viewer
            .load_connected_remote_session(
                &fixture.session_id,
                connected,
                None,
                || async {},
                || async { Ok::<(), agent_client_protocol::Error>(()) },
            )
            .await
            .unwrap_or_else(|error| panic!("load after owner restart failed: {error:?}"));
        let text = snapshot.to_string();
        assert!(text.contains("before owner restart"));
        assert!(
            text.contains("after owner restart"),
            "events produced after the restart are loaded"
        );

        fixture.emit_on_owner("live after replacement").await;
        let delivered = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = live.recv().await.unwrap();
                if matches!(
                    event.kind(),
                    AgentEventKind::PromptReceived { content, .. } if content == "live after replacement"
                ) {
                    break;
                }
            }
        })
        .await;
        assert!(
            delivered.is_ok(),
            "later events reach connected clients as live updates"
        );
        fixture.clean_up().await;
    }

    #[tokio::test]
    async fn connection_lost_while_the_owner_kept_running() {
        let fixture = RestartingOwner::attached().await;
        fixture.mark_unverified().await;
        let probe = querymt_agent_kernel::agent::load_telemetry::LoadProbe::start();

        let connected = fixture
            .viewer
            .ensure_remote_session_connected(&fixture.session_id, None, RemoteConnectReason::Open)
            .await
            .unwrap();
        assert_eq!(connected.outcome, RemoteConnectOutcome::Reused);
        assert_eq!(connected.attachment_id, fixture.first.attachment_id);
        let installed = fixture.installed().await;
        assert!(
            !installed.unverified,
            "a verified attachment is not checked again"
        );
        fixture
            .viewer
            .sync_remote_for_load(&fixture.session_id, &connected, false)
            .await
            .unwrap();
        let (requests, events) = probe.mesh_delta();
        assert_eq!(requests, 1, "one history request: the incremental sync");
        assert_eq!(events, 0, "no history crosses the mesh again");
        fixture.clean_up().await;
    }

    /// The gateway's attachment check and unsubscription (task 4.4), on the
    /// restarting-owner fixture.
    mod session_gateway {
        use super::*;

        /// A message id of the session wire before this change.
        #[derive(serde::Deserialize)]
        struct OldGetMode {}

        impl kameo::remote::RemoteMessage<OldGetMode> for crate::session_gateway::SessionGateway {
            const REMOTE_ID: &'static str = "querymt::GetMode";
        }

        #[tokio::test]
        async fn newer_attaching_agent_older_owner() {
            use crate::session_gateway::SessionGateway;
            use querymt_remote::mesh_ingress::InboundAccess;

            let fixture = RestartingOwner::attached().await;
            let first = fixture.first.attachment_id;
            // The owner serves its session under the ids of the older build only.
            let gateway = crate::test_helpers::fixtures::gateway_of(&fixture.actor);
            let router = fixture.mesh.inbound_router();
            router.withdraw_actor(gateway.id());
            router.register::<SessionGateway, OldGetMode, (), (), _, _>(
                gateway.id(),
                InboundAccess::Full,
                |_, _| async { Ok::<(), ()>(()) },
            );
            fixture.mark_unverified().await;

            let error = fixture
                .viewer
                .ensure_remote_session_connected(
                    &fixture.session_id,
                    None,
                    RemoteConnectReason::Open,
                )
                .await
                .expect_err("an owner on an incompatible build cannot be attached");
            assert_eq!(error.code(), "remote_upgrade_required", "{error:?}");
            assert!(!error.is_retriable());
            assert!(!error.owner_unreachable());
            // The attachment was not replaced because of it.
            assert_eq!(fixture.installed().await.attachment_id, first);
            fixture.clean_up().await;
        }

        #[tokio::test]
        async fn verify_attachment_reports_live_and_ended_delivery() {
            let fixture = RestartingOwner::attached().await;
            let installed = fixture.installed().await;
            let session_ref = installed.remote.clone();
            let name = installed.relay_dht_name.clone();

            let live = session_ref
                .verify_attachment(installed.attachment_id, name.clone())
                .await
                .unwrap();
            assert!(live.subscribed);
            let other_name = session_ref
                .verify_attachment(installed.attachment_id, "other-name".into())
                .await
                .unwrap();
            assert!(!other_name.subscribed, "the relay name must match");
            let other_relay = session_ref
                .verify_attachment(installed.attachment_id + 1, name.clone())
                .await
                .unwrap();
            assert!(!other_relay.subscribed);

            session_ref
                .unsubscribe_events(installed.attachment_id, name.clone())
                .await
                .unwrap();
            let ended = session_ref
                .verify_attachment(installed.attachment_id, name)
                .await
                .unwrap();
            assert!(!ended.subscribed, "an unsubscribed relay is not live");
            fixture.clean_up().await;
        }

        #[tokio::test]
        #[expect(
            clippy::excessive_nesting,
            reason = "baseline debt; split, do not copy"
        )]
        async fn owner_stopped_delivering_events_during_the_outage() {
            let fixture = RestartingOwner::attached().await;
            let mut live = fixture.viewer.config.event_sink.fanout().subscribe();
            let installed = fixture.installed().await;
            // The owner ended this attachment's delivery but still serves the session.
            installed
                .remote
                .unsubscribe_events(installed.attachment_id, installed.relay_dht_name.clone())
                .await
                .unwrap();
            fixture.mark_unverified().await;

            let connected = fixture
                .viewer
                .ensure_remote_session_connected(
                    &fixture.session_id,
                    None,
                    RemoteConnectReason::Open,
                )
                .await
                .unwrap();
            assert_ne!(connected.attachment_id, fixture.first.attachment_id);

            fixture.emit_on_owner("live after replacement").await;
            let delivered = tokio::time::timeout(Duration::from_secs(3), async {
            loop {
                let event = live.recv().await.unwrap();
                if matches!(
                    event.kind(),
                    AgentEventKind::PromptReceived { content, .. } if content == "live after replacement"
                ) {
                    break;
                }
            }
        })
        .await;
            assert!(
                delivered.is_ok(),
                "later events reach connected clients as live updates"
            );
            fixture.clean_up().await;
        }
    }

    #[tokio::test]
    async fn conflicting_node_hint_cannot_change_bookmark() {
        let (handle, storage, _tmp) = handle_with_real_storage().await;
        let bookmark = test_bookmark("owner-check", "owner");
        storage
            .session_store()
            .save_remote_session_bookmark(&bookmark)
            .await
            .unwrap();
        let error = handle
            .ensure_remote_session_connected(
                "owner-check",
                Some("other"),
                RemoteConnectReason::Open,
            )
            .await
            .unwrap_err();
        assert_eq!(error.code(), "session_location_conflict");
        assert_eq!(
            storage
                .session_store()
                .get_remote_session_bookmark("owner-check")
                .await
                .unwrap(),
            Some(bookmark)
        );
    }

    // ── Coordinator error-path tests (no mesh) ──────────────────────────

    #[tokio::test]
    async fn owner_acp_loads_cold_peer_session_with_local_cwd() {
        use querymt_agent_kernel::session::domain_schedule::ScheduleOrigin;

        let (handle, storage, tmp) = handle_with_real_storage().await;
        let origin = ScheduleOrigin::Peer {
            host: "owner".into(),
            peer: "creator".into(),
        };
        let session = handle
            .config
            .provider
            .create_peer_session(origin.clone(), &handle.config.execution_config_snapshot())
            .await
            .unwrap();
        let session_id = &session.session().public_id;
        let request = || {
            querymt_agent_core::protocol::LoadSessionRequest::new(
                session_id.clone(),
                tmp.path().to_owned(),
            )
        };
        let Err(error) = handle
            .session_materializer
            .prepare_peer_load_session(request(), &handle.registry)
            .await
        else {
            panic!("a peer cannot cold-load a confined session with a workspace");
        };
        assert_eq!(error.data.unwrap()["code"], "mesh_access_denied");

        handle.load_session(request()).await.unwrap();
        assert_eq!(
            storage
                .session_store()
                .peer_session_origin(session_id)
                .await
                .unwrap(),
            Some(origin),
        );
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connect_without_hint_or_bookmark_is_bookmark_missing() {
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        let err = handle
            .ensure_remote_session_connected("missing-session", None, RemoteConnectReason::Open)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "session_bookmark_missing");
        assert!(!err.is_retriable());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connect_without_mesh_is_typed_node_unavailable_and_preserves_bookmark() {
        let (handle, storage, _tmp) = handle_with_real_storage().await;
        let store = storage.session_store();
        let bookmark = test_bookmark("remote-sess-1", "node-abc");
        store
            .save_remote_session_bookmark(&bookmark)
            .await
            .expect("save bookmark");

        let err = handle
            .ensure_remote_session_connected("remote-sess-1", None, RemoteConnectReason::Open)
            .await
            .unwrap_err();
        assert_eq!(err.code(), "remote_node_unavailable");
        assert!(err.is_retriable());

        // The durable identity survives every connect failure.
        let stored = store
            .get_remote_session_bookmark("remote-sess-1")
            .await
            .expect("lookup")
            .expect("bookmark preserved");
        assert_eq!(stored, bookmark);
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connect_refuses_to_replace_local_actor_registration() {
        let (handle, _storage, _tmp) = handle_with_real_storage().await;
        let session_id = "occupied-session";
        let actor = SessionActor::new(
            handle.config.clone(),
            session_id.to_string(),
            SessionRuntime::new(
                None,
                std::collections::HashMap::new(),
                querymt_agent_kernel::agent::core::McpToolState::empty(),
            ),
        );
        let actor_ref = SessionActor::spawn(actor);
        handle.registry.lock().await.insert(
            session_id.to_string(),
            querymt_agent_kernel::agent::local_endpoint::test_endpoint(actor_ref, &handle.config),
        );

        let err = handle
            .ensure_remote_session_connected(
                session_id,
                Some("node-abc"),
                RemoteConnectReason::Open,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "session_location_conflict");
        // The local registration is untouched.
        assert!(handle.registry.lock().await.get(session_id).is_some());
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn connect_refuses_local_row_bookmark_conflict() {
        let (handle, storage, _tmp) = handle_with_real_storage().await;
        let store = storage.session_store();
        let session = store
            .create_session(None, None, None, None)
            .await
            .expect("create local session");

        store
            .save_remote_session_bookmark(&test_bookmark(&session.public_id, "node-abc"))
            .await
            .expect("save conflicting bookmark");
        let err = handle
            .ensure_remote_session_connected(
                &session.public_id,
                Some("node-abc"),
                RemoteConnectReason::Open,
            )
            .await
            .unwrap_err();
        assert_eq!(err.code(), "session_location_conflict");
    }
}
