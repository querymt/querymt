use crate::roster::{AgentRoster, MemberAgent};
use log::{debug, error, warn};
use querymt::chat::{ChatRole, ReasoningEffort};
use querymt_agent_core::events::{AgentEventKind, EventEnvelope, RunOutcome};
use querymt_agent_core::model::{AgentMessage, MessagePart};
use querymt_agent_kernel::acp::protocol::{ContentBlock, PromptRequest, TextContent};
use querymt_agent_kernel::agent::session_actor::TurnAuthority;
use querymt_agent_kernel::extension::hook_stages::HookNotice;
use querymt_agent_kernel::session::domain::{
    Delegation, DelegationClaim, DelegationStatus, ForkOrigin, ForkPointType,
};
use querymt_agent_kernel::session::error::SessionResult;
use querymt_agent_kernel::session::store::SessionStore;
use querymt_agent_services::control::delegation_stages::{
    DelegationFailureRequest, DelegationStartRequest, PostDelegationRequest,
};
use querymt_agent_services::event_fanout::EventFanout;
use querymt_agent_services::event_sink::EventSink;
use querymt_agent_services::tools::ToolRegistry;
use querymt_agent_services::verification::VerificationSpec;
use querymt_agent_services::verification::service::{VerificationContext, VerificationService};
use std::collections::HashMap;
use std::num::NonZeroUsize;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::time::Duration;
use tokio::sync::{Mutex, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument, instrument};
use tracing_opentelemetry::OpenTelemetrySpanExt;

type ActiveDelegations = Arc<Mutex<HashMap<String, ActiveDelegation>>>;

struct ActiveDelegation {
    parent_session_id: String,
    cancel_token: CancellationToken,
    handle: JoinHandle<()>,
    progress: Arc<DelegationProgress>,
    activity: WorkflowActivity,
    /// The delegation's lease (DEV-33), shared with its task. The entry is
    /// removed after the final status write, and shutdown drops it only after
    /// its own `cancelled` write, so an aborted task does not release it early.
    lease: Arc<DelegationLease>,
}

/// The child session of a delegation, once it exists.
struct DelegationChild {
    target: MemberAgent,
    session_id: String,
    /// The child's actor, to stop its turn when the delegation is cancelled.
    session: std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>,
    /// The root that owns the delegation. Weak: a running delegation must not
    /// keep an abandoned runtime alive.
    root: std::sync::Weak<querymt_agent_kernel::agent::AgentRuntime>,
}

/// What a delegation run has created so far, recorded as it goes: the
/// terminal step reports and cleans up whatever exists, also when the run was
/// cut off part way (see [`supervise_delegation`]).
#[derive(Default)]
struct DelegationProgress {
    child: OnceLock<DelegationChild>,
    /// The isolated worktree, from its allocation (or the start of its
    /// handoff) on; refreshed once the delegate owns it.
    workspace: parking_lot::Mutex<Option<querymt_agent_services::worktree::WorkspaceBinding>>,
    /// One-shot guard of the child's resolution: a replay or a second
    /// terminal path never undoes an explicit reopen.
    finalized: AtomicBool,
    /// Held by the task that creates the delegate's session in its worktree,
    /// which moves ownership of the worktree. That task is not dropped with
    /// a cut-off run (see [`spawn_workspace_session`]); the terminal step
    /// waits on this lock to see its outcome.
    creation: Arc<tokio::sync::Mutex<()>>,
    /// The hold on the delegate's checkout (see
    /// [`querymt_agent_kernel::agent::handle::session_holds`]), taken by the creating task
    /// the moment the session exists and ended by the terminal step
    /// ([`release_delegate_checkout`]).
    hold:
        parking_lot::Mutex<Option<querymt_agent_kernel::agent::handle::session_holds::SessionHold>>,
    /// What links the child to the delegation in the parent's journal, set
    /// when the delegation is registered (unset: nothing to announce).
    fork: OnceLock<ForkLink>,
    /// One-shot guard of the child's announcement ([`Self::announce_child`]).
    announced: AtomicBool,
}

/// The fixed part of a delegation's `SessionForked` event.
struct ForkLink {
    /// The root that owns the delegation. Weak, like [`DelegationChild::root`].
    delegator: std::sync::Weak<querymt_agent_kernel::agent::AgentRuntime>,
    parent_session_id: String,
    delegation_id: String,
    target_agent_id: String,
    instructions: Option<String>,
}

impl ForkLink {
    fn of(
        delegator: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
        parent_session_id: &str,
        delegation: &Delegation,
    ) -> Self {
        Self {
            delegator: Arc::downgrade(delegator),
            parent_session_id: parent_session_id.to_owned(),
            delegation_id: delegation.public_id.clone(),
            target_agent_id: delegation.target_agent_id.clone(),
            instructions: delegation.context.clone(),
        }
    }
}

impl DelegationProgress {
    /// Progress of a registered delegation, whose child is announced in the
    /// parent's journal as `link` says.
    fn linked(link: ForkLink) -> Self {
        let progress = Self::default();
        let _ = progress.fork.set(link);
        progress
    }

    /// Links the child to the delegation in the parent's journal
    /// (`SessionForked`), once. The run announces it with the model the
    /// child confirmed (`selected_model`: model id, provider node). A run cut
    /// off or failed before that point never does, so its terminal step (or
    /// the settlement of a late creation) announces it without one: a child
    /// that exists is always linked, which a later `handoff_from` relies on
    /// to find the delegation the worktree's owner worked for.
    fn announce_child(&self, selected_model: (Option<String>, Option<String>)) {
        let (Some(child), Some(link)) = (self.child.get(), self.fork.get()) else {
            return;
        };
        let Some(delegator) = link.delegator.upgrade() else {
            return;
        };
        if self.announced.swap(true, Ordering::AcqRel) {
            return;
        }
        emit_delegation_event(
            &delegator,
            &link.parent_session_id,
            AgentEventKind::SessionForked {
                parent_session_id: link.parent_session_id.clone(),
                child_session_id: child.session_id.clone(),
                target_agent_id: link.target_agent_id.clone(),
                origin: ForkOrigin::Delegation,
                fork_point_type: ForkPointType::ProgressEntry,
                fork_point_ref: link.delegation_id.clone(),
                instructions: link.instructions.clone(),
                selected_model_id: selected_model.0,
                selected_provider_node_id: selected_model.1,
            },
        );
    }

    /// Waits until no session creation is under way, at most
    /// [`TERMINAL_STEP_LIMIT`]. `false` when it did not settle in time.
    async fn creation_settled(&self) -> bool {
        tokio::time::timeout(TERMINAL_STEP_LIMIT, self.creation.lock())
            .await
            .is_ok()
    }

    /// Marks the cancelled attempt's child resolved, once.
    async fn resolve(&self, delegation_id: &str) {
        if let Some(child) = self.child.get()
            && !self.finalized.swap(true, Ordering::AcqRel)
        {
            let Some(root) = child.root.upgrade() else {
                return;
            };
            let target = child.target.clone();
            let child_session_id = child.session_id.clone();
            let delegation_id = delegation_id.to_owned();
            // Shutdown aborts the delegation's task: the owner patch must
            // outlive that abort.
            let _ = tokio::spawn(async move {
                resolve_terminal_delegate_attempt(
                    &root,
                    &target,
                    &child_session_id,
                    &delegation_id,
                )
                .await;
            })
            .await;
        }
    }

    /// Shutdown's half of the terminal step: shutdown aborts the task and
    /// claims the terminal status itself, then settles the child here (see
    /// [`settle_cancelled_child`]) unless the task already resolved it. The
    /// task may have been aborted while its session was being created: that
    /// creation goes on, and what it makes is settled once it ends.
    async fn settle_if_cancelled(&self, store: &dyn SessionStore, delegation_id: &str) {
        if self.finalized.load(Ordering::Acquire) {
            return;
        }
        match store.get_delegation(delegation_id).await {
            Ok(Some(delegation)) if delegation.status == DelegationStatus::Cancelled => {
                settle_cancelled_child(self, delegation_id).await;
            }
            Ok(_) => {}
            Err(error) => warn!(
                "Failed to read cancelled delegation {} for child finalization: {}",
                delegation_id, error
            ),
        }
    }
}

/// Builder for verification specifications from structured verification_spec only.
/// Legacy expected_output parsing has been removed as it was unreliable.
struct VerificationSpecBuilder;

impl VerificationSpecBuilder {
    /// Build verification spec from delegation's structured verification_spec field.
    /// Returns None if no verification_spec is set (expected_output is ignored).
    fn from_delegation(delegation: &Delegation) -> Option<VerificationSpec> {
        delegation.verification_spec.clone()
    }
}

/// Races a delegate's prompt against its stop future. The prompt is polled
/// first, so a prompt that finishes in the same poll as a stall or a
/// cancellation keeps its result.
async fn prompt_or_stop<T>(
    prompt: impl std::future::Future<Output = T>,
    stop: impl std::future::Future<Output = StopCause>,
) -> Result<T, StopCause> {
    tokio::select! {
        biased;
        result = prompt => Ok(result),
        cause = stop => Err(cause),
    }
}

/// Why a running delegation was stopped.
pub(crate) enum StopCause {
    /// The user, the parent or a shutdown cancelled it.
    Requested,
    /// The delegate stayed silent for `wait_timeout_secs`.
    Stalled(super::watchdog::StallReport),
}

impl StopCause {
    /// The text for `DelegationCancelled.reason`; none for a requested stop.
    pub(crate) fn reason(&self) -> Option<String> {
        match self {
            Self::Requested => None,
            Self::Stalled(report) => Some(report.to_string()),
        }
    }
}

/// Longest silence limit the watchdog accepts. Larger values are capped here
/// because the timeout adds the limit to `Instant::now()` without a checked add.
pub(crate) const MAX_WAIT_TIMEOUT: Duration = Duration::from_secs(365 * 24 * 60 * 60);

#[derive(Clone)]
pub struct DelegationOrchestratorConfig {
    pub cwd: Option<PathBuf>,
    pub run_verification: bool,
    pub wait_policy: querymt_agent_config::config::DelegationWaitPolicy,
    /// The longest a running delegate may emit no event before its delegation
    /// is cancelled by the activity watchdog. `None` turns the watchdog off.
    pub wait_timeout: Option<Duration>,
    pub cancel_grace_secs: u64,
    pub max_parallel_delegations: NonZeroUsize,
}

impl DelegationOrchestratorConfig {
    /// The behaviour `settings` describe, working in `cwd`.
    pub fn new(
        cwd: Option<PathBuf>,
        settings: &querymt_agent_config::config::DelegationSettings,
    ) -> Self {
        Self {
            cwd,
            run_verification: settings.verification,
            wait_policy: settings.wait_policy.clone(),
            wait_timeout: match settings.wait_timeout_secs {
                0 => None,
                secs => Some(Duration::from_secs(secs).min(MAX_WAIT_TIMEOUT)),
            },
            cancel_grace_secs: settings.cancel_grace_secs,
            max_parallel_delegations: settings.max_parallel,
        }
    }
}

/// Delegation slots, one semaphore per parent session.
///
/// At most `max` delegations requested by one parent session run at once;
/// sessions never wait for each other. Entries are created on demand and
/// removed again when idle (see [`DelegationSlots::release_if_idle`]). No
/// semaphore is ever closed, so acquiring a permit cannot fail.
#[derive(Debug)]
pub(crate) struct DelegationSlots {
    /// Non-zero: a zero-permit semaphore would hang every delegation.
    max: NonZeroUsize,
    sessions: parking_lot::Mutex<HashMap<String, Arc<tokio::sync::Semaphore>>>,
}

impl DelegationSlots {
    pub(crate) fn new(max: NonZeroUsize) -> Self {
        Self {
            max,
            sessions: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    /// The semaphore of `parent_session_id`, created with `max` permits when
    /// the session has none yet.
    pub(crate) fn for_session(&self, parent_session_id: &str) -> Arc<tokio::sync::Semaphore> {
        self.sessions
            .lock()
            .entry(parent_session_id.to_string())
            .or_insert_with(|| Arc::new(tokio::sync::Semaphore::new(self.max.get())))
            .clone()
    }

    /// Drop the session's semaphore when nothing uses it: only the map holds
    /// it and every permit is back. Both checks run under the map lock, so a
    /// concurrent `for_session` either holds a clone (which keeps the entry)
    /// or creates a fresh one.
    pub(crate) fn release_if_idle(&self, parent_session_id: &str) {
        let mut sessions = self.sessions.lock();
        let idle = sessions.get(parent_session_id).is_some_and(|semaphore| {
            Arc::strong_count(semaphore) == 1 && semaphore.available_permits() == self.max.get()
        });
        if idle {
            sessions.remove(parent_session_id);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.sessions.lock().len()
    }
}

/// A delegation the listener has accepted but not registered yet; removes
/// itself from the accepted set on drop.
pub(crate) struct AcceptedGuard {
    accepted: Arc<parking_lot::Mutex<std::collections::HashSet<String>>>,
    delegation_id: String,
}

impl Drop for AcceptedGuard {
    fn drop(&mut self) {
        self.accepted.lock().remove(&self.delegation_id);
    }
}

/// How long the listener waits for a delegation's lease that another holder
/// has for a moment before it takes the request for one run elsewhere.
const DELEGATION_LEASE_GRACE: Duration = Duration::from_millis(250);

/// The directory of delegation leases inside a run-lease root. A delegation's
/// lease is `<root>/delegations/<public_id>.lock`, apart from the session
/// leases (design D7, DEV-33).
fn delegation_lease_root(
    lease_root: &std::path::Path,
) -> querymt_agent_services::session::run_lease::RunLeaseRoot {
    querymt_agent_services::session::run_lease::RunLeaseRoot::new(lease_root.join("delegations"))
}

/// The lease of a delegation this process executes, held from the moment the
/// request is accepted until the final status is written. Dropping it
/// releases the lock and removes the lease file when nobody else holds it.
/// Empty when there is no lease root or the lease could not be taken.
///
/// Removing the file can let a process that opened it before the removal
/// lock the old file while another locks a new one. That is acceptable only
/// because the lease is dropped once the delegation is terminal, or when its
/// claim found it gone, terminal or already running (then the run holds no
/// lease of its own), and a terminal delegation is never claimed again.
struct DelegationLease {
    held: Option<(
        querymt_agent_services::session::run_lease::RunLeaseRoot,
        String,
        querymt_agent_services::session::run_lease::RunLease,
    )>,
}

impl Drop for DelegationLease {
    fn drop(&mut self) {
        if let Some((root, id, lease)) = self.held.take() {
            drop(lease);
            root.remove_if_free(&id);
        }
    }
}

/// Calls [`DelegationSlots::release_if_idle`] when dropped. Declared before the
/// permit in the delegation task, so the permit is back first, on every exit
/// path (finished, aborted, panicked).
#[derive(Debug)]
struct SlotRelease {
    slots: Arc<DelegationSlots>,
    parent_session_id: String,
}

impl Drop for SlotRelease {
    fn drop(&mut self) {
        self.slots.release_if_idle(&self.parent_session_id);
    }
}

pub struct DelegationOrchestrator {
    /// The root that owns this service. Weak: the root owns the service.
    root: std::sync::Weak<querymt_agent_kernel::agent::AgentRuntime>,
    event_sink: Arc<EventSink>,
    store: Arc<dyn SessionStore>,
    roster: Arc<AgentRoster>,
    pub(crate) tool_registry: Arc<ToolRegistry>,
    config: DelegationOrchestratorConfig,
    /// Parallel delegation slots, per parent session.
    slots: Arc<DelegationSlots>,
    /// Maps delegation_id -> (parent_session_id, cancellation_token, join_handle)
    active_delegations: ActiveDelegations,
    /// Delegations this process has accepted and not yet registered in
    /// `active_delegations`: from the moment their request is handled to the
    /// registration (or the refusal). Together with `active_delegations` it is
    /// "this process executes the delegation" for the whole time between the
    /// request and the end of the run.
    accepted: Arc<parking_lot::Mutex<std::collections::HashSet<String>>>,
    shutting_down: AtomicBool,
    /// Optional summarizer for generating planning context
    delegation_summarizer: Option<Arc<super::summarizer::DelegationSummarizer>>,
    delegate_model_overrides: super::DelegateModelOverrideStore,
    profile_id: Option<String>,
    /// Optional routing snapshot for per-agent routing decisions.
    routing_table: Option<Arc<dyn querymt_agent_kernel::extension::RoutingTable>>,
    /// Workspace service for isolated delegation. `None` disables isolated
    /// execution: delegates resolving to `isolated` fail closed instead of
    /// silently sharing the parent's checkout.
    workspace_service: Option<Arc<querymt_agent_services::worktree::WorkspaceService>>,
    /// Manual budget pricing snapshotted onto delegation-summary attempts.
    budget_pricing: Option<querymt::providers::ModelPricing>,
    /// Per-cycle price cap applied before each summary dispatch.
    budget_cap_usd: Option<f64>,
}

impl DelegationOrchestrator {
    /// A service for `root`, delegating to the members of `roster` as
    /// `settings` describe. Event sink, store and tool registry are those of
    /// the root's config.
    pub fn new(
        root: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
        roster: Arc<AgentRoster>,
        settings: &querymt_agent_config::config::DelegationSettings,
        cwd: Option<PathBuf>,
    ) -> Self {
        let config = &root.config;
        let orchestrator_config = DelegationOrchestratorConfig::new(cwd, settings);
        let slots = Arc::new(DelegationSlots::new(
            orchestrator_config.max_parallel_delegations,
        ));
        Self {
            root: Arc::downgrade(root),
            event_sink: config.event_sink.clone(),
            store: config.provider.history_store(),
            roster,
            tool_registry: config.tool_registry_arc(),
            config: orchestrator_config,
            slots,
            active_delegations: Arc::new(Mutex::new(HashMap::new())),
            accepted: Arc::default(),
            shutting_down: AtomicBool::new(false),
            delegation_summarizer: None,
            delegate_model_overrides: super::DelegateModelOverrideStore::default(),
            profile_id: None,
            routing_table: None,
            workspace_service: None,
            budget_pricing: None,
            budget_cap_usd: None,
        }
    }

    /// Apply this per-cycle price cap before each delegation-summary dispatch.
    #[must_use]
    pub fn with_budget_cap(mut self, cap_usd: Option<f64>) -> Self {
        self.budget_cap_usd = cap_usd;
        self
    }

    /// Snapshot this manual budget pricing onto delegation-summary attempts.
    #[must_use]
    pub fn with_budget_pricing(
        mut self,
        pricing: Option<querymt::providers::ModelPricing>,
    ) -> Self {
        self.budget_pricing = pricing;
        self
    }

    #[must_use]
    pub fn with_summarizer(
        mut self,
        summarizer: Option<Arc<super::summarizer::DelegationSummarizer>>,
    ) -> Self {
        self.delegation_summarizer = summarizer;
        self
    }

    #[must_use]
    pub fn with_delegate_model_overrides(
        mut self,
        overrides: super::DelegateModelOverrideStore,
    ) -> Self {
        self.delegate_model_overrides = overrides;
        self
    }

    #[must_use]
    pub fn with_profile_id(mut self, profile_id: impl Into<String>) -> Self {
        self.profile_id = Some(profile_id.into());
        self
    }

    /// Set the routing snapshot handle for per-agent routing decisions.
    ///
    /// When set, the orchestrator will consult the routing table before creating
    /// delegation sessions and write `provider_node_id` from the routing policy
    /// to the session's DB row.
    #[must_use]
    pub fn with_routing_table(
        mut self,
        table: Arc<dyn querymt_agent_kernel::extension::RoutingTable>,
    ) -> Self {
        self.routing_table = Some(table);
        self
    }

    /// Enable isolated delegation through the given workspace service.
    #[must_use]
    pub fn with_workspace_service(
        mut self,
        service: Arc<querymt_agent_services::worktree::WorkspaceService>,
    ) -> Self {
        self.workspace_service = Some(service);
        self
    }

    /// Set the silence limit directly, below the whole seconds the settings
    /// allow, so tests need not wait for seconds of real time.
    #[cfg(any(test, feature = "test-support"))]
    #[cfg_attr(
        not(test),
        expect(clippy::allow_attributes, reason = "fires in some build configs only")
    )]
    #[cfg_attr(not(test), allow(dead_code, reason = "unused in some build configs"))]
    #[must_use]
    pub(crate) fn with_wait_timeout(mut self, wait_timeout: Option<Duration>) -> Self {
        self.config.wait_timeout = wait_timeout;
        self
    }

    /// The settings this service runs with.
    pub fn config(&self) -> &DelegationOrchestratorConfig {
        &self.config
    }

    pub fn begin_shutdown(&self) {
        self.shutting_down.store(true, Ordering::Release);
    }

    /// Whether `begin_shutdown` was called. A claim already in flight may
    /// still complete, but the delegation it claimed is not run. For the
    /// tests of other packages (feature `test-support`).
    #[cfg(any(test, feature = "test-support"))]
    #[must_use]
    pub fn is_shutting_down(&self) -> bool {
        self.shutting_down.load(Ordering::Acquire)
    }

    #[cfg(test)]
    async fn wait_until_registered(&self, delegation_id: &str) {
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if self
                    .active_delegations
                    .lock()
                    .await
                    .contains_key(delegation_id)
                {
                    return;
                }
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("delegation was not registered");
    }

    pub async fn cancel_active_delegations(&self) {
        self.begin_shutdown();
        let active = std::mem::take(&mut *self.active_delegations.lock().await);
        // Every delegation is cancelled first, then all of them are waited
        // for together: the stop of N stuck delegations takes one second,
        // not N (deviations.md DEV-99).
        for entry in active.values() {
            entry.activity.request_cancel();
            entry.cancel_token.cancel();
        }
        // Shutdown cannot wait out each delegation's grace period: the
        // tasks get a second between them, then shutdown claims the
        // terminal status of each.
        let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(1);
        for (delegation_id, entry) in active {
            let ActiveDelegation {
                parent_session_id,
                mut handle,
                progress,
                activity,
                lease,
                ..
            } = entry;
            let timed_out = tokio::time::timeout_at(deadline, &mut handle)
                .await
                .is_err();
            handle.abort();
            match self
                .store
                .transition_delegation_status(
                    &delegation_id,
                    DelegationStatus::Running,
                    DelegationStatus::Cancelled,
                )
                .await
            {
                // Shutdown claimed the status, so the task reports nothing.
                Ok(true) => {
                    let note = self.stale_workspace_note(&delegation_id, None).await;
                    report_terminal(
                        &self.event_sink,
                        &parent_session_id,
                        AgentEventKind::DelegationCancelled {
                            delegation_id: delegation_id.clone(),
                            reason: Some(format!(
                                "The agent shut down while this delegation was running.{note}"
                            )),
                        },
                    )
                    .await;
                }
                Ok(false) => {}
                Err(_) => warn!(
                    "Failed to persist cancellation for delegation {} during shutdown",
                    delegation_id
                ),
            }
            // The aborted task let go of its share; this one goes after the
            // status write and its event (DEV-33).
            drop(lease);
            let store = self.store.clone();
            // Owner finalization must not extend shutdown's execution grace
            // period: it waits for a session creation the abort left running.
            tokio::spawn(async move {
                if timed_out {
                    let _ = handle.await;
                }
                // The task has ended, and with it the delegation's activity;
                // only the child's settlement may still wait.
                drop(activity);
                progress
                    .settle_if_cancelled(store.as_ref(), &delegation_id)
                    .await;
            });
        }
    }

    /// Start listening for events on the given `EventFanout`.
    ///
    /// Spawns a background task that subscribes to the fanout and dispatches
    /// delegation-related events. Returns the `JoinHandle` for the listener task.
    pub fn start_listening(self: &Arc<Self>, fanout: &Arc<EventFanout>) -> JoinHandle<()> {
        let this = Arc::clone(self);
        let mut rx = fanout.subscribe_delegation();
        tokio::spawn(async move {
            while !this.shutting_down.load(Ordering::Acquire) {
                match rx.recv().await {
                    Ok((envelope, parent)) => {
                        // Replay/remote events are roots, not children of the listener's context.
                        let handler = tracing::info_span!(
                            parent: None,
                            "delegation.orchestrator.handle_event",
                            session_id = %envelope.session_id(),
                            event_kind = tracing::field::Empty,
                        );
                        if let Some(parent) = parent {
                            let context = parent.context();
                            let _ = handler.set_parent(context);
                        }
                        this.handle_envelope(&envelope).instrument(handler).await;
                    }
                    Err(tokio::sync::broadcast::error::RecvError::Closed) => break,
                    Err(tokio::sync::broadcast::error::RecvError::Lagged(n)) => {
                        warn!("DelegationOrchestrator: lagged, skipped {} events", n);
                    }
                }
            }
        })
    }

    async fn fail_unclaimed_delegation(
        &self,
        delegation: &Delegation,
        parent_session_id: &str,
        error_message: &str,
    ) {
        match self
            .store
            .transition_delegation_status(
                &delegation.public_id,
                DelegationStatus::Requested,
                DelegationStatus::Failed,
            )
            .await
        {
            Ok(true) => {
                report_terminal(
                    &self.event_sink,
                    parent_session_id,
                    AgentEventKind::DelegationFailed {
                        delegation_id: delegation.public_id.clone(),
                        error: error_message.to_string(),
                    },
                )
                .await;
            }
            Ok(false) => {}
            Err(_) => warn!("Failed to persist delegation claim failure"),
        }
    }

    /// Claims a delegation, retrying only transient storage errors (database
    /// busy or locked) up to three attempts in total. Any other error is
    /// returned after the first attempt with its kind intact.
    async fn claim_delegation(&self, delegation_id: &str) -> SessionResult<DelegationClaim> {
        const MAX_ATTEMPTS: usize = 3;
        let mut attempt = 1;
        // Recorded on the enclosing `delegation.claim` span; i64 so the OTel
        // exporter keeps it numeric.
        let span = tracing::Span::current();
        loop {
            match self.store.claim_delegation(delegation_id).await {
                Ok(result) => {
                    span.record("attempts", attempt as i64);
                    return Ok(result);
                }
                Err(err) if err.is_transient() && attempt < MAX_ATTEMPTS => {
                    attempt += 1;
                    tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                }
                Err(err) => {
                    span.record("attempts", attempt as i64);
                    return Err(err);
                }
            }
        }
    }

    /// Takes the delegation's lease (design D7, DEV-33), waiting
    /// [`DELEGATION_LEASE_GRACE`] for a momentary holder. `None` when another
    /// live process holds it; an empty lease when there is no lease root or
    /// the lease could not be taken (the delegation then runs without one).
    async fn take_delegation_lease(
        delegator: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
        delegation_id: &str,
    ) -> Option<DelegationLease> {
        let Some(lease_root) = delegator.config.storage.run_lease_root() else {
            return Some(DelegationLease { held: None });
        };
        let root = delegation_lease_root(&lease_root);
        match root
            .acquire_with_grace(delegation_id, DELEGATION_LEASE_GRACE)
            .await
        {
            Ok(Some(lease)) => Some(DelegationLease {
                held: Some((root, delegation_id.to_string(), lease)),
            }),
            // Another live process runs it.
            Ok(None) => None,
            Err(error) => {
                warn!("delegation {delegation_id} runs without a lease: {error}");
                Some(DelegationLease { held: None })
            }
        }
    }

    /// Binds the request to this orchestrator's profile, takes the
    /// delegation's lease and claims it. Returns the lease when this
    /// orchestrator should execute the delegation. Runs under the
    /// `delegation.claim` span.
    async fn claim_request(
        &self,
        delegator: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
        session_id: &str,
        delegation: &Delegation,
    ) -> Option<DelegationLease> {
        if let Some(profile_id) = self.profile_id.as_deref() {
            let mut last_error = None;
            let mut binding_result = None;
            for attempt in 0..3 {
                match self.store.get_profile_binding(session_id).await {
                    Ok(result) => {
                        binding_result = Some(result);
                        break;
                    }
                    Err(err) => {
                        last_error = Some(err);
                        if attempt < 2 {
                            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                        }
                    }
                }
            }

            match binding_result {
                Some(Some(owner)) if owner == profile_id => {}
                Some(Some(_)) => return None,
                // Live profile sessions must already be bound. Legacy support belongs in
                // session loading, where one deterministic profile could be backfilled.
                Some(None) => {
                    error!(
                        "Ignoring delegation {} from unbound session {}",
                        delegation.public_id, session_id
                    );
                    return None;
                }
                None => {
                    let error_message = format!(
                        "Failed to resolve profile owner for delegation {} after retries: {}",
                        delegation.public_id,
                        last_error
                            .as_ref()
                            .map(|e| e.to_string())
                            .unwrap_or_else(|| "unknown error".to_string())
                    );
                    self.fail_unclaimed_delegation(delegation, session_id, &error_message)
                        .await;
                    return None;
                }
            }
        }
        // A live process holds the lease from here to the final status write,
        // so a load in another process does not close the delegation (design
        // D7, DEV-33). Taken once the request is known to be this profile's:
        // another profile's listener never holds it, so it cannot make the
        // owner give up the request (DEV-35). It outlives the listener's own
        // `fail_delegation` calls; a started run takes it along.
        let lease = Self::take_delegation_lease(delegator, &delegation.public_id).await?;
        match self.claim_delegation(&delegation.public_id).await {
            Ok(DelegationClaim::Claimed) => {}
            Ok(DelegationClaim::AlreadyClaimed) => {
                debug!(
                    "Delegation {} was already claimed; ignoring duplicate request",
                    delegation.public_id
                );
                return None;
            }
            Ok(DelegationClaim::NotFound) => {
                emit_delegation_event(
                    delegator,
                    session_id,
                    AgentEventKind::DelegationFailed {
                        delegation_id: delegation.public_id.clone(),
                        error: "Delegation record was not found".to_string(),
                    },
                );
                return None;
            }
            Ok(DelegationClaim::InvalidState(status)) => {
                debug!(
                    "Delegation {} is already terminal ({status:?}); ignoring request",
                    delegation.public_id
                );
                return None;
            }
            Err(err) => {
                self.fail_unclaimed_delegation(
                    delegation,
                    session_id,
                    &format!("Failed to claim delegation before execution: {err}"),
                )
                .await;
                return None;
            }
        }
        Some(lease)
    }

    /// Process a single event envelope.
    #[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
    async fn handle_envelope(&self, envelope: &EventEnvelope) {
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        let session_id = envelope.session_id();
        let Some(delegator) = self.root.upgrade() else {
            return;
        };
        match envelope.kind() {
            AgentEventKind::DelegationRequested {
                delegation,
                batch_id,
                cycle_id,
                handoff_from,
                ..
            } => {
                tracing::Span::current().record("event_kind", "DelegationRequested");
                // This process executes the delegation from here on: before
                // the status write of the claim, and until it is registered
                // in `active_delegations` (the guard outlives the insert).
                let _accepted = self.accept(&delegation.public_id);
                let claim_span =
                    tracing::info_span!("delegation.claim", attempts = tracing::field::Empty);
                // The delegation's lease (DEV-33), held by the listener, the
                // task and the registry entry: it is released after the final
                // status write on every path, shutdown aborts included.
                let Some(delegation_lease) = self
                    .claim_request(&delegator, session_id, delegation)
                    .instrument(claim_span)
                    .await
                    .map(Arc::new)
                else {
                    return;
                };

                let target_handle = self
                    .roster
                    .snapshot()
                    .get(&delegation.target_agent_id)
                    .cloned()
                    .ok_or_else(|| format!("Unknown agent '{}'", delegation.target_agent_id))
                    .and_then(|member| {
                        self.roster
                            .resolve(&member)
                            .map_err(|error| format!("{:#}", anyhow::Error::from(error)))
                    });
                let target_handle = match target_handle {
                    Ok(handle) => handle,
                    Err(message) => {
                        fail_delegation(
                            DelegationFailureContext {
                                delegator: &delegator,
                                store: &self.store,
                                hooks: false,
                                parent_session_id: session_id,
                                delegation_id: &delegation.public_id,
                                target_agent_id: Some(&delegation.target_agent_id),
                                objective: Some(&delegation.objective),
                                child_session: None,
                                execution_cwd: None,
                                workspace: None,
                            },
                            &message,
                        )
                        .await;
                        return;
                    }
                };

                let delegator_for_task = delegator.clone();
                let delegation_lease_for_task = delegation_lease.clone();
                let event_sink = self.event_sink.clone();
                let store = self.store.clone();
                let tool_registry = self.tool_registry.clone();
                let config = self.config.clone();
                let slots = self.slots.clone();
                let delegation_summarizer = self.delegation_summarizer.clone();
                let delegate_model_overrides = self.delegate_model_overrides.clone();
                let routing_table = self.routing_table.clone();
                let profile_id = self.profile_id.clone();
                let parent_session_id = session_id.to_string();
                let parent_session_id_for_insert = parent_session_id.clone();
                let delegation = delegation.clone();
                let cancel_token = CancellationToken::new();
                let progress = Arc::new(DelegationProgress::linked(ForkLink::of(
                    &delegator,
                    &parent_session_id,
                    &delegation,
                )));
                let progress_for_spawn = progress.clone();
                let active_delegations = self.active_delegations.clone();
                let active_delegations_for_spawn = active_delegations.clone();
                let workspace_service = self.workspace_service.clone();
                let batch_id = batch_id.clone();
                let handoff_from = handoff_from.clone();
                let requesting_cycle_id = cycle_id.clone();
                let budget_pricing = self.budget_pricing.clone();
                let budget_cap_usd = self.budget_cap_usd;
                let (start_tx, start_rx) = oneshot::channel();

                // Store the cancellation token and join handle
                let delegation_id = delegation.public_id.clone();
                let cancel_token_clone = cancel_token.clone();

                let activity = WorkflowActivity::new(
                    event_sink.clone(),
                    parent_session_id.clone(),
                    delegation.public_id.clone(),
                );
                let activity_for_entry = activity.clone();
                let handle = tokio::spawn(
                    async move {
                        // The first local: it drops last, after the final
                        // status write.
                        let _delegation_lease = delegation_lease_for_task;
                        let delegator = delegator_for_task;
                        // Declared before the permit so it drops after it.
                        let _release = SlotRelease {
                            slots: slots.clone(),
                            parent_session_id: parent_session_id.clone(),
                        };
                        // Not registered (shutting down): nothing to run or report.
                        if start_rx.await.is_err() {
                            return;
                        }
                        let ctx = DelegationContext {
                            activity,
                            delegator,
                            event_sink,
                            store,
                            tool_registry,
                            config,
                            active_delegations: active_delegations_for_spawn,
                            delegation_summarizer,
                            delegate_model_overrides,
                            profile_id,
                            routing_table,
                            progress: progress_for_spawn,
                            workspace_service,
                            batch_id,
                            handoff_from,
                            requesting_cycle_id,
                            budget_pricing,
                            budget_cap_usd,
                        };
                        // Sibling of `delegation.execute` under the handler span:
                        // the permit is taken before execution starts. A
                        // delegation cancelled while it waits never runs, and
                        // is reported cancelled like any other.
                        let permit = async {
                            tokio::select! {
                                biased;
                                () = cancel_token.cancelled() => None,
                                permit = slots.for_session(&parent_session_id).acquire_owned() => {
                                    Some(permit.expect("delegation slot semaphores are never closed"))
                                }
                            }
                        }
                        .instrument(tracing::info_span!("delegation.queue_wait"))
                        .await;
                        let Some(_permit) = permit else {
                            finish_delegation(
                                &ctx,
                                &parent_session_id,
                                &delegation,
                                RunEnd::Stopped(StopCause::Requested),
                            )
                            .await;
                            ctx.active_delegations
                                .lock()
                                .await
                                .remove(&delegation.public_id);
                            return;
                        };

                        ctx.activity.stage(Some(
                            querymt_agent_services::control::delegation_notifications::DelegationStage::Executing,
                        ));
                        execute_delegation(
                            ctx,
                            target_handle,
                            parent_session_id,
                            delegation,
                            cancel_token,
                        )
                        .await;
                    }
                    .in_current_span(),
                );

                let mut active = active_delegations.lock().await;
                if self.shutting_down.load(Ordering::Acquire) {
                    handle.abort();
                    drop(active);
                    fail_delegation(
                        DelegationFailureContext {
                            delegator: &delegator,
                            store: &self.store,
                            hooks: false,
                            parent_session_id: session_id,
                            delegation_id: &delegation_id,
                            target_agent_id: None,
                            objective: None,
                            child_session: None,
                            execution_cwd: None,
                            workspace: None,
                        },
                        "Delegation cancelled because the orchestrator is shutting down",
                    )
                    .await;
                    // Released only now, after the status write.
                    drop(delegation_lease);
                    return;
                }
                active.insert(
                    delegation_id,
                    ActiveDelegation {
                        parent_session_id: parent_session_id_for_insert,
                        cancel_token: cancel_token_clone,
                        handle,
                        progress,
                        activity: activity_for_entry,
                        lease: delegation_lease,
                    },
                );
                drop(active);
                let _ = start_tx.send(());
            }
            AgentEventKind::DelegationCancelRequested { delegation_id } => {
                tracing::Span::current().record("event_kind", "DelegationCancelRequested");
                // The delegation's own task stops its run (cutting it off
                // after the grace period), reports it and unregisters it.
                if let Some(entry) = self.active_delegations.lock().await.get(delegation_id) {
                    entry.activity.request_cancel();
                    entry.cancel_token.cancel();
                }
            }
            AgentEventKind::Cancelled => {
                tracing::Span::current().record("event_kind", "Cancelled");
                // Cancel all delegations for this session; each task reports
                // and unregisters its own.
                let active = self.active_delegations.lock().await;
                for entry in active
                    .values()
                    .filter(|entry| entry.parent_session_id == session_id)
                {
                    entry.activity.request_cancel();
                    entry.cancel_token.cancel();
                }
            }
            _ => {}
        }
    }

    // Closing the delegations of a session that a dead process left open.

    /// Marks `delegation_id` as executed by this process until the guard
    /// drops; see [`Self::accepted`](DelegationOrchestrator).
    pub(crate) fn accept(&self, delegation_id: &str) -> AcceptedGuard {
        self.accepted.lock().insert(delegation_id.to_string());
        AcceptedGuard {
            accepted: self.accepted.clone(),
            delegation_id: delegation_id.to_string(),
        }
    }

    /// Whether this process executes the delegation: accepted and not yet
    /// registered, or registered. The accepted set is read first: the
    /// listener registers a delegation before it releases the accepted
    /// mark, so a delegation in flight is in one of the two.
    async fn executes(&self, delegation_id: &str) -> bool {
        if self.accepted.lock().contains(delegation_id) {
            return true;
        }
        self.active_delegations
            .lock()
            .await
            .contains_key(delegation_id)
    }

    /// Ends `failed`, with one `delegation_failed` event, each `requested` or
    /// `running` delegation of the local session that no live process runs
    /// (design D7, DEV-5, DEV-31, DEV-33). A delegation is run when this
    /// process executes it; when a live process holds its delegation lease;
    /// when its child session's run lease is held; or, while it is
    /// `requested`, when its parent session's run lease is held. The child
    /// session id is the one the parent's journal links to the delegation; a
    /// delegation with no recorded child has no child lease to hold.
    ///
    /// An ended delegation whose terminal event never reached the journal
    /// gets it here, so its parent does not show it as unfinished forever.
    ///
    /// Best-effort, like run reconciliation: nothing here fails a session
    /// load, and a delegation that cannot be judged is left alone.
    pub(crate) async fn close_exited_delegations(
        &self,
        config: &querymt_agent_kernel::agent::agent_config::KernelContext,
        parent_session_id: &str,
    ) {
        // No lease root (in-memory storage): nothing tells a live run from a
        // dead one, as for run reconciliation.
        let Some(lease_root) = config.storage.run_lease_root() else {
            return;
        };
        let delegation_leases = delegation_lease_root(&lease_root);
        let root = querymt_agent_services::session::run_lease::RunLeaseRoot::new(lease_root);
        // Shutdown takes its delegations out of `active_delegations` before
        // it writes their `cancelled` status: they are not stale.
        if self.shutting_down.load(Ordering::Acquire) {
            return;
        }
        // Two queries at most on a load with nothing to close: the bookmark
        // and the journal are read only when there is something to judge.
        let (open, ended): (Vec<_>, Vec<_>) =
            match self.store.list_delegations(parent_session_id).await {
                Ok(delegations) => delegations.into_iter().partition(|d| is_open(d.status)),
                Err(error) => {
                    warn!("closing delegations skipped for {parent_session_id}: {error}");
                    return;
                }
            };
        let unreported = self.without_terminal_event(parent_session_id, ended).await;
        if open.is_empty() && unreported.is_empty() {
            return;
        }
        // A remote-hosted parent is closed by its host.
        match config
            .provider
            .history_store()
            .get_remote_session_bookmark(parent_session_id)
            .await
        {
            Ok(None) => {}
            Ok(Some(_)) => return,
            Err(error) => {
                warn!(
                    "closing delegations skipped for {parent_session_id}: bookmark lookup failed: {error}"
                );
                return;
            }
        }
        let mut stale: Vec<Delegation> = Vec::new();
        for delegation in open {
            if !self.executes(&delegation.public_id).await {
                stale.push(delegation);
            }
        }
        // A `requested` delegation is recorded inside its parent's run, which
        // waits on it: while that run's lease is held, the request is on its
        // way to the listener, and the claim must find it open (DEV-31). The
        // lease is only looked at, and released at once. When it cannot be
        // judged, every `requested` delegation is left alone.
        if stale
            .iter()
            .any(|d| d.status == DelegationStatus::Requested)
        {
            let parent_run_live = match root.acquire(parent_session_id).await {
                Ok(Some(lease)) => {
                    drop(lease);
                    false
                }
                Ok(None) => true,
                Err(error) => {
                    warn!(
                        "requested delegations of {parent_session_id} left open: lease check failed: {error}"
                    );
                    true
                }
            };
            if parent_run_live {
                stale.retain(|d| d.status != DelegationStatus::Requested);
            }
        }
        for delegation in unreported {
            if !self.executes(&delegation.public_id).await {
                stale.push(delegation);
            }
        }
        if stale.is_empty() {
            return;
        }
        let events = match self
            .event_sink
            .journal()
            .load_session_stream(parent_session_id, None, None)
            .await
        {
            Ok(events) => events,
            Err(error) => {
                warn!("closing delegations skipped for {parent_session_id}: journal read: {error}");
                return;
            }
        };
        // The child a delegation forked, and the worktree it asked to
        // continue, are both in the parent's journal.
        let handoffs = events
            .iter()
            .filter_map(|event| match &event.kind {
                AgentEventKind::DelegationRequested {
                    delegation,
                    handoff_from: Some(source),
                    ..
                } => Some((delegation.public_id.clone(), source.clone())),
                _ => None,
            })
            .collect::<HashMap<_, _>>();
        let events = events
            .into_iter()
            .map(querymt_agent_core::events::AgentEvent::from)
            .collect::<Vec<_>>();
        // An ended delegation the journal never requested is not missing its
        // end there.
        stale.retain(|d| {
            is_open(d.status)
                || events.iter().any(|event| {
                    matches!(&event.kind, AgentEventKind::DelegationRequested { delegation, .. }
                        if delegation.public_id == d.public_id)
                })
        });
        let children = querymt_agent_services::control::delegation_notifications::delegation_updates_from_events(&events)
            .into_iter()
            .filter_map(|update| Some((update.delegation_id, update.child_session_id?)))
            .collect::<HashMap<_, _>>();

        for delegation in stale {
            // Held until the status change is done, so a run that starts
            // meanwhile finds the lease busy rather than a closed delegation.
            // The delegation's own lease (held by the process that executes
            // it, DEV-33) comes first, then the child's.
            let _delegation_lease = match delegation_leases.acquire(&delegation.public_id).await {
                Ok(Some(lease)) => lease,
                // Held: a live process executes the delegation.
                Ok(None) => continue,
                Err(error) => {
                    warn!(
                        "delegation {} left open: lease check failed: {error}",
                        delegation.public_id
                    );
                    continue;
                }
            };
            let _lease = match children.get(&delegation.public_id) {
                Some(child) => match root.acquire(child).await {
                    Ok(Some(lease)) => Some(lease),
                    // Held: a live process runs the delegation.
                    Ok(None) => continue,
                    Err(error) => {
                        warn!(
                            "delegation {} left open: lease check of {child} failed: {error}",
                            delegation.public_id
                        );
                        continue;
                    }
                },
                None => None,
            };
            let note = self
                .stale_workspace_note(
                    &delegation.public_id,
                    handoffs.get(&delegation.public_id).map(String::as_str),
                )
                .await;
            // Judged again under the lease, right before the status change:
            // the listener may have accepted the delegation since the first
            // look.
            if self.executes(&delegation.public_id).await {
                continue;
            }
            if !self
                .record_exited(parent_session_id, &delegation, &note)
                .await
            {
                continue;
            }
            if let Some(child) = children.get(&delegation.public_id) {
                self.resolve_exited_child(&delegation, child).await;
            }
        }
    }

    /// Those of the ended `delegations` whose terminal event the parent's
    /// journal does not hold.
    async fn without_terminal_event(
        &self,
        parent_session_id: &str,
        mut delegations: Vec<Delegation>,
    ) -> Vec<Delegation> {
        let ids = delegations
            .iter()
            .map(|d| d.public_id.clone())
            .collect::<Vec<_>>();
        match self
            .event_sink
            .journal()
            .load_delegation_terminals(parent_session_id, &ids)
            .await
        {
            Ok(events) => {
                let reported = events
                    .iter()
                    .filter_map(|event| terminal_of(&event.kind).map(|(id, _)| id))
                    .collect::<std::collections::HashSet<_>>();
                delegations.retain(|d| !reported.contains(d.public_id.as_str()));
                delegations
            }
            Err(error) => {
                warn!("ended delegations of {parent_session_id} not checked: {error}");
                Vec::new()
            }
        }
    }

    /// Records the end of a delegation nobody runs, under its lease: the
    /// terminal event first, then the status. A step that fails leaves the
    /// delegation to the next load, which finds an event already recorded and
    /// does not record a second one. Returns whether the end is recorded.
    async fn record_exited(
        &self,
        parent_session_id: &str,
        judged: &Delegation,
        note: &str,
    ) -> bool {
        let id = &judged.public_id;
        let status = match self.store.get_delegation(id).await {
            Ok(Some(current)) => current.status,
            Ok(None) => return false,
            Err(error) => {
                warn!("delegation {id} left as it is: {error}");
                return false;
            }
        };
        // Claimed since it was judged: it runs.
        if is_open(status) && status != judged.status {
            return false;
        }
        // An event this process has queued counts as recorded.
        self.event_sink
            .session_stream(parent_session_id)
            .flush()
            .await;
        let recorded = match self
            .event_sink
            .journal()
            .load_delegation_terminals(parent_session_id, std::slice::from_ref(id))
            .await
        {
            Ok(events) => events
                .last()
                .and_then(|event| terminal_of(&event.kind).map(|(_, end)| end)),
            Err(error) => {
                warn!("delegation {id} left as it is: journal read failed: {error}");
                return false;
            }
        };
        let end = match recorded {
            Some(end) => end,
            None => {
                let delegation_id = id.clone();
                let kind = match status {
                    DelegationStatus::Requested | DelegationStatus::Running => {
                        AgentEventKind::DelegationFailed {
                            delegation_id,
                            error: format!(
                                "The process running this delegation exited before it finished.{note}"
                            ),
                        }
                    }
                    DelegationStatus::Failed => AgentEventKind::DelegationFailed {
                        delegation_id,
                        error: format!(
                            "The delegation failed, but its reason was not recorded.{note}"
                        ),
                    },
                    DelegationStatus::Cancelled => AgentEventKind::DelegationCancelled {
                        delegation_id,
                        reason: Some(format!(
                            "The end of this delegation was recorded late.{note}"
                        )),
                    },
                    DelegationStatus::Complete => AgentEventKind::DelegationCompleted {
                        delegation_id,
                        result: Some(
                            "The delegation completed, but its summary was not recorded."
                                .to_string(),
                        ),
                    },
                };
                let end = terminal_of(&kind).map_or(DelegationStatus::Failed, |(_, end)| end);
                if let Err(error) = self.event_sink.emit_durable(parent_session_id, kind).await {
                    warn!("delegation {id} left as it is: event write failed: {error}");
                    return false;
                }
                end
            }
        };
        if is_open(status) {
            match self
                .store
                .transition_delegation_status(id, status, end)
                .await
            {
                Ok(true) => {}
                Ok(false) => return false,
                Err(error) => {
                    warn!("delegation {id} left open: status change failed: {error}");
                    return false;
                }
            }
        }
        warn!("delegation {id} of session {parent_session_id} closed: nothing runs it");
        true
    }

    /// Marks the child session of a closed delegation resolved, as every
    /// other ending does. A remote owner is not waited for: it must not hold
    /// up the load of the parent.
    async fn resolve_exited_child(&self, delegation: &Delegation, child_session_id: &str) {
        let Some(root) = self.root.upgrade() else {
            return;
        };
        let member = self
            .roster
            .snapshot()
            .get(&delegation.target_agent_id)
            .cloned();
        let Some(target) = member.and_then(|member| self.roster.resolve(&member).ok()) else {
            warn!(
                "child session {child_session_id} stays open: agent '{}' is not available",
                delegation.target_agent_id
            );
            return;
        };
        let child_session_id = child_session_id.to_owned();
        let delegation_id = delegation.public_id.clone();
        let remote = matches!(target, MemberAgent::Remote(_));
        let resolve = async move {
            resolve_terminal_delegate_attempt(&root, &target, &child_session_id, &delegation_id)
                .await;
        };
        if remote {
            tokio::spawn(resolve.in_current_span());
        } else {
            resolve.await;
        }
    }

    /// The worktree note of a delegation that is closed without a run to ask.
    /// The worktree is recorded under the delegation that created it, which is
    /// the delegation itself, or the `handoff_from` source of one that
    /// continued another's worktree.
    async fn stale_workspace_note(
        &self,
        delegation_id: &str,
        handoff_from: Option<&str>,
    ) -> String {
        let Some(service) = &self.workspace_service else {
            return String::new();
        };
        match service
            .registry()
            .get_workspace_by_delegation(handoff_from.unwrap_or(delegation_id))
            .await
        {
            Ok(Some(record)) => workspace_record_note(&record, false),
            Ok(None) => String::new(),
            Err(error) => {
                warn!("worktree of delegation {delegation_id} could not be read: {error}");
                String::new()
            }
        }
    }
}

#[derive(Clone)]
struct WorkflowActivity(Arc<WorkflowActivityInner>);

struct WorkflowActivityInner {
    cancelled: parking_lot::Mutex<bool>,
    sink: Arc<EventSink>,
    parent: String,
    delegation: String,
    epoch: String,
    #[cfg(test)]
    before_publish: parking_lot::Mutex<Option<Box<dyn FnOnce() + Send>>>,
}

impl WorkflowActivity {
    fn new(sink: Arc<EventSink>, parent: String, delegation: String) -> Self {
        let activity = Self(Arc::new(WorkflowActivityInner {
            cancelled: parking_lot::Mutex::new(false),
            sink,
            parent,
            delegation,
            epoch: uuid::Uuid::new_v4().to_string(),
            #[cfg(test)]
            before_publish: parking_lot::Mutex::new(None),
        }));
        activity.stage(Some(
            querymt_agent_services::control::delegation_notifications::DelegationStage::Queued,
        ));
        activity
    }

    fn request_cancel(&self) {
        self.stage(Some(
            querymt_agent_services::control::delegation_notifications::DelegationStage::CancelRequested,
        ));
    }

    fn stage(
        &self,
        stage: Option<querymt_agent_services::control::delegation_notifications::DelegationStage>,
    ) {
        // Stage choice and ordered publication must be one operation: an older
        // normal choice must never publish after a cancellation at a newer seq.
        let mut cancelled = self.0.cancelled.lock();
        if stage == Some(querymt_agent_services::control::delegation_notifications::DelegationStage::CancelRequested)
        {
            *cancelled = true;
        }
        let stage = if stage.is_some() && *cancelled {
            Some(querymt_agent_services::control::delegation_notifications::DelegationStage::CancelRequested)
        } else {
            stage
        };
        #[cfg(test)]
        {
            let hook = self.0.before_publish.lock().take();
            if let Some(hook) = hook {
                hook();
            }
        }
        self.0.sink.session_stream(&self.0.parent).emit_ephemeral(
            AgentEventKind::DelegationStageChanged {
                delegation_id: self.0.delegation.clone(),
                stage,
                source_epoch: self.0.epoch.clone(),
            },
        );
    }
}

impl Drop for WorkflowActivityInner {
    fn drop(&mut self) {
        self.sink.session_stream(&self.parent).emit_ephemeral(
            AgentEventKind::DelegationStageChanged {
                delegation_id: self.delegation.clone(),
                stage: None,
                source_epoch: self.epoch.clone(),
            },
        );
    }
}

/// Context structure to group delegation handler parameters
struct DelegationContext {
    activity: WorkflowActivity,
    delegator: Arc<querymt_agent_kernel::agent::AgentRuntime>,
    event_sink: Arc<EventSink>,
    store: Arc<dyn SessionStore>,
    tool_registry: Arc<ToolRegistry>,
    config: DelegationOrchestratorConfig,
    active_delegations: ActiveDelegations,
    delegation_summarizer: Option<Arc<super::summarizer::DelegationSummarizer>>,
    delegate_model_overrides: super::DelegateModelOverrideStore,
    profile_id: Option<String>,
    routing_table: Option<Arc<dyn querymt_agent_kernel::extension::RoutingTable>>,
    progress: Arc<DelegationProgress>,
    workspace_service: Option<Arc<querymt_agent_services::worktree::WorkspaceService>>,
    batch_id: Option<String>,
    /// Earlier delegation of the parent whose isolated worktree this
    /// delegation takes over by ownership handoff.
    handoff_from: Option<String>,
    /// Parent execution cycle that requested this delegation. The planning
    /// summary is charged to it even if it settles after newer cycles begin.
    requesting_cycle_id: Option<String>,
    /// Manual budget pricing for the summary attempt, if configured.
    budget_pricing: Option<querymt::providers::ModelPricing>,
    /// Per-cycle price cap checked before the summary dispatch.
    budget_cap_usd: Option<f64>,
}

struct DelegationFailureContext<'a> {
    delegator: &'a Arc<querymt_agent_kernel::agent::AgentRuntime>,
    store: &'a Arc<dyn SessionStore>,
    /// Whether the failure is reported to the delegation failure stage.
    hooks: bool,
    parent_session_id: &'a str,
    delegation_id: &'a str,
    target_agent_id: Option<&'a str>,
    objective: Option<&'a str>,
    child_session: Option<(&'a MemberAgent, &'a str)>,
    /// The delegate's effective execution cwd once its workspace/checkout
    /// has been allocated; `None` for pre-allocation failures, which keep
    /// explicit parent context only.
    execution_cwd: Option<PathBuf>,
    /// The delegate's isolated worktree and the service that records it,
    /// once allocated. Its state is read for the report after the failure
    /// hook ran, so the report describes the worktree as it is then.
    workspace: Option<(
        Option<&'a Arc<querymt_agent_services::worktree::WorkspaceService>>,
        querymt_agent_services::worktree::WorkspaceBinding,
    )>,
}

async fn teardown_failed_delegate_session(
    target: &MemberAgent,
    child_session_id: &str,
    session_ref: &std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>,
    bridge_connection_id: Option<&Arc<str>>,
) {
    if let (Some(target), Some(connection_id)) = (target.as_local(), bridge_connection_id) {
        target
            .clear_session_bridge(child_session_id, connection_id.clone())
            .await;
    }
    let _ = session_ref.shutdown().await;
}

// ══════════════════════════════════════════════════════════════════════════
//  Kameo-native delegation path (Phase 5)
// ══════════════════════════════════════════════════════════════════════════

/// Execute delegation using the `AgentHandle` trait.
///
/// This creates sessions via `AgentHandle::create_delegation_session()`. History and
/// planning context are exchanged via kameo messages (`GetHistory`,
/// `SetPlanningContext`), so this path works for both local and remote sessions.
pub fn resolve_delegate_provider_node(
    endpoints: &dyn querymt_agent_kernel::extension::EndpointResolver,
    override_node_id: Option<&str>,
    routed_node_id: Option<String>,
) -> Result<Option<String>, String> {
    match override_node_id {
        Some(node_id) => endpoints.parse_provider_node(node_id).map(Some),
        None => Ok(routed_node_id),
    }
}

fn reasoning_effort_from_llm_config(
    config: &querymt_agent_kernel::session::store::LLMConfig,
) -> Result<Option<ReasoningEffort>, serde_json::Error> {
    let Some(value) = config
        .params
        .as_ref()
        .and_then(|params| params.get("reasoning_effort"))
    else {
        return Ok(None);
    };

    serde_json::from_value(value.clone())
}

/// Build the accounting operation for one delegation summary.
async fn summary_operation(
    ctx: &DelegationContext,
    summarizer: &super::summarizer::DelegationSummarizer,
    parent_session_id: &str,
    cycle_id: Option<&str>,
) -> Result<
    querymt_agent_services::accounting::AttemptOperation,
    querymt_agent_services::accounting::AccountingError,
> {
    let accounting = ctx.event_sink.session_accounting(parent_session_id).await?;
    let cycle = match cycle_id {
        Some(id) => {
            querymt_agent_services::accounting::CycleAccounting::with_id(accounting.clone(), id)
        }
        None => querymt_agent_services::accounting::CycleAccounting::begin_maintenance(
            accounting.clone(),
        ),
    };
    let recorder = Arc::new(
        querymt_agent_services::accounting::AttemptRecorder::with_projection(
            ctx.event_sink.session_stream(parent_session_id),
            accounting,
        ),
    );
    Ok(summarizer
        .attempt_operation(recorder, &cycle)
        .with_budget_pricing(ctx.budget_pricing.clone())
        .with_budget_cap(ctx.budget_cap_usd))
}

/// How a delegation run ended. The run only does the delegation's work;
/// [`finish_delegation`] claims the terminal status and reports it.
enum RunEnd {
    /// The delegate finished and its result was captured.
    Completed {
        summary: String,
    },
    Failed(Failure),
    /// Cancelled or stalled, noticed by the run or cut off by
    /// [`supervise_delegation`].
    Stopped(StopCause),
}

/// A failed run, as [`fail_delegation`] reports it.
struct Failure {
    message: String,
    /// Whether the failure hook runs, with the delegate's target, objective
    /// and execution cwd. A delegation that was never admitted has none.
    hooks: bool,
    execution_cwd: Option<PathBuf>,
}

impl Failure {
    /// A failure before the delegation was admitted: no hook runs.
    fn bare(message: impl Into<String>) -> Self {
        Self {
            message: message.into(),
            hooks: false,
            execution_cwd: None,
        }
    }

    /// A failure of an admitted delegation, reported to the failure hook
    /// with the delegate's execution cwd once it has one.
    fn reported(message: impl Into<String>, execution_cwd: Option<PathBuf>) -> Self {
        Self {
            message: message.into(),
            hooks: true,
            execution_cwd,
        }
    }
}

/// The longest a terminal step waits on another actor or node (stopping the
/// child's turn, resolving the child): a delegation's terminal report and its
/// slot never wait on an unresponsive peer.
const TERMINAL_STEP_LIMIT: Duration = Duration::from_secs(30);

/// Boxed like [`execute_delegation_inner`].
fn execute_delegation(
    ctx: DelegationContext,
    target: MemberAgent,
    parent_session_id: String,
    delegation: Delegation,
    cancel_token: CancellationToken,
) -> futures_util::future::BoxFuture<'static, ()> {
    Box::pin(execute_delegation_unboxed(
        ctx,
        target,
        parent_session_id,
        delegation,
        cancel_token,
    ))
}

/// Runs an admitted, claimed delegation to its end and reports it. This task
/// is never aborted outside shutdown: a cancellation cuts off the run, not
/// the terminal step, so every claimed delegation reports exactly one
/// terminal outcome and leaves the active set.
#[instrument(
    name = "delegation.execute",
    skip(ctx, target, delegation, cancel_token),
    fields(
        parent_session_id = %parent_session_id,
        delegation_id = %delegation.public_id,
        target_agent = %delegation.target_agent_id,
        child_session_id = tracing::field::Empty,
        is_remote = tracing::field::Empty,
        has_summarizer = ctx.delegation_summarizer.is_some(),
        has_routing = ctx.routing_table.is_some(),
    )
)]
async fn execute_delegation_unboxed(
    #[expect(clippy::allow_attributes, reason = "fires in some build configs only")]
    #[allow(unused_mut, reason = "mutated in some build configs only")]
    mut ctx: DelegationContext,
    target: MemberAgent,
    parent_session_id: String,
    delegation: Delegation,
    cancel_token: CancellationToken,
) {
    // Admission does nothing worth waiting for: a cancellation stops it at once.
    let admitted = tokio::select! {
        biased;
        () = cancel_token.cancelled() => None,
        admitted = admit_delegation(&ctx, &target, &delegation) => Some(admitted),
    };
    let end = match admitted {
        None => RunEnd::Stopped(StopCause::Requested),
        Some(Err(error)) => RunEnd::Failed(Failure::bare(format!(
            "delegation authority unavailable: {error}"
        ))),
        Some(Ok((authority, restricted))) => {
            if matches!(authority, TurnAuthority::External(_)) {
                // These optional operations cannot inherit the caller's model
                // or process authority.
                ctx.routing_table = None;
                ctx.delegation_summarizer = None;
                ctx.config.run_verification = false;
            }
            // A peer whose access is revoked cancels the delegation it asked for.
            let revoked = async {
                if let TurnAuthority::External(principal) = &authority {
                    let _ = principal.revoked(None).await;
                    return;
                }
                std::future::pending::<()>().await
            };
            let run = execute_delegation_inner(
                &ctx,
                target.clone(),
                parent_session_id.clone(),
                delegation.clone(),
                cancel_token.clone(),
                &authority,
                restricted,
            );
            supervise_delegation(
                run,
                &cancel_token,
                revoked,
                Duration::from_secs(ctx.config.cancel_grace_secs),
                &delegation.public_id,
            )
            .await
        }
    };
    finish_delegation(&ctx, &parent_session_id, &delegation, end).await;
    ctx.active_delegations
        .lock()
        .await
        .remove(&delegation.public_id);
}

/// The authority the delegation runs under, from the origin stored with it,
/// and whether a peer's grant restricts it to confined execution.
async fn admit_delegation(
    ctx: &DelegationContext,
    target: &MemberAgent,
    delegation: &Delegation,
) -> anyhow::Result<(TurnAuthority, bool)> {
    async {
        let origin = ctx.store.delegation_origin(&delegation.public_id).await?;
        let authority = TurnAuthority::from_stored_origin(
            origin,
            ctx.delegator.config.provider.provider_route(),
        )
        .await?;
        tracing::Span::current().record("authority", authority.origin_label());
        let restricted = if let TurnAuthority::External(principal) = &authority {
            let member = target
                .as_local()
                .ok_or(querymt_agent_kernel::error::AgentError::MeshAccessDenied)?;
            principal.check(None).await?;
            if member.config.has_owner_rules() || ctx.delegator.config.has_owner_rules() {
                return Err(querymt_agent_kernel::error::AgentError::MeshAccessDenied.into());
            }
            let restricted = principal.policy().restricted;
            if restricted
                && (ctx.workspace_service.is_some()
                    || delegation.isolation
                        != querymt_agent_services::worktree::DelegationIsolation::Shared
                    || !member.supports_confined_delegation())
            {
                return Err(querymt_agent_kernel::error::AgentError::MeshAccessDenied.into());
            }
            restricted
        } else {
            false
        };
        Ok::<_, anyhow::Error>((authority, restricted))
    }
    .instrument(tracing::info_span!(
        "delegation.admission",
        authority = tracing::field::Empty,
    ))
    .await
}

/// Runs `run` until it ends or, once the delegation is cancelled (or
/// `revoked` completes, which cancels it), for at most `grace` more. A run
/// that outlasts its grace period is dropped where it stands and ends as
/// stopped.
///
/// The run only does the work; every terminal step comes after this returns,
/// so cutting a run off never loses its report.
///
/// A run that fails after its cancellation was requested ends as stopped: a
/// step that notices the cancellation (a handoff or an allocation refusing to
/// start) fails, but the delegation was cancelled, not failed. A completed run
/// keeps its result.
async fn supervise_delegation(
    run: futures_util::future::BoxFuture<'_, RunEnd>,
    cancel_token: &CancellationToken,
    revoked: impl std::future::Future<Output = ()>,
    grace: Duration,
    delegation_id: &str,
) -> RunEnd {
    let cutoff = async {
        tokio::select! {
            () = cancel_token.cancelled() => {}
            () = revoked => cancel_token.cancel(),
        }
        tokio::time::sleep(grace).await;
    };
    tokio::select! {
        biased;
        end = run => match end {
            RunEnd::Failed(_) if cancel_token.is_cancelled() => {
                RunEnd::Stopped(StopCause::Requested)
            }
            end => end,
        },
        () = cutoff => {
            warn!(
                "Delegation {delegation_id} did not stop within {}s of its cancellation; \
                 cutting it off",
                grace.as_secs()
            );
            RunEnd::Stopped(StopCause::Requested)
        }
    }
}

/// The terminal step of every claimed delegation: claims its terminal status
/// (a lost claim means another path already ended it, and reports nothing),
/// resolves its child and reports the outcome to the parent.
async fn finish_delegation(
    ctx: &DelegationContext,
    parent_session_id: &str,
    delegation: &Delegation,
    end: RunEnd,
) {
    let child = ctx.progress.child.get();
    match end {
        RunEnd::Completed { summary } => {
            complete_delegation(
                ctx,
                parent_session_id,
                &delegation.public_id,
                child,
                summary,
            )
            .await;
        }
        RunEnd::Failed(failure) => {
            // A child the run made but never announced is linked before the
            // failure is reported.
            ctx.progress.announce_child((None, None));
            // However far the run got: a failure before the worktree existed
            // reports none.
            let workspace = ctx.progress.workspace.lock().clone();
            fail_delegation(
                DelegationFailureContext {
                    delegator: &ctx.delegator,
                    store: &ctx.store,
                    hooks: failure.hooks,
                    parent_session_id,
                    delegation_id: &delegation.public_id,
                    target_agent_id: failure.hooks.then_some(delegation.target_agent_id.as_str()),
                    objective: failure.hooks.then_some(delegation.objective.as_str()),
                    child_session: child.map(|child| (&child.target, child.session_id.as_str())),
                    execution_cwd: failure.execution_cwd,
                    workspace: workspace.map(|binding| (ctx.workspace_service.as_ref(), binding)),
                },
                &failure.message,
            )
            .await;
        }
        RunEnd::Stopped(cause) => {
            cancel_delegation(ctx, parent_session_id, &delegation.public_id, cause).await;
        }
    }
}

/// Stops the turn of a cancelled delegation's child (waiting at most
/// [`TERMINAL_STEP_LIMIT`]) and ends the hold on its checkout.
async fn stop_delegation_child(child: &DelegationChild, delegation_id: &str) {
    match tokio::time::timeout(TERMINAL_STEP_LIMIT, child.session.cancel()).await {
        Ok(Ok(())) => {}
        Ok(Err(error)) => warn!(
            "Failed to cancel child session {} of delegation {delegation_id}: {error}",
            child.session_id
        ),
        Err(_) => warn!(
            "Child session {} of delegation {delegation_id} did not take its cancellation \
             within {}s",
            child.session_id,
            TERMINAL_STEP_LIMIT.as_secs()
        ),
    }
    release_delegate_checkout(&child.target, &child.session_id);
}

/// Settles the child of a cancelled delegation once no session creation is
/// under way: a session the creating task made is stopped, its checkout hold
/// ended and the child resolved, so the delegation leaves no running,
/// unresolved session behind. Waits for the creation without a limit:
/// callers run it where nothing has to end in time.
async fn settle_cancelled_child(progress: &DelegationProgress, delegation_id: &str) {
    drop(progress.creation.lock().await);
    let Some(child) = progress.child.get() else {
        return;
    };
    progress.announce_child((None, None));
    stop_delegation_child(child, delegation_id).await;
    progress.resolve(delegation_id).await;
}

/// Finishes what a cancelled delegation's terminal step could not wait for: a
/// session creation that outlasted [`TERMINAL_STEP_LIMIT`] is settled once it
/// ends ([`settle_cancelled_child`]). The delegation itself was already
/// reported.
fn settle_late_creation(progress: Arc<DelegationProgress>, delegation_id: String) {
    tokio::spawn(
        async move { settle_cancelled_child(&progress, &delegation_id).await }.in_current_span(),
    );
}

/// Reports a completed delegation with its result.
async fn complete_delegation(
    ctx: &DelegationContext,
    parent_session_id: &str,
    delegation_id: &str,
    child: Option<&DelegationChild>,
    summary: String,
) {
    if let Some(child) = child {
        release_delegate_checkout(&child.target, &child.session_id);
    }
    match ctx
        .store
        .transition_delegation_status(
            delegation_id,
            DelegationStatus::Running,
            DelegationStatus::Complete,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => return,
        Err(_) => {
            warn!("Failed to persist delegation completion");
            return;
        }
    }
    if let Some(child) = child {
        resolve_terminal_delegate_attempt(
            &ctx.delegator,
            &child.target,
            &child.session_id,
            delegation_id,
        )
        .await;
    }
    report_terminal(
        &ctx.delegator.config.event_sink,
        parent_session_id,
        AgentEventKind::DelegationCompleted {
            delegation_id: delegation_id.to_owned(),
            result: Some(summary),
        },
    )
    .await;
}

/// Reports a stopped delegation: stops its child's turn, claims `Cancelled`,
/// resolves the child, removes a fresh worktree the delegate never changed,
/// and publishes `DelegationCancelled` with the stop reason and what became
/// of the worktree.
///
/// A fresh worktree the delegate never changed holds nothing to continue
/// from: removing it lets a retry start clean instead of leaving a second,
/// identical checkout behind. Anything changed is retained, and the reason
/// the parent model reads says where the work is and how to continue in it.
async fn cancel_delegation(
    ctx: &DelegationContext,
    parent_session_id: &str,
    delegation_id: &str,
    cause: StopCause,
) {
    ctx.activity.stage(Some(
        querymt_agent_services::control::delegation_notifications::DelegationStage::CancelRequested,
    ));
    // The whole terminal step shares one grace period: what is left of it
    // when the child is stopped is all the worktree cleanup may wait. The
    // store writes and reads that report the delegation (its status claim,
    // the worktree's record for the reason) are not cut off: like those of
    // every other terminal path, they decide what is reported.
    let cleanup_deadline =
        tokio::time::Instant::now() + Duration::from_secs(ctx.config.cancel_grace_secs);
    // A run cut off while its session was being created leaves that to its
    // own task (see `spawn_workspace_session`): what it made is the child
    // below. When it does not settle in time, the report says the worktree
    // may belong to a session that is not usable yet, and the child is
    // stopped and resolved once the creation ends.
    let creation_settled = ctx.progress.creation_settled().await;
    if !creation_settled {
        warn!(
            "The session of delegation {delegation_id} was still being created {}s after its \
             cancellation; reporting without it",
            TERMINAL_STEP_LIMIT.as_secs()
        );
        settle_late_creation(Arc::clone(&ctx.progress), delegation_id.to_owned());
    }
    if let Some(child) = ctx.progress.child.get() {
        // A child the run never announced (cut off before it could) is
        // linked before the cancellation is reported.
        ctx.progress.announce_child((None, None));
        stop_delegation_child(child, delegation_id).await;
    }
    match ctx
        .store
        .transition_delegation_status(
            delegation_id,
            DelegationStatus::Running,
            DelegationStatus::Cancelled,
        )
        .await
    {
        Ok(true) => {}
        Ok(false) => return,
        Err(_) => {
            warn!("Failed to update delegation status to Cancelled");
            return;
        }
    }
    ctx.progress.resolve(delegation_id).await;

    let recorded = ctx.progress.workspace.lock().clone();
    let workspace = match (recorded, &ctx.workspace_service) {
        (Some(binding), _) => Some(binding),
        // A run cut off inside its allocation has not recorded the worktree
        // yet; one allocated for this delegation is registered under its id.
        (None, Some(service)) if ctx.handoff_from.is_none() => {
            match service
                .registry()
                .get_workspace_by_delegation(delegation_id)
                .await
            {
                Ok(Some(record)) => service.binding_for(record).ok(),
                _ => None,
            }
        }
        (None, _) => None,
    };
    // A worktree taken over by handoff is never removed here: an earlier
    // delegation owns its history. Nor is one whose session may still be
    // starting. Only the attempt's own worktree goes: the session that owns
    // it is the attempt's child (none: the worktree never had an owner).
    let removed = match (&workspace, &ctx.workspace_service) {
        (Some(binding), Some(service)) if ctx.handoff_from.is_none() && creation_settled => {
            remove_unchanged_workspace(
                &ctx.delegator,
                service,
                binding,
                ctx.progress
                    .child
                    .get()
                    .map(|child| child.session_id.as_str()),
                cleanup_deadline,
            )
            .await
        }
        _ => false,
    };
    let retention = match workspace.as_ref() {
        Some(binding) if removed => removed_workspace_note(binding),
        binding => workspace_note(ctx.workspace_service.as_ref(), binding, !creation_settled).await,
    };
    let reason = match (cause.reason(), retention.trim()) {
        (reason, "") => reason,
        (Some(reason), note) => Some(format!("{reason}. {note}")),
        (None, note) => Some(note.to_string()),
    };
    report_terminal(
        &ctx.delegator.config.event_sink,
        parent_session_id,
        AgentEventKind::DelegationCancelled {
            delegation_id: delegation_id.to_owned(),
            reason,
        },
    )
    .await;
    // Surface where the cancelled delegate's files remain recoverable;
    // nothing is integrated.
    if !retention.is_empty() {
        emit_hook_notices(
            &ctx.delegator,
            parent_session_id,
            vec![HookNotice {
                event_name: "delegation_cancelled".to_string(),
                message: retention.trim_start().to_string(),
                is_error: false,
            }],
        );
    }
}

/// The delegation run, built and boxed here so that callers hold a pointer
/// rather than the run's whole state (large in unoptimized builds, where it
/// would add to the stack frame of every caller).
fn execute_delegation_inner<'a>(
    ctx: &'a DelegationContext,
    target: MemberAgent,
    parent_session_id: String,
    delegation: Delegation,
    cancel_token: CancellationToken,
    authority: &'a TurnAuthority,
    restricted: bool,
) -> futures_util::future::BoxFuture<'a, RunEnd> {
    Box::pin(execute_delegation_inner_unboxed(
        ctx,
        target,
        parent_session_id,
        delegation,
        cancel_token,
        authority,
        restricted,
    ))
}

/// The delegation's work, up to its outcome. It reports nothing itself:
/// whatever it created is recorded in `ctx.progress` as it goes, for
/// [`finish_delegation`].
#[expect(clippy::too_many_lines, reason = "baseline debt; split, do not copy")]
async fn execute_delegation_inner_unboxed(
    ctx: &DelegationContext,
    target: MemberAgent,
    parent_session_id: String,
    delegation: Delegation,
    cancel_token: CancellationToken,
    authority: &TurnAuthority,
    restricted: bool,
) -> RunEnd {
    let delegation_id = delegation.public_id.clone();
    let mut planning_context_additions = String::new();
    if let Err(error) = authority.check().await {
        return RunEnd::Failed(Failure::bare(error.to_string()));
    }

    // Isolated delegation fails closed without a workspace service: a
    // requested isolation never falls back to sharing the parent checkout,
    // and no child session is launched.
    if delegation.isolation == querymt_agent_services::worktree::DelegationIsolation::Isolated
        && (ctx.workspace_service.is_none() || !target.supports_local_workspaces())
    {
        return RunEnd::Failed(Failure::reported(
            "isolated delegate execution requires a workspace service and local filesystem execution; no workspace service or unsupported remote target; requested isolation never falls back to shared execution",
            None,
        ));
    }

    // A handoff continues an isolated worktree: it never degrades to a shared
    // checkout, whatever isolation was recorded with the request.
    if ctx.handoff_from.is_some()
        && delegation.isolation != querymt_agent_services::worktree::DelegationIsolation::Isolated
    {
        return RunEnd::Failed(Failure::reported(
            "delegation handoff refused: handoff_from requires isolated execution",
            None,
        ));
    }

    // Resolve everything the delegation inherits from its parent under one
    // span: reasoning effort, effective cwd and, for a fresh isolated
    // delegation, the parent's workspace record. A failure carries the
    // message and the execution cwd to report.
    let resolve_parent_span =
        tracing::info_span!("delegation.resolve_parent", bound = tracing::field::Empty,);
    let resolved: Result<_, (String, Option<PathBuf>)> = async {
        // Snapshot the parent's current per-session setting. UI changes persist this value
        // before returning, so delegation inherits the value active when it starts.
        let parent_reasoning_effort =
            match ctx.store.get_session_llm_config(&parent_session_id).await {
                Ok(Some(config)) => reasoning_effort_from_llm_config(&config).map_err(|err| {
                    (
                        format!(
                            "Failed to read reasoning effort from parent session '{}': {err}",
                            parent_session_id
                        ),
                        None,
                    )
                })?,
                Ok(None) => {
                    return Err((
                        format!(
                            "Parent session '{}' has no LLM configuration",
                            parent_session_id
                        ),
                        None,
                    ));
                }
                Err(err) => {
                    return Err((
                        format!(
                            "Failed to load LLM configuration for parent session '{}': {err}",
                            parent_session_id
                        ),
                        None,
                    ));
                }
            };

        // 1. Create session via AgentHandle trait
        // Resolve the parent's effective cwd through the single session-cwd
        // resolution path (worktree::WorkspaceService::resolve_session_cwd):
        // the durable workspace binding wins over the persisted row cwd, which
        // a fork copies from its source checkout. A bound parent whose
        // workspace cannot be resolved fails the delegation closed — the child
        // is never launched into a shared or source checkout as a fallback.
        let persisted_parent_cwd = match ctx.store.get_session(&parent_session_id).await {
            Ok(Some(session)) => session.cwd,
            Ok(None) => {
                warn!("Parent session not found for cwd lookup, using orchestrator default");
                None
            }
            Err(_) => {
                warn!("Failed to lookup parent session cwd, using orchestrator default");
                None
            }
        };
        let effective_cwd = match ctx.workspace_service.as_ref() {
            Some(service) => service
                .resolve_session_cwd(&parent_session_id, persisted_parent_cwd.clone())
                .await
                .map_err(|err| {
                    (
                        format!("failed to resolve parent execution workspace: {err}"),
                        None,
                    )
                })?,
            None => persisted_parent_cwd,
        }
        .or(ctx.config.cwd.clone());

        // A fresh isolated delegation allocates from the parent's workspace
        // record (a handoff takes over an existing worktree instead). Without a
        // parent cwd the allocation branch fails before it needs the record.
        let parent_record = match ctx.workspace_service.as_ref() {
            Some(service)
                if delegation.isolation
                    == querymt_agent_services::worktree::DelegationIsolation::Isolated
                    && ctx.handoff_from.is_none()
                    && effective_cwd.is_some() =>
            {
                let record = service
                    .registry()
                    .get_workspace_by_session(&parent_session_id)
                    .await
                    .map_err(|err| {
                        (
                            format!("cannot resolve parent workspace: {err}"),
                            effective_cwd.clone(),
                        )
                    })?;
                tracing::Span::current().record("bound", record.is_some());
                record
            }
            _ => None,
        };
        Ok((parent_reasoning_effort, effective_cwd, parent_record))
    }
    .instrument(resolve_parent_span)
    .await;
    let (parent_reasoning_effort, effective_cwd, parent_record) = match resolved {
        Ok(resolved) => resolved,
        Err((error_message, execution_cwd)) => {
            return RunEnd::Failed(Failure::reported(error_message, execution_cwd));
        }
    };
    let source_parent_cwd = effective_cwd.clone();

    // 1a. Isolated delegates allocate their private workspace BEFORE the
    // child session exists; allocation errors fail the delegation closed —
    // the child is never launched into shared execution. The parent's
    // mutation gate is held only around batch baseline capture, never while
    // waiting on the delegate.
    let mut pending_handoff: Option<querymt_agent_services::worktree::PendingHandoff> = None;
    // The shared activity lease taken when the worktree was allocated (DEV-18):
    // while it is held, a collection leaves the unowned checkout alone. A local
    // of this run, so it ends with the run on every path; the creating task
    // takes it over and drops it once the delegate's own hold is in place.
    let mut allocation_lease: Option<
        querymt_agent_services::worktree::gate::CheckoutActivityLease,
    > = None;
    let child_workspace = match (
        delegation.isolation == querymt_agent_services::worktree::DelegationIsolation::Isolated,
        ctx.workspace_service.as_ref(),
    ) {
        // Delegation by handoff: the delegate takes over the worktree of an
        // earlier delegation instead of allocating one. Every refusal fails
        // the delegation before any session exists; the previous owner is
        // untouched and nothing is allocated.
        (true, Some(service)) if ctx.handoff_from.is_some() => {
            let source = ctx.handoff_from.as_deref().unwrap_or_default();
            let refusal = if restricted {
                Some(
                    "handoff_unavailable: a restricted mesh delegation cannot take over a worktree"
                        .to_string(),
                )
            } else if cancel_token.is_cancelled() {
                Some("delegation cancelled".to_string())
            } else {
                None
            };
            let begun = match refusal {
                Some(message) => Err(message),
                None => {
                    let allocate_span = tracing::info_span!(
                        "delegation.allocate_workspace",
                        workspace_id = tracing::field::Empty,
                        handoff = true,
                    );
                    let begun = begin_delegation_handoff(ctx, service, &parent_session_id, source)
                        .instrument(allocate_span.clone())
                        .await;
                    if let Ok((binding, _)) = &begun {
                        allocate_span.record("workspace_id", binding.record.id.as_str());
                    }
                    begun
                }
            };
            match begun {
                Ok((binding, pending)) => {
                    pending_handoff = Some(pending);
                    Some(binding)
                }
                Err(message) => {
                    return RunEnd::Failed(Failure::reported(
                        format!("delegation handoff from '{source}' refused: {message}"),
                        None,
                    ));
                }
            }
        }
        (true, Some(service)) => {
            let Some(parent_cwd) = effective_cwd.clone() else {
                return RunEnd::Failed(Failure::reported(
                    "isolated delegation requested but the parent session has no working directory",
                    None,
                ));
            };
            let allocate_span = tracing::info_span!(
                "delegation.allocate_workspace",
                workspace_id = tracing::field::Empty,
                handoff = false,
            );
            // Gate construction canonicalizes the checkout path: blocking
            // filesystem work stays off the async workers.
            let parent_gate = match parent_record.as_ref() {
                Some(record) => {
                    let storage_root = service.storage_root().to_path_buf();
                    let checkout = record.checkout_path.clone();
                    tokio::task::spawn_blocking(move || {
                        querymt_agent_services::worktree::CheckoutMutationGate::new(
                            storage_root,
                            checkout,
                        )
                        .ok()
                    })
                    .instrument(allocate_span.clone())
                    .await
                    .unwrap_or_else(|error| {
                        warn!("parent checkout gate construction did not complete: {error}");
                        None
                    })
                }
                None => None,
            };
            let batch_id = ctx
                .batch_id
                .clone()
                .unwrap_or_else(|| delegation.public_id.clone());
            match service
                .allocate_for_delegation_checked_leased(
                    &parent_session_id,
                    parent_record.as_ref(),
                    &parent_cwd,
                    parent_gate.as_ref(),
                    &delegation.public_id,
                    Some(batch_id),
                    || async {
                        let cancelled = || {
                            querymt_agent_services::worktree::WorktreeError::InvalidOperation(
                                "delegation cancelled".into(),
                            )
                        };
                        if cancel_token.is_cancelled() {
                            return Err(cancelled());
                        }
                        authority.check().await.map_err(|error| {
                            querymt_agent_services::worktree::WorktreeError::InvalidOperation(
                                error.to_string(),
                            )
                        })?;
                        if cancel_token.is_cancelled() {
                            return Err(cancelled());
                        }
                        Ok(())
                    },
                )
                .instrument(allocate_span.clone())
                .await
            {
                Ok((binding, lease)) => {
                    allocate_span.record("workspace_id", binding.record.id.as_str());
                    allocation_lease = Some(lease);
                    Some(binding)
                }
                Err(err) => {
                    return RunEnd::Failed(Failure::reported(
                        format!("isolated workspace allocation failed: {err}"),
                        None,
                    ));
                }
            }
        }
        (true, None) => unreachable!(
            "the fail-closed gate above rejects isolated delegation without a workspace service"
        ),
        (false, _) => None,
    };
    // A cancellation from here on reports (and may remove) this worktree.
    ctx.progress.workspace.lock().clone_from(&child_workspace);
    // The delegate session always materializes in its own workspace when
    // isolated — never in the parent's checkout.
    let effective_cwd = child_workspace
        .as_ref()
        .map(|binding| binding.effective_cwd.clone())
        .or(effective_cwd);
    let cwd_string = effective_cwd.as_ref().map(|p| p.display().to_string());

    // delegation_start is a post-allocation hook: it identifies the
    // delegate's actual execution root (the child workspace when isolated,
    // the parent's checkout otherwise) rather than the orchestrator default.
    // Its additional context feeds the delegate's planning prompt below.
    let start_hook_span =
        tracing::info_span!("delegation.start_hook", contexts = tracing::field::Empty);
    let start_hook = ctx
        .delegator
        .config
        .raise(DelegationStartRequest {
            session_id: parent_session_id.clone(),
            parent_cwd: source_parent_cwd.clone(),
            turn_id: querymt_agent_core::model::TurnId::new().to_string(),
            cwd: effective_cwd.clone(),
            model: String::new(),
            permission_mode: "default".to_string(),
            delegation_id: delegation.public_id.clone(),
            target_agent_id: delegation.target_agent_id.clone(),
            objective: delegation.objective.clone(),
            context: delegation.context.clone(),
            constraints: delegation.constraints.clone(),
            expected_output: delegation.expected_output.clone(),
            status: "requested".to_string(),
        })
        .instrument(start_hook_span.clone())
        .await;
    match start_hook {
        Ok(result) => {
            start_hook_span.record("contexts", result.additional_contexts.len() as i64);
            emit_hook_notices(&ctx.delegator, &parent_session_id, result.notices);
            if !result.additional_contexts.is_empty() {
                planning_context_additions = format!(
                    "\n\n<hook-added-context>\n{}\n</hook-added-context>",
                    result.additional_contexts.join("\n\n")
                );
            }
        }
        Err(_) => warn!("Delegation start hook failed"),
    }
    let mut handoff_previous_owner: Option<String> = None;
    // A session created in a worktree has its profile route persisted by the
    // task that creates it (see `spawn_workspace_session`).
    let mut route_persisted = false;
    let (child_session_id, session_ref) = match async {
        if restricted {
            let member = target.as_local().ok_or_else(|| {
                querymt_agent_kernel::acp::protocol::Error::from(
                    querymt_agent_kernel::error::AgentError::MeshAccessDenied,
                )
            })?;
            return member
                .create_confined_delegation_session(parent_session_id.clone(), authority)
                .await;
        }
        match (child_workspace.as_ref(), pending_handoff.take()) {
            (Some(binding), Some(pending)) => {
                // Ownership moves inside this call, before the actor starts.
                handoff_previous_owner = Some(pending.previous().to_owned());
                route_persisted = true;
                let seed = handoff_summary_seed(
                    ctx,
                    &parent_session_id,
                    pending.previous(),
                    &delegation.target_agent_id,
                )
                .await;
                spawn_workspace_session(WorkspaceSession {
                    target: target.clone(),
                    delegator: Arc::clone(&ctx.delegator),
                    progress: Arc::clone(&ctx.progress),
                    service: ctx.workspace_service.clone(),
                    binding: binding.clone(),
                    parent_session_id: parent_session_id.clone(),
                    handoff: Some((pending, seed)),
                    route: DelegateRoute::of(ctx, &delegation),
                    allocation_lease: None,
                })
                .await
            }
            (Some(binding), None) => {
                route_persisted = true;
                spawn_workspace_session(WorkspaceSession {
                    target: target.clone(),
                    delegator: Arc::clone(&ctx.delegator),
                    progress: Arc::clone(&ctx.progress),
                    service: ctx.workspace_service.clone(),
                    binding: binding.clone(),
                    parent_session_id: parent_session_id.clone(),
                    handoff: None,
                    route: DelegateRoute::of(ctx, &delegation),
                    allocation_lease: allocation_lease.take(),
                })
                .await
            }
            (None, _) => {
                target
                    .create_delegation_session(
                        &ctx.delegator,
                        cwd_string,
                        parent_session_id.clone(),
                    )
                    .await
            }
        }
    }
    .instrument(tracing::info_span!("delegation.create_session"))
    .await
    {
        Ok(result) => result,
        Err(e) => {
            // A failed creation in the worktree has already failed a fresh
            // worktree (never a handed-over one) on its own task; the
            // worktree's state is added to the report by the terminal step.
            return RunEnd::Failed(Failure::reported(
                format!("Failed to create session via kameo: {e}"),
                child_workspace.as_ref().map(|b| b.effective_cwd.clone()),
            ));
        }
    };
    // From here on the delegation has a child to stop and resolve, however
    // the run ends.
    let _ = ctx.progress.child.set(DelegationChild {
        target: target.clone(),
        session_id: child_session_id.clone(),
        session: session_ref.clone(),
        root: Arc::downgrade(&ctx.delegator),
    });
    // A delegate in a worktree has its checkout held from the moment its
    // session existed (`spawn_workspace_session`) until the delegation
    // reports its terminal state: verification, the history read and the
    // result capture below run there after the delegate's actor went idle.
    // Ownership moved to the delegate (announced on the previous owner's
    // stream by the creating task): refresh the binding so later steps see
    // the delegate as the owner.
    let child_workspace = match (child_workspace, handoff_previous_owner.as_deref()) {
        (Some(binding), Some(_previous)) => Some(match ctx.workspace_service.as_ref() {
            Some(service) => match service.registry().get_workspace(&binding.record.id).await {
                Ok(Some(record)) => service.binding_for(record).unwrap_or(binding),
                _ => binding,
            },
            None => binding,
        }),
        (binding, _) => binding,
    };
    ctx.progress.workspace.lock().clone_from(&child_workspace);

    let mut child_bridge_connection_id = None;
    let parent_bridge = ctx
        .delegator
        .config
        .session_bridges
        .lock()
        .ok()
        .and_then(|bridges| {
            bridges
                .get(&parent_session_id)
                .map(|route| route.bridge.clone())
        });
    // Locally hosted children inherit the parent's connection route so the
    // workspace-query capability follows the delegation. Remote children never
    // get a route (workspace queries are unavailable for remote sessions).
    if let Some(bridge) = parent_bridge
        && !session_ref.is_remote()
        && let Some(target) = target.as_local()
        && let Ok(mut bridges) = target.config.session_bridges.lock()
    {
        child_bridge_connection_id = bridge.connection_id().map(Arc::from);
        bridges.insert(
            child_session_id.clone(),
            querymt_agent_kernel::agent::agent_config::SessionBridgeRoute { bridge },
        );
    }

    if !route_persisted
        && let Some(profile_id) = ctx.profile_id.as_deref()
        && let Err(err) = persist_delegate_runtime_binding(
            ctx.store.as_ref(),
            &parent_session_id,
            &child_session_id,
            profile_id,
            &delegation.target_agent_id,
        )
        .await
    {
        teardown_failed_delegate_session(
            &target,
            &child_session_id,
            &session_ref,
            child_bridge_connection_id.as_ref(),
        )
        .await;
        return RunEnd::Failed(Failure::reported(
            format!("Failed to persist delegate session route: {err}"),
            effective_cwd.clone(),
        ));
    }

    // Record child session info on the parent span.
    let span = tracing::Span::current();
    span.record("child_session_id", child_session_id.as_str());
    span.record("is_remote", session_ref.is_remote());

    // 1b. Apply routing policy from the routing table (if present).
    //     When provider_target = Peer(name) and the peer is resolved,
    //     write the node_id to the session's DB row so SessionProvider
    //     constructs a MeshChatProvider for this session.
    let mut routed_provider_node_id: Option<String> = None;
    if let Some(ref table) = ctx.routing_table {
        let routing_span = tracing::info_span!(
            "delegation.apply_routing",
            provider_node_id = tracing::field::Empty,
        );
        async {
            if let Some(node_id) = table.resolved_provider_node(&delegation.target_agent_id) {
                tracing::Span::current().record("provider_node_id", node_id.as_str());
                routed_provider_node_id = Some(node_id.clone());
                if ctx
                    .store
                    .set_session_provider_node_id(&child_session_id, Some(node_id.as_str()))
                    .await
                    .is_err()
                {
                    warn!(
                        "execute_delegation: failed to set provider_node_id='{}' \
                                 on session {} from routing table",
                        node_id, child_session_id
                    );
                } else {
                    debug!(
                        "execute_delegation: set provider_node_id='{}' on session {} \
                                 for agent '{}' from routing table",
                        node_id, child_session_id, delegation.target_agent_id
                    );
                }
            }
        }
        .instrument(routing_span)
        .await;
    }

    let route_overrides = match ctx
        .delegate_model_overrides
        .resolve(
            ctx.store.as_ref(),
            &parent_session_id,
            &delegation.target_agent_id,
        )
        .await
    {
        Ok(overrides) => overrides,
        Err(error) => {
            teardown_failed_delegate_session(
                &target,
                &child_session_id,
                &session_ref,
                child_bridge_connection_id.as_ref(),
            )
            .await;
            return RunEnd::Failed(Failure::reported(
                format!("Failed to read delegate model assignment: {error}"),
                effective_cwd.clone(),
            ));
        }
    };
    if let Some(model_override) = route_overrides.model {
        let provider_node_id = match ctx.delegator.ports().endpoint_resolver() {
            None => Ok(None),
            Some(endpoints) => resolve_delegate_provider_node(
                endpoints.as_ref(),
                model_override.node_id.as_deref(),
                routed_provider_node_id,
            ),
        };
        let provider_node_id = match provider_node_id {
            Ok(provider_node_id) => provider_node_id,
            Err(error_message) => {
                teardown_failed_delegate_session(
                    &target,
                    &child_session_id,
                    &session_ref,
                    child_bridge_connection_id.as_ref(),
                )
                .await;
                return RunEnd::Failed(Failure::reported(error_message, effective_cwd.clone()));
            }
        };
        let model_selection = querymt_agent_kernel::agent::session_control::SessionModelSelection {
            model_id: model_override.model_id.clone(),
            provider_node_id,
        };
        if let Err(err) = session_ref.set_session_model(model_selection).await {
            let error_message = format!(
                "Failed to apply model '{}' to delegate '{}': {err}",
                model_override.model_id, delegation.target_agent_id
            );
            teardown_failed_delegate_session(
                &target,
                &child_session_id,
                &session_ref,
                child_bridge_connection_id.as_ref(),
            )
            .await;
            return RunEnd::Failed(Failure::reported(error_message, effective_cwd.clone()));
        }
    }

    // Apply this after any model override because SetSessionModel rebuilds the
    // child's LLM configuration. No role override inherits the parent's current setting.
    let delegate_reasoning_effort = route_overrides
        .reasoning_effort
        .map_or(parent_reasoning_effort, |effort| effort.session_effort());
    if let Err(err) = session_ref
        .set_reasoning_effort(delegate_reasoning_effort)
        .await
    {
        let error_message = format!(
            "Failed to apply reasoning effort for delegate '{}': {err}",
            delegation.target_agent_id
        );
        teardown_failed_delegate_session(
            &target,
            &child_session_id,
            &session_ref,
            child_bridge_connection_id.as_ref(),
        )
        .await;
        return RunEnd::Failed(Failure::reported(error_message, effective_cwd.clone()));
    }

    let selected_model = match session_ref.get_session_control().await {
        Ok(control) => (
            Some(control.effective_model.model_id),
            control.effective_model.provider_node_id,
        ),
        Err(_) => {
            // Provenance only: the child is already created, routed, and configured.
            // Missing selected_model_id is allowed on SessionForked. If confirmed
            // model identity later becomes a hard execution/audit precondition,
            // consider failing the delegation here instead of degrading.
            tracing::warn!(
                delegation_id = %delegation.public_id,
                child_session_id = %child_session_id,
                target_agent_id = %delegation.target_agent_id,
                "Failed to confirm delegate model"
            );
            (None, None)
        }
    };

    ctx.progress.announce_child(selected_model);

    // 2. Generate and inject planning summary via kameo message
    if let Some(ref summarizer) = ctx.delegation_summarizer {
        let history = async {
            match ctx.store.get_effective_history(&parent_session_id).await {
                Ok(history) => {
                    tracing::Span::current().record("message_count", history.len() as u64);
                    Some(history)
                }
                Err(_) => {
                    warn!("Failed to load parent history for summary");
                    None
                }
            }
        }
        .instrument(tracing::info_span!(
            "delegation.fetch_parent_history",
            message_count = tracing::field::Empty,
        ))
        .await;

        if let Some(history) = history {
            // Explicit ownership: the summary charges the parent cycle that
            // requested the delegation. Events from before cycle ids existed
            // have none, so such a summary is charged to a dedicated
            // maintenance cycle rather than to whichever cycle is current.
            let operation = match summary_operation(
                ctx,
                summarizer,
                &parent_session_id,
                ctx.requesting_cycle_id.as_deref(),
            )
            .await
            {
                Ok(operation) => Some(operation),
                Err(error) => {
                    warn!("Delegation summary skipped: accounting unavailable: {error}");
                    None
                }
            };
            let summary_span = tracing::info_span!(
                "delegation.summarize",
                history_messages = history.len() as i64,
                summary_bytes = tracing::field::Empty,
                strategy = tracing::field::Empty,
                outcome = tracing::field::Empty,
            );
            let summary = async {
                let Some(operation) = operation.as_ref() else {
                    tracing::Span::current().record("outcome", "skipped");
                    return None;
                };
                match summarizer
                    .summarize(&history, &delegation.objective, operation)
                    .await
                {
                    Ok(summary) => {
                        tracing::Span::current().record("summary_bytes", summary.len() as i64);
                        Some(summary)
                    }
                    // The summarizer records `outcome` on this span for every
                    // failure (a refused dispatch included), so it is not
                    // recorded again here.
                    Err(_) => {
                        // The parent cycle's price cap refused the paid summary
                        // dispatch: nothing was sent. Not a generation failure.
                        if let Some((cap, spent)) = operation.budget_refusal() {
                            warn!(
                                "Delegation summary skipped: price limit reached: ${spent:.4} >= ${cap:.2}"
                            );
                            return None;
                        }
                        warn!("Delegation summary generation failed");
                        // Proceed without summary — graceful degradation
                        None
                    }
                }
            }
            .instrument(summary_span.clone())
            .await;

            if let Some(summary) = summary {
                // Persist only the summary; the event copy still has the pre-claim status.
                if ctx
                    .store
                    .set_delegation_planning_summary(&delegation.public_id, &summary)
                    .await
                    .is_err()
                {
                    warn!("Failed to persist delegation summary");
                }

                // Inject via SetPlanningContext kameo message
                let formatted_summary = format!(
                    "\n\n<planning-context>\n{}{}\n</planning-context>",
                    summary, planning_context_additions
                );
                let summary_bytes = formatted_summary.len() as i64;
                async {
                    if session_ref
                        .set_planning_context(formatted_summary)
                        .await
                        .is_err()
                    {
                        warn!("Failed to inject planning summary via SetPlanningContext");
                        summary_span.record("outcome", "skipped");
                    } else {
                        summary_span.record("outcome", "injected");
                        log::info!(
                            "Injected planning summary into delegate session {} via kameo",
                            child_session_id
                        );
                    }
                }
                .instrument(tracing::info_span!(
                    "delegation.inject_planning_context",
                    summary_bytes = summary_bytes,
                ))
                .await;
            }
        }
    }

    // 3. Send prompt directly via kameo
    let prompt_text = build_delegation_prompt(&delegation);
    let mut prompt_req = PromptRequest::new(
        child_session_id.clone(),
        vec![ContentBlock::Text(TextContent::new(prompt_text))],
    );
    prompt_req.meta = querymt_agent_kernel::acp::trace_context::inject_current_acp_trace_context();

    // The watchdog watches the delegate from the moment the prompt is sent, so
    // its first event cannot be missed. Time before this point is not watched.
    let watchdog_events = ctx
        .config
        .wait_timeout
        .map(|_| ctx.event_sink.fanout().subscribe());
    let delegate_pending = target
        .as_local()
        .map(|handle| handle.pending_elicitations());
    let stop = async {
        let stalled = async {
            match (ctx.config.wait_timeout, watchdog_events) {
                (Some(limit), Some(events)) => {
                    super::watchdog::stalled(events, &child_session_id, limit, delegate_pending)
                        .await
                }
                _ => std::future::pending().await,
            }
        };
        // A requested cancellation never carries a stall reason.
        tokio::select! {
            biased;
            _ = cancel_token.cancelled() => StopCause::Requested,
            report = stalled => StopCause::Stalled(report),
        }
    };

    let prompt_result = match prompt_or_stop(
        querymt_agent_kernel::agent::local_endpoint::prompt_with_authority(
            session_ref.as_ref(),
            prompt_req,
            authority,
        ),
        stop,
    )
    .await
    {
        Ok(result) => result,
        Err(cause) => {
            if let StopCause::Stalled(report) = &cause {
                tracing::warn!(
                    delegation_id = %delegation_id,
                    child_session_id = %child_session_id,
                    limit_secs = report.limit.as_secs_f64(),
                    silent_secs = report.silent_for.as_secs_f64(),
                    last_event = report.last_event.unwrap_or("none"),
                    "delegate stalled; cancelling delegation"
                );
            }
            return RunEnd::Stopped(cause);
        }
    };

    // A delegate whose run did not complete (a limit, a refusal, a reply cut
    // short) is not a success: its output is likely incomplete.
    let premature_end =
        prompt_result.as_ref().ok().and_then(
            |response| match querymt_agent_core::meta::run_outcome(response) {
                Some((RunOutcome::Completed, _)) => None,
                Some((outcome, _)) => Some(outcome.to_string()),
                None => Some("its node did not report how the run ended".to_string()),
            },
        );

    match prompt_result {
        Ok(_) if let Some(reason) = premature_end => {
            let error_message = format!("Delegate stopped prematurely: {reason}");
            warn!(
                "Delegation {} for agent '{}' did not complete: {}",
                delegation_id, delegation.target_agent_id, reason,
            );
            RunEnd::Failed(Failure::reported(error_message, effective_cwd))
        }
        Ok(_) => {
            ctx.activity.stage(Some(
                querymt_agent_services::control::delegation_notifications::DelegationStage::Verifying,
            ));
            // 4. Verification (same as legacy path)
            let verification_passed = async {
                if ctx.config.run_verification {
                    match VerificationSpecBuilder::from_delegation(&delegation) {
                        Some(verification_spec) => {
                            tracing::Span::current().record("has_spec", true);
                            let agent_tool_registry = ctx.tool_registry.clone();
                            let service = VerificationService::new(agent_tool_registry.clone());
                            let verification_context = VerificationContext {
                                session_id: child_session_id.clone(),
                                task_id: delegation.task_id.map(|id| id.to_string()),
                                delegation_id: Some(delegation.public_id.clone()),
                                // Verification runs in the delegate's own
                                // checkout — never the orchestrator default.
                                cwd: effective_cwd.clone(),
                                tool_registry: agent_tool_registry.clone(),
                            };
                            let result = match service
                                .verify(&verification_spec, &verification_context)
                                .await
                            {
                                Ok(()) => true,
                                Err(_) => {
                                    warn!("Verification failed");
                                    false
                                }
                            };
                            tracing::Span::current().record("passed", result);
                            result
                        }
                        None => {
                            tracing::Span::current().record("has_spec", false);
                            tracing::Span::current().record("passed", true);
                            true
                        }
                    }
                } else {
                    tracing::Span::current().record("has_spec", false);
                    tracing::Span::current().record("passed", true);
                    true
                }
            }
            .instrument(tracing::info_span!(
                "delegation.verify",
                has_spec = tracing::field::Empty,
                passed = tracing::field::Empty,
            ))
            .await;

            if !verification_passed {
                let error_message =
                    "Verification failed: The changes did not pass the specified verification checks."
                        .to_string();
                return RunEnd::Failed(Failure::reported(error_message, effective_cwd.clone()));
            }

            ctx.activity.stage(Some(
                querymt_agent_services::control::delegation_notifications::DelegationStage::Finalizing,
            ));
            // 5. Get history for summary via kameo (works for local and remote)
            let mut summary = async {
                let s = match session_ref.get_history().await {
                    Ok(history) => extract_session_summary_from_history(&history),
                    Err(_) => {
                        warn!("Error extracting summary via GetHistory");
                        "Error extracting summary.".to_string()
                    }
                };
                tracing::Span::current().record("summary_bytes", s.len() as u64);
                s
            }
            .instrument(tracing::info_span!(
                "delegation.extract_summary",
                summary_bytes = tracing::field::Empty,
            ))
            .await;

            match ctx
                .delegator
                .config
                .raise(PostDelegationRequest {
                    session_id: parent_session_id.clone(),
                    parent_cwd: source_parent_cwd.clone(),
                    turn_id: querymt_agent_core::model::TurnId::new().to_string(),
                    // Execution hook: identifies the delegate's actual
                    // execution root, not the orchestrator default.
                    cwd: effective_cwd.clone(),
                    model: String::new(),
                    permission_mode: "default".to_string(),
                    delegation_id: delegation.public_id.clone(),
                    target_agent_id: delegation.target_agent_id.clone(),
                    child_session_id: child_session_id.clone(),
                    objective: delegation.objective.clone(),
                    status: "complete".to_string(),
                    summary: summary.clone(),
                    verification_passed,
                })
                .await
            {
                Ok(result) => {
                    emit_hook_notices(&ctx.delegator, &parent_session_id, result.notices);
                    if !result.additional_contexts.is_empty() {
                        summary =
                            format!("{}\n\n{}", summary, result.additional_contexts.join("\n\n"));
                    }
                }
                Err(_) => warn!("Post-delegation hook failed"),
            }

            // 4b. Retain the delegate's uncommitted work as an immutable,
            // baseline-relative review artifact before announcing
            // completion. A capture error is disclosed but never fails the
            // delegation or removes the workspace: the checkout and its
            // files stay retained for manual recovery.
            if let (Some(binding), Some(service)) =
                (child_workspace.as_ref(), ctx.workspace_service.as_ref())
            {
                match service
                    .publish_delegation_result(
                        &binding.record,
                        &binding.effective_cwd,
                        Some(&binding.mutation_gate),
                        Some(
                            if ctx.config.run_verification
                                && VerificationSpecBuilder::from_delegation(&delegation).is_some()
                            {
                                querymt_agent_services::worktree::ResultVerificationStatus::Passed
                            } else {
                                querymt_agent_services::worktree::ResultVerificationStatus::Skipped
                            },
                        ),
                        // This run published it; after a handoff it is not
                        // the worktree's own delegation, and acceptance
                        // judges this run's status.
                        Some(&delegation.public_id),
                    )
                    .await
                {
                    Ok(provenance) => {
                        // Completion output carries the baseline-relative
                        // review (changed paths and kinds) or an explicit
                        // reference to it — never just an opaque commit id —
                        // and never claims the result was integrated.
                        let review = service
                            .review_result(&binding.record, &provenance)
                            .await
                            .ok();
                        match review {
                            Some(review) => {
                                let next_step = if review.changed_paths.is_empty() {
                                    "The delegate made NO changes relative to its baseline, so \
                                     there is nothing to accept: completion of the run does not \
                                     mean the objective was achieved. Read its summary above; \
                                     if it reports being blocked, resolve that and delegate \
                                     again."
                                        .to_string()
                                } else {
                                    format!(
                                        "After reviewing, integrate it with \
                                         accept_delegation_result(delegation_id=\"{}\", \
                                         result_commit=\"{}\"); do not delegate patch/merge work.",
                                        // The worktree stays named by the
                                        // delegation that created it, also
                                        // after a delegation by handoff.
                                        binding
                                            .record
                                            .ownership
                                            .delegation_id
                                            .as_deref()
                                            .unwrap_or(delegation.public_id.as_str()),
                                        review.result_commit,
                                    )
                                };
                                summary.push_str(&format!(
                                    "\n\nWorkspace result (retained for review; nothing was merged): \
                                     workspace {}, branch {}, result {} (ref {}), captured HEAD {}, \
                                     verification {}. Nothing was integrated yet; review \
                                     remains available through /worktree result {}. {}\n{}",
                                    binding.record.id,
                                    binding.record.branch.as_str(),
                                    review.result_commit,
                                    review.result_ref.as_deref().unwrap_or("(none)"),
                                    review.captured_head,
                                    review
                                        .verification
                                        .map(|v| v.to_string())
                                        .unwrap_or_else(|| "not reported".to_string()),
                                    binding.record.id,
                                    next_step,
                                    review.summary_text(),
                                ));
                            }
                            None => {
                                summary.push_str(&format!(
                                    "\n\nWorkspace result (retained for review; nothing was merged): \
                                     workspace {}, branch {}, result commit {} (ref {}). Review \
                                     via /worktree result {}.",
                                    binding.record.id,
                                    binding.record.branch.as_str(),
                                    provenance.result_commit.as_deref().unwrap_or("(none)"),
                                    provenance.result_ref.as_deref().unwrap_or("(none)"),
                                    binding.record.id,
                                ));
                            }
                        }
                    }
                    Err(err) => {
                        summary.push_str(&format!(
                            "\n\nWorkspace result capture failed: {err}. The isolated \
                             checkout and its files are retained unchanged for manual \
                             recovery; nothing was integrated."
                        ));
                    }
                }
            }

            // Verification, the history read and the result capture are done.
            RunEnd::Completed { summary }
        }
        Err(e) => RunEnd::Failed(Failure::reported(
            format!("Delegation failed: {e}"),
            effective_cwd,
        )),
    }
}

/// What the parent model is told of an isolated delegate's worktree when its
/// delegation ends without a result: where the files are and whether, and how,
/// the work can be continued in it. Empty for shared execution.
///
/// The workspace record is read at the moment of reporting, not taken from
/// the binding the run began with: a worktree can have been failed, archived,
/// left half provisioned or handed to a successor since, and only a `Ready`
/// worktree with an owner can be continued by `handoff_from`. A record that
/// cannot be read is reported as of unknown state, never from the old one.
///
/// The record says where the files are, not that they are still there: a
/// checkout directory that is gone is reported missing, never as retained
/// edits to continue from. Only the directory is looked at; the record is
/// left as it is (a directory that is back later is usable again).
async fn workspace_note(
    service: Option<&Arc<querymt_agent_services::worktree::WorkspaceService>>,
    binding: Option<&querymt_agent_services::worktree::WorkspaceBinding>,
    creation_unsettled: bool,
) -> String {
    let Some(binding) = binding else {
        return String::new();
    };
    let read = match service {
        Some(service) => service.registry().get_workspace(&binding.record.id).await,
        None => Ok(None),
    };
    match read {
        Ok(Some(record)) => workspace_record_note(&record, creation_unsettled),
        // Not readable now: what the run began with names the place, and
        // nothing is claimed of its state.
        Ok(None) | Err(_) => workspace_retention_note(&binding.record, WorktreeReading::Unread),
    }
}

/// [`workspace_note`] for a record just read: also what a stale delegation,
/// which has no binding, is reported with.
fn workspace_record_note(
    record: &querymt_agent_services::worktree::WorkspaceRecord,
    creation_unsettled: bool,
) -> String {
    if !record.checkout_path.is_dir() {
        workspace_retention_note(record, WorktreeReading::CheckoutGone)
    } else if creation_unsettled {
        workspace_retention_note(record, WorktreeReading::CreationUnsettled)
    } else {
        workspace_retention_note(record, WorktreeReading::Current)
    }
}

/// How far a worktree record describes the worktree a report is about.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum WorktreeReading {
    /// Read when the delegation ended.
    Current,
    /// Read when the delegation ended, while the task creating the delegate's
    /// session had not finished: the worktree may still change owner or fail.
    CreationUnsettled,
    /// Not readable when the delegation ended: only where the worktree is
    /// (from the binding the run began with) is known.
    Unread,
    /// Read when the delegation ended, with its checkout directory gone.
    CheckoutGone,
}

/// [`workspace_note`] for a worktree record read as `reading` says.
fn workspace_retention_note(
    record: &querymt_agent_services::worktree::WorkspaceRecord,
    reading: WorktreeReading,
) -> String {
    use querymt_agent_services::worktree::WorkspaceLifecycle as State;
    let id = &record.id;
    let place = format!(
        "The isolated workspace {id} at {} (branch {})",
        record.checkout_path.display(),
        record.branch.as_str(),
    );
    // The checkout directory is gone: nothing says the edits survived.
    let missing = || {
        format!(
            " {place} is missing: its checkout directory no longer exists, so it cannot be \
             continued by `handoff_from`; check it with `/worktree status {id}`. Nothing \
             was integrated."
        )
    };
    match reading {
        WorktreeReading::Current => {}
        // The states that would claim retained files; the others (being
        // provisioned or removed, removed) say for themselves what is left.
        WorktreeReading::CheckoutGone
            if matches!(
                record.lifecycle,
                State::Ready | State::Failed | State::Archived | State::Missing
            ) =>
        {
            return missing();
        }
        WorktreeReading::CheckoutGone => {}
        WorktreeReading::CreationUnsettled => {
            let owner = match &record.ownership.owner_session_id {
                Some(owner) => format!("its owner is session {owner}"),
                None => "it has no owner yet".to_string(),
            };
            return format!(
                " {place} was still being taken over by this delegation's session when the \
                 delegation was reported ({owner}). Its state is not final: do not delegate \
                 from it by `handoff_from` until `/worktree status {id}` shows it ready with \
                 an owner. Nothing was integrated and its files remain recoverable."
            );
        }
        WorktreeReading::Unread => {
            return format!(
                " {place} could not be inspected when the delegation ended, so its state is \
                 unknown: check it with `/worktree status {id}` before continuing in it. \
                 Nothing was integrated."
            );
        }
    }
    match (
        record.lifecycle,
        record.ownership.owner_session_id.is_some(),
    ) {
        (State::Ready, true) => {
            // A worktree stays recorded under the delegation that created it,
            // also when a later delegation continued in it.
            let continue_hint = match &record.ownership.delegation_id {
                Some(id) => format!(
                    " To continue the work in it, delegate again with `handoff_from` = {id}."
                ),
                None => String::new(),
            };
            format!(
                " {place} is retained with all its edits; nothing was integrated and \
                 the files remain recoverable.{continue_hint}"
            )
        }
        (State::Ready, false) => format!(
            " {place} is retained unused: no session owns it, so it cannot be continued by \
             `handoff_from`. Nothing was integrated and the files remain recoverable."
        ),
        (State::Provisioning, _) => format!(
            " {place} was still being provisioned when the delegation ended; it cannot be \
             continued by `handoff_from` until `/worktree recover {id}` has completed its \
             provisioning. Nothing was integrated."
        ),
        (State::Archived, _) => format!(
            " {place} was archived; its files remain recoverable, but it cannot be \
             continued by `handoff_from`. Nothing was integrated."
        ),
        (State::Removing, _) => format!(
            " {place} was being removed when the delegation ended and cannot be continued \
             by `handoff_from`; `/worktree recover {id}` completes an interrupted removal. \
             Nothing was integrated."
        ),
        (State::Removed, _) => format!(" {place} was removed. Nothing was integrated."),
        (State::Failed, _) => format!(
            " {place} is failed; its files remain recoverable, but it cannot be continued \
             by `handoff_from`. Nothing was integrated."
        ),
        (State::Missing, _) => missing(),
    }
}

/// Note for a cancelled delegation whose unchanged worktree was removed: there
/// is nothing to continue in, so a retry is an ordinary new delegation.
fn removed_workspace_note(binding: &querymt_agent_services::worktree::WorkspaceBinding) -> String {
    format!(
        " The isolated workspace {} had no changes and was removed. Delegate again \
         without `handoff_from`: a retry starts from a fresh worktree.",
        binding.record.id,
    )
}

/// Removes the worktree of a cancelled delegate when it holds nothing: it is
/// at its baseline commit and has no uncommitted, untracked or ignored file.
/// Returns whether it was removed. Every doubt keeps the worktree: a failed
/// status, a changed checkout, another owner or a refused removal all return
/// `false`, and the report then reads the worktree's actual state.
///
/// `owner` is the session of the cancelled attempt (`None`: it never had one);
/// a worktree that another session owns is not touched.
///
/// The first look spares a changed worktree's owner from being stopped; it
/// decides nothing. [`WorktreeOps::remove_if_unchanged`] checks again once the
/// owner is stopped and before anything changes, so a delegate that wrote
/// after this look leaves its worktree `Ready`.
///
/// The cancelled delegate's turn may still be winding down; removal is
/// retried while the owner is active, and everything that waits (the reads
/// of the record and the checkout included) ends at `deadline`, so the
/// report is not held up past it. Once the workspace starts to change, the
/// removal runs to its end.
///
/// [`WorktreeOps::remove_if_unchanged`]: querymt_agent_services::worktree::WorktreeOps::remove_if_unchanged
async fn remove_unchanged_workspace(
    host: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    service: &Arc<querymt_agent_services::worktree::WorkspaceService>,
    binding: &querymt_agent_services::worktree::WorkspaceBinding,
    owner: Option<&str>,
    deadline: tokio::time::Instant,
) -> bool {
    const RETRY_EVERY: Duration = Duration::from_millis(250);
    let id = binding.record.id.clone();
    // The record and the checkout are read within the deadline as one: a
    // store busy with other sessions holds up neither the report nor the
    // delegation slot.
    let look = async {
        let record = service
            .registry()
            .get_workspace(&id)
            .await
            .map_err(|error| error.to_string())?
            .ok_or_else(|| "it is no longer registered".to_string())?;
        service
            .manager()
            .status(&record)
            .await
            .map_err(|error| error.to_string())
    };
    match tokio::time::timeout_at(deadline, look).await {
        Ok(Ok(status)) if status.is_unchanged() => {}
        Ok(Ok(_)) => return false,
        Ok(Err(error)) => {
            warn!("Could not inspect the cancelled delegate's workspace {id}: {error}");
            return false;
        }
        Err(_) => {
            debug!("Kept the cancelled delegate's workspace {id}: not inspected in time");
            return false;
        }
    }
    let ops = querymt_agent_services::worktree::WorktreeOps::new(service.clone());
    let target = querymt_agent_services::worktree::WorkspaceTarget::Workspace(id.to_string());
    loop {
        match ops
            .remove_if_unchanged(&**host, &target, owner, deadline)
            .await
        {
            Ok(_) => return true,
            Err(error) if error.code() == "owner_active" => {
                if tokio::time::Instant::now() + RETRY_EVERY >= deadline {
                    return false;
                }
                tokio::time::sleep(RETRY_EVERY).await;
            }
            Err(error)
                if matches!(
                    error.code(),
                    "workspace_changed"
                        | "not_owner"
                        | "workspace_not_ready"
                        | "inspection_timeout"
                ) =>
            {
                debug!("Kept the cancelled delegate's workspace {id}: {error}");
                return false;
            }
            Err(error) => {
                warn!("Kept the cancelled delegate's workspace {id}: {error}");
                return false;
            }
        }
    }
}

/// What [`spawn_workspace_session`] needs, owned: it runs on a task that
/// outlives the delegation run.
struct WorkspaceSession {
    target: MemberAgent,
    delegator: Arc<querymt_agent_kernel::agent::AgentRuntime>,
    progress: Arc<DelegationProgress>,
    service: Option<Arc<querymt_agent_services::worktree::WorkspaceService>>,
    binding: querymt_agent_services::worktree::WorkspaceBinding,
    parent_session_id: String,
    /// A handoff: the pending transfer and the previous owner's summary to
    /// seed. `None` for a fresh worktree.
    handoff: Option<(
        querymt_agent_services::worktree::PendingHandoff,
        Option<String>,
    )>,
    /// The profile route to persist for the session (`None`: the
    /// orchestrator has no profile). Persisted by the creating task, so a
    /// session that outlives a cut-off run still restores under its
    /// profile, delegate role and provider locks.
    route: Option<DelegateRoute>,
    /// The shared lease taken at allocation (DEV-18); `None` for a handoff.
    /// Dropped by the creating task as soon as the delegate's own hold is
    /// taken, or when creation fails. Never stored anywhere else.
    allocation_lease: Option<querymt_agent_services::worktree::gate::CheckoutActivityLease>,
}

/// What [`persist_delegate_runtime_binding`] needs, owned.
struct DelegateRoute {
    store: Arc<dyn SessionStore>,
    profile_id: String,
    agent_id: String,
}

impl DelegateRoute {
    fn of(ctx: &DelegationContext, delegation: &Delegation) -> Option<Self> {
        ctx.profile_id.as_ref().map(|profile_id| Self {
            store: Arc::clone(&ctx.store),
            profile_id: profile_id.clone(),
            agent_id: delegation.target_agent_id.clone(),
        })
    }
}

/// Creates the delegate's session in its worktree on a task of its own and
/// waits for it.
///
/// Creating the session moves ownership of the worktree to it (the handoff's
/// transfer, or the owner binding) and the session only becomes usable some
/// steps later. A cancellation cuts the delegation run off at an await point;
/// were the creation part of the run it could be dropped between the two,
/// leaving the previous owner without its worktree and the successor unable to
/// start, with nothing that knows it. This task is not dropped with the run:
/// it ends with the session created (recorded as the delegation's child with
/// its checkout held, and a handoff announced) or failed (a fresh worktree is
/// marked failed), and
/// [`DelegationProgress::creation_settled`] tells the terminal step when it is
/// done.
async fn spawn_workspace_session(
    session: WorkspaceSession,
) -> Result<
    (
        String,
        std::sync::Arc<dyn querymt_agent_kernel::extension::SessionEndpoint>,
    ),
    querymt_agent_kernel::acp::protocol::Error,
> {
    // Taken before the spawn, with no await between them: a terminal step that
    // finds the lock free knows no creation is under way.
    let creating = Arc::clone(&session.progress.creation).lock_owned().await;
    let task = tokio::spawn(
        async move {
            let _creating = creating;
            let WorkspaceSession {
                target,
                delegator,
                progress,
                service,
                binding,
                parent_session_id,
                handoff,
                route,
                allocation_lease,
            } = session;
            let parent_for_route = route.as_ref().map(|_| parent_session_id.clone());
            let previous = handoff
                .as_ref()
                .map(|(pending, _)| pending.previous().to_owned());
            let summary_seeded = handoff.as_ref().is_some_and(|(_, seed)| seed.is_some());
            let created = match handoff {
                Some((pending, seed)) => {
                    target
                        .create_handoff_delegation_session(
                            binding.clone(),
                            parent_session_id,
                            pending,
                            seed,
                        )
                        .await
                }
                None => {
                    target
                        .create_isolated_delegation_session(binding.clone(), parent_session_id)
                        .await
                }
            };
            match created {
                Ok((session_id, session_ref)) => {
                    // From here on the delegation has a child to stop and
                    // resolve, however its run ends.
                    let _ = progress.child.set(DelegationChild {
                        target: target.clone(),
                        session_id: session_id.clone(),
                        session: session_ref.clone(),
                        root: Arc::downgrade(&delegator),
                    });
                    // Hold the delegate's checkout until the delegation
                    // reports its terminal state. Taken here, before this
                    // task or the run can wait on anything, so no handoff,
                    // archive or snapshot merge slips in between.
                    *progress.hold.lock() = hold_delegate_checkout(
                        &target,
                        service.as_ref(),
                        Some(&binding),
                        &session_id,
                    );
                    // The delegate's own hold protects the checkout now.
                    drop(allocation_lease);
                    // Persisted here, not by the run: a run cut off while
                    // this task worked would leave a session that restores
                    // under another profile and role.
                    let persisted = match (&route, &parent_for_route) {
                        (Some(route), Some(parent)) => {
                            persist_delegate_runtime_binding(
                                route.store.as_ref(),
                                parent,
                                &session_id,
                                &route.profile_id,
                                &route.agent_id,
                            )
                            .await
                        }
                        _ => Ok(()),
                    };
                    if let Some(previous) = previous {
                        // Best effort, like `/worktree handoff`. A delegation
                        // is not a command the session typed.
                        delegator
                            .announce_ownership_transfer(
                                &previous,
                                binding.record.id.as_str(),
                                &session_id,
                                summary_seeded,
                                None,
                            )
                            .await;
                    }
                    if let Err(error) = persisted {
                        // The session cannot restore as the delegate it is:
                        // stop it. It stays the delegation's child, which the
                        // terminal step releases and resolves.
                        let _ = session_ref.shutdown().await;
                        return Err(querymt_agent_kernel::acp::protocol::Error::internal_error()
                            .data(format!("failed to persist delegate session route: {error}")));
                    }
                    Ok((session_id, session_ref))
                }
                Err(error) => {
                    // No session owns a fresh worktree: mark it failed
                    // (resources retained for explicit recovery or removal)
                    // instead of leaving an orphaned `Ready` one. A handoff
                    // never fails the worktree: it already had an owner, and
                    // the materializer returned or kept ownership consistently.
                    if previous.is_none()
                        && let Some(service) = &service
                    {
                        let _ = service
                            .mark_owner_binding_failed(
                                &binding.record.id,
                                &format!(
                                    "delegate session creation failed; workspace retained \
                                     unused: {error}"
                                ),
                            )
                            .await;
                    }
                    // After the worktree was marked failed (a collection then
                    // sees a failed record, not an unowned ready one), and
                    // before `_creating` is released.
                    drop(allocation_lease);
                    Err(error)
                }
            }
        }
        .in_current_span(),
    );
    match task.await {
        Ok(created) => created,
        Err(join) => Err(
            querymt_agent_kernel::acp::protocol::Error::internal_error().data(format!(
                "the delegate's session creation did not finish: {join}"
            )),
        ),
    }
}

/// Holds an isolated local delegate's session and checkout for the rest of the
/// delegation (see [`querymt_agent_kernel::agent::handle::session_holds`]). `None` for a
/// shared or remote delegate: nothing of theirs can be handed off.
fn hold_delegate_checkout(
    target: &MemberAgent,
    orchestrator_service: Option<&Arc<querymt_agent_services::worktree::WorkspaceService>>,
    child_workspace: Option<&querymt_agent_services::worktree::WorkspaceBinding>,
    child_session_id: &str,
) -> Option<querymt_agent_kernel::agent::handle::session_holds::SessionHold> {
    let binding = child_workspace?;
    let member = target.as_local()?;
    // The lease lives under the storage root of the service the delegate's
    // own actor and the worktree operations use: a member shares its
    // runtime's service, which is the orchestrator's.
    let lease = orchestrator_service.cloned().and_then(|service| {
        querymt_agent_services::worktree::gate::CheckoutActivityLease::acquire(
            service.storage_root(),
            &binding.record.checkout_path,
            false,
        )
        .inspect_err(|err| {
            warn!(
                "delegation: could not take the shared activity lease of {}: {err}",
                binding.record.checkout_path.display()
            );
        })
        .ok()
    });
    Some(member.hold_session(child_session_id, lease))
}

/// Ends the hold of [`hold_delegate_checkout`] before the delegation reports
/// its terminal state: the delegating session may hand the worktree on as
/// soon as it learns that the delegation ended.
fn release_delegate_checkout(target: &MemberAgent, child_session_id: &str) {
    if let Some(member) = target.as_local() {
        member.release_session_hold(child_session_id);
    }
}

/// First half of a delegation by handoff: find the worktree of `source`, check
/// that the delegating session made it, stop its idle owner and hold the
/// checkout. Nothing is created or changed; every refusal names its code.
///
/// The worktree stays recorded under the delegation that created it, so
/// `source` is always that delegation (the id the orchestrator was shown); a
/// handoff delegation's own id has no worktree of its own.
async fn begin_delegation_handoff(
    ctx: &DelegationContext,
    service: &Arc<querymt_agent_services::worktree::WorkspaceService>,
    parent_session_id: &str,
    source: &str,
) -> Result<
    (
        querymt_agent_services::worktree::WorkspaceBinding,
        querymt_agent_services::worktree::PendingHandoff,
    ),
    String,
> {
    match ctx.store.get_delegation(source).await {
        Ok(Some(_)) => {}
        Ok(None) => return Err(format!("unknown_delegation: no delegation '{source}'")),
        Err(err) => return Err(format!("cannot look up delegation '{source}': {err}")),
    }
    let record = match service.registry().get_workspace_by_delegation(source).await {
        Ok(Some(record)) => record,
        Ok(None) => {
            return Err(format!(
                "no_isolated_workspace: delegation '{source}' has no isolated worktree \
                 (it ran in a shared checkout, or only continued another delegation's worktree)"
            ));
        }
        Err(err) => return Err(format!("cannot look up the worktree of '{source}': {err}")),
    };
    if record.ownership.parent_session_id.as_deref() != Some(parent_session_id) {
        return Err(format!(
            "not_parent_session: delegation '{source}' was not made by this session"
        ));
    }
    let ops = querymt_agent_services::worktree::WorktreeOps::new(service.clone());
    let pending = ops
        .begin_handoff(
            &*ctx.delegator,
            &querymt_agent_services::worktree::WorkspaceTarget::Workspace(record.id.to_string()),
        )
        .await
        .map_err(|err| format!("{}: {err}", err.code()))?;
    let binding = service
        .binding_for(pending.record().clone())
        .map_err(|err| format!("cannot bind the worktree: {err}"))?;
    Ok((binding, pending))
}

/// The line added to a seeded summary the previous owner worked past.
const HANDOFF_SUMMARY_CONTINUED: &str =
    "The previous owner continued after this summary; its later edits are in this workspace.";

/// The compaction summary a delegation handoff seeds into its delegate, when
/// the work is being continued.
///
/// A summary is a handoff brief written for the agent that produced it, so it
/// is seeded only when the previous owner (the session that owns the worktree
/// when the handoff begins) is a delegate of `parent_session_id` and either
/// its delegation failed or was cancelled, or it ran the same agent as the new
/// delegation. Anything else (a reviewer after a completed coder, an owner that
/// is not a delegate of this session, an owner never compacted) seeds nothing.
///
/// The previous owner's effective history starts at its latest compaction. A
/// summary followed by more than notices and tool records is labelled, because
/// the owner worked past it. A read failure seeds nothing: the handoff behaves
/// as it did before seeding existed.
async fn handoff_summary_seed(
    ctx: &DelegationContext,
    parent_session_id: &str,
    previous: &str,
    new_target_agent_id: &str,
) -> Option<String> {
    use querymt_agent_core::projection::{FollowKind, request_follows};

    // Which delegation made the previous owner a delegate of this session.
    let journal = ctx.delegator.config.storage.event_journal();
    let pass = querymt_agent_kernel::session::history_window::summarize_history(
        journal.as_ref(),
        parent_session_id,
        None,
        None,
    )
    .await
    .inspect_err(|err| warn!("delegation handoff: cannot read the parent's stream: {err}"))
    .ok()?;
    let delegation_id = pass
        .summary
        .child_sessions
        .iter()
        .find(|child| child.child_session_id == previous)?
        .delegation_id
        .as_deref()?;
    let previous_delegation = ctx.store.get_delegation(delegation_id).await.ok()??;
    let continued_work = matches!(
        previous_delegation.status,
        DelegationStatus::Failed | DelegationStatus::Cancelled
    ) || previous_delegation.target_agent_id == new_target_agent_id;
    if !continued_work {
        return None;
    }

    let history = ctx
        .store
        .get_effective_history(previous)
        .await
        .inspect_err(|err| warn!("delegation handoff: cannot read the previous owner: {err}"))
        .ok()?;
    let summary = history
        .iter()
        .flat_map(|message| message.parts.iter())
        .find_map(|part| match part {
            MessagePart::Compaction { summary, .. } => Some(summary.clone()),
            _ => None,
        })?;
    let summary = if request_follows(&history).answered == FollowKind::CompactionSummary {
        summary
    } else {
        format!("{summary}\n\n{HANDOFF_SUMMARY_CONTINUED}")
    };
    Some(querymt_agent_kernel::session::summary_fit::for_handoff(
        summary, previous,
    ))
}

async fn persist_delegate_runtime_binding(
    store: &dyn SessionStore,
    parent_session_id: &str,
    child_session_id: &str,
    profile_id: &str,
    agent_id: &str,
) -> querymt_agent_kernel::session::error::SessionResult<()> {
    let parent_binding = store.get_session_runtime_binding(parent_session_id).await?;
    let matching_binding = parent_binding
        .as_ref()
        .filter(|binding| binding.profile_id == profile_id);
    store
        .set_session_runtime_binding(
            child_session_id,
            profile_id,
            Some(agent_id),
            matching_binding.and_then(|binding| binding.profile_fingerprint.as_deref()),
            matching_binding.and_then(|binding| binding.provider_lock_digest.as_deref()),
            matching_binding.and_then(|binding| binding.provider_locks_json.as_deref()),
        )
        .await
}

async fn resolve_terminal_delegate_attempt(
    root: &querymt_agent_kernel::agent::AgentRuntime,
    target: &MemberAgent,
    child_session_id: &str,
    delegation_id: &str,
) {
    // Resolution marks the one-shot attempt as finished, not as successful
    // execution. A remote owner that does not answer in time leaves the child
    // open rather than holding up the delegation's report.
    let patched = tokio::time::timeout(
        TERMINAL_STEP_LIMIT,
        target.set_session_lifecycle(
            root,
            child_session_id,
            querymt_agent_kernel::session::lifecycle::SessionLifecyclePatch {
                resolved: Some(true),
                archived: None,
            },
        ),
    )
    .await;
    match patched {
        Ok(Ok(_)) => {}
        Ok(Err(error)) => warn!(
            "Failed to resolve terminal delegation child session for delegation {} child {}: {}",
            delegation_id, child_session_id, error
        ),
        Err(_) => warn!(
            "The owner of child session {child_session_id} of delegation {delegation_id} did \
             not resolve it within {}s; it stays open",
            TERMINAL_STEP_LIMIT.as_secs()
        ),
    }
}

/// Record a failed delegation. Boxed: the delegation run fails at many points,
/// and an unboxed future would take its own stack slot in the run's frame at
/// each of them in unoptimized builds.
fn fail_delegation<'a>(
    ctx: DelegationFailureContext<'a>,
    error_message: &'a str,
) -> futures_util::future::BoxFuture<'a, ()> {
    Box::pin(fail_delegation_unboxed(ctx, error_message))
}

#[instrument(
    name = "delegation.fail",
    skip(ctx, error_message),
    fields(
        delegation_id = %ctx.delegation_id,
        parent_session_id = %ctx.parent_session_id,
    )
)]
async fn fail_delegation_unboxed(ctx: DelegationFailureContext<'_>, error_message: &str) {
    error!("Delegation failed");
    if let Some((target, child_session_id)) = ctx.child_session {
        release_delegate_checkout(target, child_session_id);
    }
    let transitioned = match ctx
        .store
        .transition_delegation_status(
            ctx.delegation_id,
            DelegationStatus::Running,
            DelegationStatus::Failed,
        )
        .await
    {
        Ok(true) => true,
        Ok(false) => match ctx
            .store
            .transition_delegation_status(
                ctx.delegation_id,
                DelegationStatus::Requested,
                DelegationStatus::Failed,
            )
            .await
        {
            Ok(transitioned) => transitioned,
            Err(_) => {
                warn!("Failed to persist delegation failure");
                false
            }
        },
        Err(_) => {
            warn!("Failed to persist delegation failure");
            false
        }
    };
    if !transitioned {
        return;
    }

    if let Some((target, child_session_id)) = ctx.child_session {
        resolve_terminal_delegate_attempt(
            ctx.delegator,
            target,
            child_session_id,
            ctx.delegation_id,
        )
        .await;
    }

    // The hook and the classification see the error itself; the worktree's
    // state is only part of the report.
    let mut hook_contexts = Vec::new();
    if ctx.hooks {
        match ctx
            .delegator
            .config
            .raise(DelegationFailureRequest {
                session_id: ctx.parent_session_id.to_string(),
                turn_id: querymt_agent_core::model::TurnId::new().to_string(),
                // The delegate's execution root once allocated; `None` keeps
                // explicit parent context for pre-allocation failures.
                cwd: ctx.execution_cwd.clone(),
                model: String::new(),
                permission_mode: "default".to_string(),
                delegation_id: ctx.delegation_id.to_string(),
                target_agent_id: ctx.target_agent_id.unwrap_or_default().to_string(),
                objective: ctx.objective.unwrap_or_default().to_string(),
                status: "failed".to_string(),
                error: error_message.to_string(),
                error_type: classify_delegation_error(error_message).0.to_string(),
            })
            .await
        {
            Ok(result) => {
                emit_hook_notices(ctx.delegator, ctx.parent_session_id, result.notices);
                hook_contexts = result.additional_contexts;
            }
            Err(_) => warn!("Delegation failure hook failed"),
        }
    }

    // Where the delegate's worktree stands now that the hold is released and
    // the hook has run: an archive meanwhile is not offered for a handoff.
    let mut failure_message = error_message.to_string();
    if let Some((service, binding)) = &ctx.workspace {
        failure_message.push_str(&workspace_note(*service, Some(binding), false).await);
    }
    if !hook_contexts.is_empty() {
        failure_message = format!("{failure_message}\n\n{}", hook_contexts.join("\n\n"));
    }

    report_terminal(
        &ctx.delegator.config.event_sink,
        ctx.parent_session_id,
        AgentEventKind::DelegationFailed {
            delegation_id: ctx.delegation_id.to_string(),
            error: failure_message,
        },
    )
    .await;
}

/// Records the terminal event of a delegation and waits until the journal has
/// it: the delegation's lease, which the caller holds, must not be released
/// before, or a load elsewhere takes the event for lost and records another.
/// A failed write is repaired by the next load of the parent session.
async fn report_terminal(event_sink: &EventSink, parent_session_id: &str, kind: AgentEventKind) {
    if let Err(error) = event_sink.emit_durable(parent_session_id, kind).await {
        warn!("the end of a delegation of {parent_session_id} was not recorded: {error}");
    }
}

/// The delegation a terminal event ends, and the status it reports.
fn terminal_of(kind: &AgentEventKind) -> Option<(&str, DelegationStatus)> {
    match kind {
        AgentEventKind::DelegationCompleted { delegation_id, .. } => {
            Some((delegation_id, DelegationStatus::Complete))
        }
        AgentEventKind::DelegationFailed { delegation_id, .. } => {
            Some((delegation_id, DelegationStatus::Failed))
        }
        AgentEventKind::DelegationCancelled { delegation_id, .. } => {
            Some((delegation_id, DelegationStatus::Cancelled))
        }
        _ => None,
    }
}

fn is_open(status: DelegationStatus) -> bool {
    matches!(
        status,
        DelegationStatus::Requested | DelegationStatus::Running
    )
}

fn emit_delegation_event(
    delegator: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    session_id: &str,
    kind: AgentEventKind,
) {
    delegator.emit_event(session_id, kind);
}

fn emit_hook_notices(
    delegator: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
    session_id: &str,
    notices: Vec<HookNotice>,
) {
    for notice in notices {
        delegator.emit_event(
            session_id,
            AgentEventKind::HookNotice {
                event_name: notice.event_name,
                message: notice.message,
                is_error: notice.is_error,
            },
        );
    }
}

fn build_delegation_prompt(delegation: &Delegation) -> String {
    let mut prompt_text = format!("Task: {}\n", delegation.objective);
    if let Some(ctx) = &delegation.context {
        prompt_text.push_str(&format!("Context: {}\n", ctx));
    }
    if let Some(constraints) = &delegation.constraints {
        prompt_text.push_str(&format!("\nConstraints: {}\n", constraints));
    }
    if let Some(expected) = &delegation.expected_output {
        prompt_text.push_str(&format!("\nExpected Output: {}\n", expected));
    }
    prompt_text.push_str("\nPlease complete this task and summarize your work.");
    prompt_text
}

pub(crate) fn format_delegation_completion_message(delegation_id: &str, summary: &str) -> String {
    format!(
        "Delegation completed.\n\nDelegation ID: {}\n\n{}\n\n\
         Please review the changes and determine if:\n\
         1. The task is complete and satisfactory\n\
         2. Additional fixes or improvements are needed\n\
         3. Further delegation is required",
        delegation_id, summary
    )
}

pub(crate) fn format_delegation_failure_message(delegation_id: &str, error: &str) -> String {
    let (error_type, remediation) = classify_delegation_error(error);
    format!(
        "Delegation failed.\n\nDelegation ID: {}\n\n\
         Error Type: {}\n\
         Error Details:\n{}\n\n\
         Suggested Next Steps:\n{}\n\n\
         IMPORTANT: Do NOT immediately retry the same approach. \
         Analyze the error and adjust your strategy.",
        delegation_id, error_type, error, remediation
    )
}

fn classify_delegation_error(error: &str) -> (&str, &str) {
    if error.contains("Invalid patch")
        || error.contains("patch: ****")
        || error.contains("Line") && error.contains("mismatch")
    {
        (
            "Patch Application Failure",
            "The patch could not be applied to the file.\n\
          -> Use read_tool to see the current state of the target file\n\
          -> Verify the lines you want to change actually exist as shown in the file\n\
          -> Create a new patch with correct context lines matching the actual file",
        )
    } else if error.contains("Verification failed")
        || error.contains("cargo check")
        || error.contains("compilation")
    {
        (
            "Verification Failure",
            "The code change was applied but does not compile or pass tests.\n\
          -> Read the verification error output carefully\n\
          -> Understand what is wrong with the code\n\
          -> Fix the compilation/test errors with another delegation",
        )
    } else if error.contains("workdir") || error.contains("does not exist") {
        (
            "Invalid Working Directory",
            "The specified path or directory does not exist.\n\
          -> Do NOT specify workdir parameter in patches\n\
          -> Patches apply relative to current directory by default\n\
          -> Verify file paths are correct",
        )
    } else if error.contains("MAX RETRIES") || error.contains("retry") {
        (
            "Too Many Retries",
            "This delegation has been attempted multiple times and keeps failing.\n\
          -> The current approach is not working\n\
          -> Try a completely different strategy\n\
          -> Break down the task into smaller, simpler steps\n\
          -> Consider delegating to a different agent",
        )
    } else {
        (
            "Unknown Error",
            "Review the error details above carefully.\n\
          -> Look for clues about what went wrong\n\
          -> Consider trying a different approach\n\
          -> If the error is unclear, break the task into smaller steps",
        )
    }
}

/// Extract a delegation summary directly from a history slice.
///
/// Works for both local and remote sessions — the caller provides the history.
/// For local sessions, read from store. For remote, via `GetHistory` message.
pub fn extract_session_summary_from_history(history: &[AgentMessage]) -> String {
    let mut summary = String::new();
    summary.push_str("=== Delegate Agent Results ===\n\n");

    // Only the number of tool calls: a per-call list fills the parent's
    // context without telling it anything the delegate's report does not.
    let mut tool_calls = 0usize;
    let mut files_modified = Vec::new();
    let mut patches = Vec::new();
    let mut agent_responses = Vec::new();

    for message in history {
        // Function calls from both legacy parts and canonical structured output.
        tool_calls += message.function_calls().len();
        for part in &message.parts {
            match part {
                MessagePart::ToolResult {
                    tool_name: Some(name),
                    tool_arguments: Some(args),
                    ..
                } => {
                    if matches!(name.as_str(), "write_file" | "delete_file")
                        && let Ok(args_json) = serde_json::from_str::<serde_json::Value>(args)
                        && let Some(path) = args_json.get("path").and_then(|v| v.as_str())
                        && !files_modified.contains(&path.to_string())
                    {
                        files_modified.push(path.to_string());
                    }
                }
                MessagePart::Patch { files, diff, .. } => {
                    patches.push(format!("Files: {}\n\n{}", files.join(", "), diff));
                }
                MessagePart::Text { content }
                    if message.role == ChatRole::Assistant && !content.trim().is_empty() =>
                {
                    agent_responses.push(content.clone());
                }
                MessagePart::Output { output } if message.role == ChatRole::Assistant => {
                    // Structured turn: the visible assistant text lives in the
                    // canonical output; project it the same way
                    // DelegationSummarizer::format_conversation does.
                    if let Some(text) = output.text()
                        && !text.trim().is_empty()
                    {
                        agent_responses.push(text);
                    }
                }
                _ => {}
            }
        }
    }

    if tool_calls > 0 {
        summary.push_str(&format!("Tool calls: {tool_calls}\n\n"));
    }

    if !files_modified.is_empty() {
        summary.push_str("Files modified:\n");
        for file in &files_modified {
            summary.push_str(&format!("  - {}\n", file));
        }
        summary.push('\n');
    }

    if !patches.is_empty() {
        summary.push_str("Patches applied:\n\n");
        for (i, patch) in patches.iter().enumerate() {
            summary.push_str(&format!("Patch {}:\n{}\n\n", i + 1, patch));
        }
    }

    if !agent_responses.is_empty() {
        summary.push_str("Agent's summary:\n");
        summary.push_str(agent_responses.last().unwrap());
        summary.push('\n');
    }

    if tool_calls == 0 && files_modified.is_empty() && patches.is_empty() {
        summary.push_str("(No modifications made)\n");
    }

    summary
}

// ══════════════════════════════════════════════════════════════════════════
//  Tests
// ══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod tests {
    use super::*;
    use crate::AgentInfo;
    use crate::roster::{Member, MemberOrigin, test_roster_on};
    use crate::test_utils::{DelegateBehavior, agent_info, build_delegate_handle};
    use querymt_agent_core::events::EventEnvelope;
    use querymt_agent_kernel::session::backend::StorageBackend;
    use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
    use querymt_agent_kernel::test_utils::MockSessionStore;
    use querymt_agent_services::event_fanout::EventFanout;
    use querymt_agent_services::event_sink::EventSink;

    #[tokio::test]
    async fn workflow_producer_orders_stages_and_keeps_cleanup_visible_with_idle_parent() {
        use kameo::actor::Spawn;
        use querymt_agent_kernel::agent::messages::{GetRuntimeStatus, SessionRuntimePhase};
        use querymt_agent_services::control::delegation_notifications::{
            DelegationActivity, DelegationStage,
        };
        let (plugins, dir) = querymt_agent_kernel::test_utils::empty_plugin_registry().unwrap();
        let storage = Arc::new(
            SqliteStorage::connect(dir.path().join("workflow.db"))
                .await
                .unwrap(),
        );
        let session = storage
            .session_store()
            .create_session(None, None, None, None)
            .await
            .unwrap();
        let config = Arc::new(
            querymt_agent_kernel::agent::agent_config_builder::AgentConfigBuilder::new(
                Arc::new(plugins),
                storage,
                querymt::LLMParams::new()
                    .provider("mock")
                    .model("mock-model"),
            )
            .build(),
        );
        let runtime = querymt_agent_kernel::agent::core::SessionRuntime::new(
            None,
            Default::default(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        );
        let actor = querymt_agent_kernel::agent::session_actor::SessionActor::spawn(
            querymt_agent_kernel::agent::session_actor::SessionActor::new(
                config.clone(),
                session.public_id.clone(),
                runtime,
            ),
        );
        let mut rx = config.subscribe_events();
        let delegation = Delegation {
            isolation: Default::default(),
            id: 1,
            public_id: "workflow-1".into(),
            session_id: session.id,
            task_id: None,
            target_agent_id: "coder".into(),
            objective: "test workflow observation".into(),
            objective_hash: querymt_agent_core::hash::RapidHash::default(),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: None,
            planning_summary: None,
            status: DelegationStatus::Requested,
            retry_count: 0,
            created_at: time::OffsetDateTime::now_utc(),
            completed_at: None,
        };
        config.emit_event(
            &session.public_id,
            AgentEventKind::DelegationRequested {
                delegation,
                tool_call_id: None,
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        );
        let activity = WorkflowActivity::new(
            config.event_sink.clone(),
            session.public_id.clone(),
            "workflow-1".into(),
        );
        let cleanup_owner = activity.clone();
        activity.stage(Some(DelegationStage::Executing));
        activity.stage(Some(DelegationStage::Verifying));
        config
            .event_sink
            .session_stream(&session.public_id)
            .flush()
            .await;
        let status = actor.ask(GetRuntimeStatus).await.unwrap();
        assert_eq!(status.phase, SessionRuntimePhase::Idle);
        assert!(status.active_run_id.is_none());
        assert_eq!(status.delegation_activity.len(), 1);
        assert_eq!(
            status.delegation_activity[0].stage,
            Some(DelegationStage::Verifying)
        );
        config.emit_event(
            &session.public_id,
            AgentEventKind::DelegationCancelled {
                delegation_id: "workflow-1".into(),
                reason: None,
            },
        );
        let entered = Arc::new(std::sync::Barrier::new(2));
        let release = Arc::new(std::sync::Barrier::new(2));
        let enter_hook = entered.clone();
        let release_hook = release.clone();
        *activity.0.before_publish.lock() = Some(Box::new(move || {
            enter_hook.wait();
            release_hook.wait();
        }));
        let normal = activity.clone();
        let normal_thread =
            std::thread::spawn(move || normal.stage(Some(DelegationStage::Finalizing)));
        entered.wait();
        let cancel = activity.clone();
        let (published, observed) = std::sync::mpsc::channel();
        let cancel_thread = std::thread::spawn(move || {
            cancel.request_cancel();
            let _ = published.send(());
        });
        // Old producer can publish cancel while the selected normal stage is paused.
        // A serialized producer instead keeps cancel waiting for that publication.
        let _ = observed.recv_timeout(std::time::Duration::from_millis(100));
        release.wait();
        normal_thread.join().unwrap();
        cancel_thread.join().unwrap();
        config
            .event_sink
            .session_stream(&session.public_id)
            .flush()
            .await;
        let status = actor.ask(GetRuntimeStatus).await.unwrap();
        assert_eq!(
            status.delegation_activity[0].activity,
            DelegationActivity::Live
        );
        assert_eq!(
            status.delegation_activity[0].stage,
            Some(DelegationStage::CancelRequested)
        );
        drop(activity);
        // Async owner cleanup is still live after the workflow task itself leaves.
        assert_eq!(
            config
                .event_sink
                .live_delegation_activity(&session.public_id)
                .len(),
            1
        );
        drop(cleanup_owner);
        config
            .event_sink
            .session_stream(&session.public_id)
            .flush()
            .await;
        assert!(
            actor
                .ask(GetRuntimeStatus)
                .await
                .unwrap()
                .delegation_activity
                .is_empty()
        );
        let mut seqs = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if matches!(event.kind(), AgentEventKind::DelegationStageChanged { .. }) {
                seqs.push(event.session_seq());
            }
        }
        assert_eq!(seqs.len(), 6);
        assert!(seqs[0] > 0 && seqs.windows(2).all(|pair| pair[0] < pair[1]));
        actor.kill();
        actor.wait_for_shutdown().await;
    }

    #[tokio::test]
    async fn locked_profile_delegation_persists_restorable_provider_lock() {
        let storage = SqliteStorage::connect(":memory:".into())
            .await
            .expect("in-memory storage");
        storage
            .set_session_runtime_binding(
                "parent",
                "locked-profile",
                None,
                Some("profile-fingerprint"),
                Some("provider-lock"),
                Some("{\"llama_cpp\":{}}"),
            )
            .await
            .expect("persist parent binding");

        persist_delegate_runtime_binding(&storage, "parent", "child", "locked-profile", "coder")
            .await
            .expect("persist delegate binding");

        let restored = storage
            .get_session_runtime_binding("child")
            .await
            .expect("restore delegate binding")
            .expect("delegate binding");
        assert_eq!(restored.profile_id, "locked-profile");
        assert_eq!(restored.agent_id.as_deref(), Some("coder"));
        assert_eq!(
            restored.profile_fingerprint.as_deref(),
            Some("profile-fingerprint")
        );
        assert_eq!(
            restored.provider_lock_digest.as_deref(),
            Some("provider-lock")
        );
        assert_eq!(
            restored.provider_locks_json.as_deref(),
            Some("{\"llama_cpp\":{}}")
        );
    }

    #[tokio::test]
    async fn unbound_profile_delegation_persists_null_provider_lock() {
        let storage = SqliteStorage::connect(":memory:".into())
            .await
            .expect("in-memory storage");
        persist_delegate_runtime_binding(
            &storage,
            "missing-parent",
            "child",
            "legacy-profile",
            "coder",
        )
        .await
        .expect("persist legacy delegate binding");

        let restored = storage
            .get_session_runtime_binding("child")
            .await
            .expect("restore delegate binding")
            .expect("delegate binding");
        assert_eq!(restored.profile_id, "legacy-profile");
        assert_eq!(restored.profile_fingerprint, None);
        assert_eq!(restored.provider_lock_digest, None);
        assert_eq!(restored.provider_locks_json, None);
    }

    /// A root handle and an empty roster over the same storage.
    async fn root_and_roster() -> (
        Arc<querymt_agent_kernel::agent::AgentRuntime>,
        Arc<AgentRoster>,
        querymt_agent_kernel::test_utils::TestAgent,
        tempfile::TempDir,
    ) {
        let agent = querymt_agent_kernel::test_utils::TestAgent::with_mock_provider(
            querymt_agent_kernel::test_utils::SharedLlmProvider::new(
                querymt_agent_kernel::test_utils::MockLlmProvider::new(),
                vec![],
            ),
        )
        .await;
        let (plugins, dir) =
            querymt_agent_kernel::test_utils::helpers::empty_plugin_registry().unwrap();
        let roster = test_roster_on(Arc::new(plugins), agent.storage.clone());
        (agent.handle.clone(), roster, agent, dir)
    }

    /// An orchestrator for `root` whose store and event sink are replaced.
    fn orchestrator_on(
        root: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
        roster: Arc<AgentRoster>,
        store: Arc<dyn SessionStore>,
        event_sink: Arc<EventSink>,
    ) -> DelegationOrchestrator {
        orchestrator_with(root, roster, &Default::default(), store, event_sink)
    }

    /// [`orchestrator_on`] with explicit delegation settings.
    fn orchestrator_with(
        root: &Arc<querymt_agent_kernel::agent::AgentRuntime>,
        roster: Arc<AgentRoster>,
        settings: &querymt_agent_config::config::DelegationSettings,
        store: Arc<dyn SessionStore>,
        event_sink: Arc<EventSink>,
    ) -> DelegationOrchestrator {
        let mut orchestrator = DelegationOrchestrator::new(root, roster, settings, None);
        orchestrator.store = store;
        orchestrator.event_sink = event_sink;
        orchestrator.tool_registry = Arc::new(ToolRegistry::new());
        orchestrator
    }

    async fn built_member(
        id: &str,
        store: Arc<dyn SessionStore>,
    ) -> (Member, Arc<querymt_agent_kernel::agent::AgentRuntime>) {
        let handle = build_delegate_handle(DelegateBehavior::AlwaysOk, store, None).await;
        (
            Member::built(
                agent_info(id),
                MemberOrigin::Config,
                MemberAgent::Local(handle.clone()),
            ),
            handle,
        )
    }

    /// A session creation that outlasts the terminal step's wait is not left
    /// behind: once the creating task ends, the session it made is stopped,
    /// its checkout hold ended and the child resolved.
    #[tokio::test]
    async fn a_creation_that_outlasts_the_terminal_step_is_settled_afterwards() {
        let fixture = crate::test_utils::DelegateTestFixture::new()
            .await
            .expect("separate planner and owner stores");
        let owner_store = fixture.delegate_storage.session_store();
        let parent = owner_store
            .create_session(None, None, None, None)
            .await
            .expect("owner parent");
        let (child_id, session) = fixture
            .delegate
            .create_delegation_session(None, parent.public_id.clone())
            .await
            .expect("owner child");
        let progress = Arc::new(DelegationProgress::default());
        // The creating task is still at work when the terminal step gives up.
        let creating = Arc::clone(&progress.creation).lock_owned().await;
        settle_late_creation(Arc::clone(&progress), "attempt".to_owned());
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(
            !owner_store
                .get_session_lifecycle(&child_id)
                .await
                .expect("owner lifecycle")
                .resolved,
            "nothing is settled while the creation runs"
        );

        // It ends as `spawn_workspace_session` does: child recorded, checkout held.
        let _ = progress.child.set(DelegationChild {
            target: MemberAgent::Local(fixture.delegate.clone()),
            session_id: child_id.clone(),
            session,
            root: Arc::downgrade(&fixture.delegate),
        });
        *progress.hold.lock() = Some(fixture.delegate.hold_session(&child_id, None));
        assert!(
            fixture
                .delegate
                .session_is_busy(&child_id)
                .await
                .expect("busy")
        );
        drop(creating);

        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let resolved = owner_store
                    .get_session_lifecycle(&child_id)
                    .await
                    .expect("owner lifecycle")
                    .resolved;
                if resolved
                    && !fixture
                        .delegate
                        .session_is_busy(&child_id)
                        .await
                        .expect("busy")
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the late child is resolved and no longer held");
    }

    /// Shutdown aborts a delegation's task while its session is being
    /// created: the creating task goes on, and shutdown's finalizer settles
    /// the session it makes instead of finding no child and leaving it
    /// running and unresolved.
    #[tokio::test]
    async fn shutdown_settles_a_child_created_after_the_abort() {
        let fixture = crate::test_utils::DelegateTestFixture::new()
            .await
            .expect("separate planner and owner stores");
        let owner_store = fixture.delegate_storage.session_store();
        let parent = owner_store
            .create_session(None, None, None, None)
            .await
            .expect("owner parent");
        let delegation = owner_store
            .create_delegation(Delegation {
                isolation: Default::default(),
                id: 0,
                public_id: String::new(),
                session_id: parent.id,
                task_id: None,
                target_agent_id: "coder".to_string(),
                objective: "shutdown during creation".to_string(),
                objective_hash: querymt_agent_core::hash::RapidHash::new(
                    b"shutdown during creation",
                ),
                context: None,
                constraints: None,
                expected_output: None,
                verification_spec: None,
                planning_summary: None,
                // Shutdown claimed the terminal status after the abort.
                status: DelegationStatus::Cancelled,
                retry_count: 0,
                created_at: time::OffsetDateTime::now_utc(),
                completed_at: None,
            })
            .await
            .expect("delegation");
        let (child_id, session) = fixture
            .delegate
            .create_delegation_session(None, parent.public_id.clone())
            .await
            .expect("owner child");
        let progress = Arc::new(DelegationProgress::default());
        // The creating task outlived the aborted delegation task.
        let creating = Arc::clone(&progress.creation).lock_owned().await;
        let finalizer = tokio::spawn({
            let progress = Arc::clone(&progress);
            let store = Arc::clone(&owner_store);
            let delegation_id = delegation.public_id.clone();
            async move {
                progress
                    .settle_if_cancelled(store.as_ref(), &delegation_id)
                    .await;
            }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!finalizer.is_finished(), "it waits for the creation");

        let _ = progress.child.set(DelegationChild {
            target: MemberAgent::Local(fixture.delegate.clone()),
            session_id: child_id.clone(),
            session,
            root: Arc::downgrade(&fixture.delegate),
        });
        *progress.hold.lock() = Some(fixture.delegate.hold_session(&child_id, None));
        assert!(
            fixture
                .delegate
                .session_is_busy(&child_id)
                .await
                .expect("busy")
        );
        drop(creating);

        tokio::time::timeout(Duration::from_secs(10), finalizer)
            .await
            .expect("the finalizer ends with the creation")
            .expect("the finalizer does not panic");
        assert!(
            owner_store
                .get_session_lifecycle(&child_id)
                .await
                .expect("owner lifecycle")
                .resolved,
            "the child made after the abort is resolved"
        );
        assert!(
            !fixture
                .delegate
                .session_is_busy(&child_id)
                .await
                .expect("busy")
        );
    }

    #[tokio::test]
    async fn cancelled_child_finalization_uses_owner_once() {
        let fixture = crate::test_utils::DelegateTestFixture::new()
            .await
            .expect("separate planner and owner stores");
        let owner_store = fixture.delegate_storage.session_store();
        let parent = owner_store
            .create_session(None, None, None, None)
            .await
            .expect("owner parent");
        let (child_id, session) = fixture
            .delegate
            .create_delegation_session(None, parent.public_id.clone())
            .await
            .expect("owner child");
        let cancellation = DelegationProgress::default();
        cancellation.resolve("attempt").await;
        assert!(
            cancellation
                .child
                .set(DelegationChild {
                    target: MemberAgent::Local(fixture.delegate.clone()),
                    session_id: child_id.clone(),
                    session,
                    root: Arc::downgrade(&fixture.delegate),
                })
                .is_ok()
        );
        tokio::join!(
            cancellation.resolve("attempt"),
            cancellation.resolve("attempt")
        );
        assert!(
            owner_store
                .get_session_lifecycle(&child_id)
                .await
                .expect("owner lifecycle")
                .resolved
        );
        assert!(
            fixture
                .planner_storage
                .session_store()
                .get_session(&child_id)
                .await
                .expect("planner lookup")
                .is_none()
        );
        owner_store
            .patch_session_lifecycle(
                &child_id,
                &querymt_agent_kernel::session::lifecycle::SessionLifecyclePatch {
                    resolved: Some(false),
                    archived: Some(true),
                },
            )
            .await
            .expect("explicit owner reopen");
        cancellation.resolve("attempt").await;
        let lifecycle = owner_store
            .get_session_lifecycle(&child_id)
            .await
            .expect("owner lifecycle after replay");
        assert!(!lifecycle.resolved);
        assert!(lifecycle.archived);
    }

    /// What the supervisor makes of a run: a failure after a cancellation
    /// request is a cancellation, a failure without one stays a failure, a
    /// completion keeps its result, and a run that does not stop is cut off
    /// after the grace period.
    #[tokio::test(start_paused = true)]
    async fn the_supervisor_reports_what_the_cancellation_caused() {
        let pending = std::future::pending::<()>;
        let grace = Duration::from_secs(5);
        let failed = || -> futures_util::future::BoxFuture<'static, RunEnd> {
            Box::pin(async { RunEnd::Failed(Failure::bare("delegation cancelled")) })
        };

        let token = CancellationToken::new();
        let end = supervise_delegation(failed(), &token, pending(), grace, "d").await;
        assert!(matches!(end, RunEnd::Failed(_)));

        token.cancel();
        let end = supervise_delegation(failed(), &token, pending(), grace, "d").await;
        assert!(matches!(end, RunEnd::Stopped(StopCause::Requested)));

        let completed = Box::pin(async {
            RunEnd::Completed {
                summary: "done".into(),
            }
        });
        let end = supervise_delegation(completed, &token, pending(), grace, "d").await;
        assert!(matches!(end, RunEnd::Completed { .. }));

        let started = tokio::time::Instant::now();
        let stuck = Box::pin(std::future::pending::<RunEnd>());
        let end = supervise_delegation(stuck, &token, pending(), grace, "d").await;
        assert!(matches!(end, RunEnd::Stopped(StopCause::Requested)));
        assert_eq!(started.elapsed(), grace);

        // A revoked peer cancels the delegation, then the same cut-off applies.
        let token = CancellationToken::new();
        let stuck = Box::pin(std::future::pending::<RunEnd>());
        let end = supervise_delegation(stuck, &token, async {}, grace, "d").await;
        assert!(matches!(end, RunEnd::Stopped(StopCause::Requested)));
        assert!(token.is_cancelled());
    }

    /// A delegation cancelled while it waits for a slot never runs, and is
    /// reported cancelled: it does not stay `Running` with no terminal event.
    #[tokio::test]
    async fn a_delegation_cancelled_while_queued_is_reported_cancelled() {
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        let session = storage
            .create_session(None, None, None, None)
            .await
            .expect("session");
        let delegation = storage
            .create_delegation(Delegation {
                isolation: Default::default(),
                id: 0,
                public_id: String::new(),
                session_id: session.id,
                task_id: None,
                target_agent_id: "coder".to_string(),
                objective: "cancelled in the queue".to_string(),
                objective_hash: querymt_agent_core::hash::RapidHash::new(b"cancelled in the queue"),
                context: None,
                constraints: None,
                expected_output: None,
                verification_spec: None,
                planning_summary: None,
                status: DelegationStatus::Requested,
                retry_count: 0,
                created_at: time::OffsetDateTime::now_utc(),
                completed_at: None,
            })
            .await
            .expect("delegation");
        let fanout = Arc::new(EventFanout::new());
        let event_sink = Arc::new(EventSink::new(storage.event_journal(), fanout.clone()));
        let (root, roster, _agent, _dir) = root_and_roster().await;
        let (member, _handle) = built_member("coder", storage.session_store().clone()).await;
        roster.add(member).unwrap();
        let settings = querymt_agent_config::config::DelegationSettings {
            max_parallel: NonZeroUsize::new(1).unwrap(),
            ..Default::default()
        };
        let orchestrator = Arc::new(orchestrator_with(
            &root,
            roster,
            &settings,
            storage.session_store().clone(),
            event_sink,
        ));
        let _held_permit = orchestrator
            .slots
            .for_session(&session.public_id)
            .acquire_owned()
            .await
            .expect("held permit");
        let listener = orchestrator.start_listening(&fanout);
        // Terminal events go out on the root's stream.
        let mut events = root.config.event_sink.fanout().subscribe();
        let requested = storage
            .event_journal()
            .append_durable(
                &querymt_agent_kernel::session::projection::NewDurableEvent {
                    session_seq: None,
                    session_id: session.public_id.clone(),
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind: AgentEventKind::DelegationRequested {
                        delegation: delegation.clone(),
                        tool_call_id: None,
                        batch_id: None,
                        cycle_id: None,
                        handoff_from: None,
                    },
                },
            )
            .await
            .expect("requested event");
        fanout.publish(EventEnvelope::Durable(requested));
        orchestrator
            .wait_until_registered(&delegation.public_id)
            .await;

        orchestrator.event_sink.emit_ephemeral(
            &session.public_id,
            AgentEventKind::DelegationCancelRequested {
                delegation_id: delegation.public_id.clone(),
            },
        );

        tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                if let AgentEventKind::DelegationCancelled { delegation_id, .. } =
                    events.recv().await.unwrap().kind()
                    && *delegation_id == delegation.public_id
                {
                    break;
                }
            }
        })
        .await
        .expect("the queued delegation is reported cancelled");
        assert_eq!(
            storage
                .get_delegation(&delegation.public_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DelegationStatus::Cancelled
        );
        tokio::time::timeout(Duration::from_secs(5), async {
            while orchestrator
                .active_delegations
                .lock()
                .await
                .contains_key(&delegation.public_id)
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("the cancelled delegation leaves the active set");
        listener.abort();
    }

    #[tokio::test]
    async fn shutdown_waits_for_claimed_delegation_registration() {
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        let session = storage
            .create_session(None, None, None, None)
            .await
            .expect("session");
        let delegation = storage
            .create_delegation(Delegation {
                isolation: Default::default(),
                id: 0,
                public_id: String::new(),
                session_id: session.id,
                task_id: None,
                target_agent_id: "coder".to_string(),
                objective: "test shutdown registration".to_string(),
                objective_hash: querymt_agent_core::hash::RapidHash::new(
                    b"test shutdown registration",
                ),
                context: None,
                constraints: None,
                expected_output: None,
                verification_spec: None,
                planning_summary: None,
                status: DelegationStatus::Requested,
                retry_count: 0,
                created_at: time::OffsetDateTime::now_utc(),
                completed_at: None,
            })
            .await
            .expect("delegation");
        let fanout = Arc::new(EventFanout::new());
        let event_sink = Arc::new(EventSink::new(storage.event_journal(), fanout.clone()));
        let (root, roster, _agent, _dir) = root_and_roster().await;
        let (member, _handle) = built_member("coder", storage.session_store().clone()).await;
        roster.add(member).unwrap();
        let settings = querymt_agent_config::config::DelegationSettings {
            max_parallel: NonZeroUsize::new(1).unwrap(),
            ..Default::default()
        };
        let orchestrator = Arc::new(orchestrator_with(
            &root,
            roster,
            &settings,
            storage.session_store().clone(),
            event_sink,
        ));
        let held_permit = orchestrator
            .slots
            .for_session(&session.public_id)
            .acquire_owned()
            .await
            .expect("held permit");
        let listener = orchestrator.start_listening(&fanout);

        let requested = storage
            .event_journal()
            .append_durable(
                &querymt_agent_kernel::session::projection::NewDurableEvent {
                    session_seq: None,
                    session_id: session.public_id.clone(),
                    origin: querymt_agent_core::events::EventOrigin::Local,
                    source_node: None,
                    source_node_id: None,
                    source_seq: None,
                    kind: AgentEventKind::DelegationRequested {
                        delegation: delegation.clone(),
                        tool_call_id: None,
                        batch_id: None,
                        cycle_id: None,
                        handoff_from: None,
                    },
                },
            )
            .await
            .expect("requested event");
        fanout.publish(EventEnvelope::Durable(requested));
        orchestrator
            .wait_until_registered(&delegation.public_id)
            .await;

        orchestrator
            .event_sink
            .session_stream(&session.public_id)
            .flush()
            .await;
        assert_eq!(
            fanout.live_delegation_activity(&session.public_id)[0].stage,
            Some(
                querymt_agent_services::control::delegation_notifications::DelegationStage::Queued
            )
        );
        let mut stages = fanout.subscribe();
        orchestrator.begin_shutdown();
        listener.abort();
        listener.await.expect_err("listener should be aborted");
        // Shutdown and the collection of the stages run side by side: the
        // queued wait is cancellable, so shutdown can finish as soon as the
        // cancellation is requested, and neither may be required to wait for
        // the other. The permit stays held throughout, so the delegation
        // never starts.
        let (_, seen) = tokio::join!(orchestrator.cancel_active_delegations(), async {
            tokio::time::timeout(std::time::Duration::from_secs(5), async {
                let mut seen = Vec::new();
                loop {
                    if let AgentEventKind::DelegationStageChanged { stage, .. } =
                        stages.recv().await.unwrap().kind()
                    {
                        seen.push(*stage);
                        if stage.is_none() {
                            return seen;
                        }
                    }
                }
            })
            .await
            .expect("the delegation's activity ends")
        });
        // The cancellation was requested (by shutdown, and again by the
        // delegation's terminal step) before the activity ended, and nothing
        // else (queued, executing) was published in between.
        let cancel_requested =
            Some(querymt_agent_services::control::delegation_notifications::DelegationStage::CancelRequested);
        let (last, before) = seen.split_last().expect("stages were published");
        assert_eq!(*last, None, "the activity ends last: {seen:?}");
        assert!(
            !before.is_empty() && before.iter().all(|stage| *stage == cancel_requested),
            "only the cancellation precedes the end: {seen:?}"
        );
        drop(held_permit);
        assert!(
            fanout
                .live_delegation_activity(&session.public_id)
                .is_empty()
        );

        assert!(orchestrator.active_delegations.lock().await.is_empty());
        assert_eq!(
            storage
                .get_delegation(&delegation.public_id)
                .await
                .expect("delegation lookup")
                .expect("delegation")
                .status,
            DelegationStatus::Cancelled
        );
    }

    #[tokio::test]
    async fn protocol_target_that_cannot_be_built_fails_the_delegation() {
        let (root, roster, agent, _dir) = root_and_roster().await;
        let storage = agent.storage.clone();
        let session = storage
            .create_session(None, None, None, None)
            .await
            .expect("session");
        let delegation = storage
            .create_delegation(Delegation {
                isolation: Default::default(),
                id: 0,
                public_id: String::new(),
                session_id: session.id,
                task_id: None,
                target_agent_id: "writer".to_string(),
                objective: "write".to_string(),
                objective_hash: querymt_agent_core::hash::RapidHash::new(b"write"),
                context: None,
                constraints: None,
                expected_output: None,
                verification_spec: None,
                planning_summary: None,
                status: DelegationStatus::Requested,
                retry_count: 0,
                created_at: time::OffsetDateTime::now_utc(),
                completed_at: None,
            })
            .await
            .expect("delegation");
        // A protocol member whose build always fails.
        roster
            .add(Member::unbuildable(
                agent_info("writer"),
                MemberOrigin::Protocol,
                &"model preset `fast` rejected",
            ))
            .unwrap();
        let mut events = root.config.subscribe_events();
        let orchestrator = orchestrator_on(
            &root,
            roster.clone(),
            storage.session_store(),
            root.config.event_sink.clone(),
        );
        let envelope = EventEnvelope::from(querymt_agent_core::events::AgentEvent {
            seq: 0,
            session_seq: 0,
            timestamp: 0,
            session_id: session.public_id.clone(),
            origin: querymt_agent_core::events::EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::DelegationRequested {
                delegation: delegation.clone(),
                tool_call_id: None,
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        });
        orchestrator.handle_envelope(&envelope).await;

        let error = tokio::time::timeout(std::time::Duration::from_secs(5), async {
            loop {
                if let AgentEventKind::DelegationFailed { error, .. } =
                    events.recv().await.unwrap().kind()
                {
                    break error.clone();
                }
            }
        })
        .await
        .expect("the delegation fails instead of staying requested");
        assert!(error.contains("writer"), "{error}");
        assert!(error.contains("model preset `fast` rejected"), "{error}");
        assert_eq!(
            storage
                .get_delegation(&delegation.public_id)
                .await
                .unwrap()
                .unwrap()
                .status,
            DelegationStatus::Failed
        );

        // The failed build left the member unbuilt, so the next use tries again.
        let snapshot = roster.snapshot();
        let member = snapshot.get("writer").unwrap();
        assert!(!member.is_built());
        assert!(roster.resolve(member).is_err());
    }

    #[tokio::test]
    async fn claim_error_does_not_fail_running_winner() {
        let mut store = MockSessionStore::new();
        store
            .expect_transition_delegation_status()
            .withf(|id, expected, next| {
                id == "delegation-1"
                    && *expected == DelegationStatus::Requested
                    && *next == DelegationStatus::Failed
            })
            .times(1)
            .returning(|_, _, _| Ok(false));
        let store: Arc<dyn SessionStore> = Arc::new(store);
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        let fanout = Arc::new(EventFanout::new());
        let event_sink = Arc::new(EventSink::new(storage.event_journal(), fanout));
        let (root, roster, _agent, _dir) = root_and_roster().await;
        let orchestrator = orchestrator_on(&root, roster, store, event_sink);
        let delegation = Delegation {
            isolation: Default::default(),
            id: 1,
            public_id: "delegation-1".to_string(),
            session_id: 1,
            task_id: None,
            target_agent_id: "coder".to_string(),
            objective: "test".to_string(),
            objective_hash: querymt_agent_core::hash::RapidHash::new(b"test"),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: None,
            planning_summary: None,
            status: DelegationStatus::Requested,
            retry_count: 0,
            created_at: time::OffsetDateTime::now_utc(),
            completed_at: None,
        };

        orchestrator
            .fail_unclaimed_delegation(&delegation, "session-1", "claim failed")
            .await;
    }

    fn retention_record(
        lifecycle: querymt_agent_services::worktree::WorkspaceLifecycle,
        owner: Option<&str>,
    ) -> querymt_agent_services::worktree::WorkspaceRecord {
        let ownership = querymt_agent_services::worktree::WorkspaceOwnership {
            owner_session_id: owner.map(str::to_owned),
            delegation_id: Some("d-origin".to_string()),
            ..Default::default()
        };
        querymt_agent_services::worktree::WorkspaceRecord {
            id: querymt_agent_services::worktree::WorkspaceId::from_raw("ws-retain"),
            repository: querymt_agent_services::worktree::RepositoryIdentity {
                common_dir: std::path::PathBuf::from("/repo/.git"),
                origin_path: std::path::PathBuf::from("/repo"),
                project_name: "repo".to_string(),
            },
            checkout_path: std::path::PathBuf::from("/wt/ws-retain"),
            branch: querymt_agent_services::worktree::ManagedBranch::for_workspace(
                &querymt_agent_services::worktree::WorkspaceId::from_raw("ws-retain"),
            ),
            relative_cwd: std::path::PathBuf::from(""),
            source_cwd: String::new(),
            execution: querymt_agent_services::worktree::ExecutionMode::Worktree,
            baseline: None,
            lifecycle,
            ownership,
            last_error: None,
            requested_baseline_mode: querymt_agent_services::worktree::BaselineMode::Commit,
            requested_base_ref: None,
            operation_id: "op-retain".to_string(),
            provisioning_phase: None,
            created_at: time::OffsetDateTime::now_utc(),
            updated_at: time::OffsetDateTime::now_utc(),
        }
    }

    /// Failure/cancellation outputs name the isolated workspace, its path and
    /// its branch, and offer `handoff_from` only for a `Ready` workspace with an
    /// owner: any other state says why it cannot be continued that way.
    #[test]
    fn workspace_retention_note_follows_the_workspace_state() {
        use querymt_agent_services::worktree::WorkspaceLifecycle as State;
        let note = |state, owner| {
            workspace_retention_note(&retention_record(state, owner), WorktreeReading::Current)
        };

        let ready = note(State::Ready, Some("child"));
        assert!(ready.contains("ws-retain"), "note: {ready}");
        assert!(ready.contains("/wt/ws-retain"), "note: {ready}");
        assert!(ready.contains("retained with all its edits"), "{ready}");
        assert!(ready.contains("nothing was integrated"), "{ready}");
        assert!(ready.contains("`handoff_from` = d-origin"), "{ready}");

        // Not continuable by handoff: no hint, and the reason is stated.
        for (state, owner, says) in [
            (State::Ready, None, "no session owns it"),
            (State::Failed, None, "is failed"),
            (State::Archived, Some("child"), "was archived"),
            (State::Provisioning, None, "still being provisioned"),
        ] {
            let text = note(state, owner);
            assert!(text.contains(says), "{state}: {text}");
            assert!(text.contains("ws-retain"), "{state}: {text}");
            assert!(!text.contains("`handoff_from` ="), "{state}: {text}");
        }
        assert!(note(State::Removed, None).contains("was removed"));
        // A vanished checkout promises no recovery of its files.
        let missing = note(State::Missing, Some("child"));
        assert!(
            missing.contains("checkout directory no longer exists"),
            "{missing}"
        );
        assert!(!missing.contains("recoverable"), "{missing}");
        assert!(!missing.contains("`handoff_from` ="), "{missing}");
        // An interrupted removal is not a removal: it names its recovery.
        let removing = note(State::Removing, None);
        assert!(!removing.contains("was removed"), "{removing}");
        assert!(
            removing.contains("`/worktree recover ws-retain`"),
            "{removing}"
        );

        // A creation that never settled: the worktree may be a successor's.
        // The owner at that moment is named; no handoff is offered.
        let ready = retention_record(State::Ready, Some("c"));
        let unsettled = workspace_retention_note(&ready, WorktreeReading::CreationUnsettled);
        assert!(unsettled.contains("its owner is session c"), "{unsettled}");
        assert!(
            unsettled.contains("`/worktree status ws-retain`"),
            "{unsettled}"
        );
        assert!(!unsettled.contains("`handoff_from` ="), "{unsettled}");
        let unowned = retention_record(State::Ready, None);
        assert!(
            workspace_retention_note(&unowned, WorktreeReading::CreationUnsettled)
                .contains("it has no owner yet")
        );

        // A record that could not be read claims nothing of the state, even
        // when the old record looks continuable.
        let unread = workspace_retention_note(&ready, WorktreeReading::Unread);
        assert!(unread.contains("its state is unknown"), "{unread}");
        assert!(unread.contains("ws-retain"), "{unread}");
        assert!(!unread.contains("`handoff_from` ="), "{unread}");

        // A checkout directory that is gone: no state that would claim
        // retained files claims them, and none offers a handoff.
        let gone = |state, owner| {
            workspace_retention_note(
                &retention_record(state, owner),
                WorktreeReading::CheckoutGone,
            )
        };
        for (state, owner) in [
            (State::Ready, Some("child")),
            (State::Ready, None),
            (State::Failed, None),
            (State::Archived, Some("child")),
        ] {
            let text = gone(state, owner);
            assert!(
                text.contains("checkout directory no longer exists"),
                "{state}: {text}"
            );
            assert!(!text.contains("recoverable"), "{state}: {text}");
            assert!(!text.contains("`handoff_from` ="), "{state}: {text}");
        }
        // States without a directory to speak of say what they are.
        assert!(gone(State::Removed, None).contains("was removed"));
        assert!(gone(State::Provisioning, None).contains("still being provisioned"));
    }

    /// The report reads the checkout directory, not only the record: a
    /// checkout that is gone is reported missing (and the record is left as
    /// it is), one that is there as the record says.
    #[tokio::test]
    async fn workspace_note_reports_a_vanished_checkout_as_missing() {
        use querymt_agent_services::worktree::WorkspaceLifecycle as State;
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        let storage_root = tempfile::TempDir::new().unwrap();
        let service = Arc::new(querymt_agent_services::worktree::WorkspaceService::new(
            Arc::new(querymt_agent_services::worktree::GixRepoOps::new()),
            storage.workspace_repository().unwrap(),
            storage_root.path(),
        ));
        let checkout = tempfile::TempDir::new().unwrap();
        let mut record = retention_record(State::Ready, None);
        record.checkout_path = checkout.path().to_path_buf();
        let record = service
            .registry()
            .insert_workspace(record)
            .await
            .expect("registered");
        let binding = service.binding_for(record).expect("binding");

        let present = workspace_note(Some(&service), Some(&binding), false).await;
        assert!(present.contains("retained unused"), "{present}");

        drop(checkout);
        let gone = workspace_note(Some(&service), Some(&binding), false).await;
        assert!(
            gone.contains("checkout directory no longer exists"),
            "{gone}"
        );
        assert!(!gone.contains("recoverable"), "{gone}");
        let unsettled = workspace_note(Some(&service), Some(&binding), true).await;
        assert_eq!(
            unsettled, gone,
            "a gone checkout is gone however far creation got"
        );
        assert_eq!(
            service
                .registry()
                .get_workspace(&binding.record.id)
                .await
                .unwrap()
                .unwrap()
                .lifecycle,
            State::Ready,
            "the report changes no record"
        );
    }

    /// The terminal step of a cut-off run waits for the task that creates the
    /// delegate's session (it owns the worktree's ownership change) and, when
    /// that does not settle, goes on without it.
    #[tokio::test(start_paused = true)]
    async fn creation_settles_when_its_task_ends_and_is_given_up_on_after_the_limit() {
        let progress = DelegationProgress::default();
        // No creation under way.
        assert!(progress.creation_settled().await);

        // A creation task that outlives the run holds the lock; the wait
        // ends when it does.
        let held = Arc::clone(&progress.creation).lock_owned().await;
        let progress = Arc::new(progress);
        let waiting = {
            let progress = Arc::clone(&progress);
            tokio::spawn(async move { progress.creation_settled().await })
        };
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(!waiting.is_finished(), "the creation task still runs");
        drop(held);
        assert!(waiting.await.unwrap(), "settled once the task ended");

        // One that never ends is given up on after the terminal step limit.
        let _stuck = Arc::clone(&progress.creation).lock_owned().await;
        assert!(!progress.creation_settled().await);
    }

    /// Shared execution has no worktree, so the terminal report adds nothing.
    #[tokio::test]
    async fn workspace_note_is_empty_for_shared_execution() {
        assert_eq!(workspace_note(None, None, false).await, "");
        assert_eq!(workspace_note(None, None, true).await, "");
    }

    /// Isolated delegation fails closed when no workspace service is
    /// configured: the failure is reported and no child session is ever
    /// created — requested isolation never falls back to shared execution.
    #[tokio::test]
    async fn isolated_delegation_fails_closed_without_workspace_service() {
        isolation_preflight_fails_closed(false).await;
    }

    #[tokio::test]
    async fn isolated_delegation_rejects_remote_execution_before_allocation() {
        isolation_preflight_fails_closed(true).await;
    }

    async fn isolation_preflight_fails_closed(configure_service: bool) {
        let (failed_tx, failed_rx) = tokio::sync::oneshot::channel::<()>();
        let failed_tx = Arc::new(std::sync::Mutex::new(Some(failed_tx)));
        let mut store = MockSessionStore::new();
        store
            .expect_claim_delegation()
            .withf(|id| id == "delegation-1")
            .times(1)
            .returning(|_| Ok(DelegationClaim::Claimed));
        store
            .expect_transition_delegation_status()
            .withf(|id, expected, next| {
                id == "delegation-1"
                    && *expected == DelegationStatus::Running
                    && *next == DelegationStatus::Failed
            })
            .times(1)
            .returning(move |_, _, _| {
                if let Some(tx) = failed_tx.lock().unwrap().take() {
                    let _ = tx.send(());
                }
                Ok(true)
            });
        let store: Arc<dyn SessionStore> = Arc::new(store);
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        let fanout = Arc::new(EventFanout::new());
        let event_sink = Arc::new(EventSink::new(storage.event_journal(), fanout));

        let (root, roster, _agent, _dir) = root_and_roster().await;
        let (member, member_handle) = built_member("coder", storage.session_store()).await;
        roster.add(member).unwrap();
        let mut orchestrator = orchestrator_on(&root, roster, store, event_sink);
        let storage_root = tempfile::TempDir::new().unwrap();
        if configure_service {
            orchestrator = orchestrator.with_workspace_service(Arc::new(
                querymt_agent_services::worktree::WorkspaceService::new(
                    Arc::new(querymt_agent_services::worktree::GixRepoOps::new()),
                    storage.workspace_repository().unwrap(),
                    storage_root.path(),
                ),
            ));
        }

        let delegation = Delegation {
            isolation: querymt_agent_services::worktree::DelegationIsolation::Isolated,
            id: 1,
            public_id: "delegation-1".to_string(),
            session_id: 1,
            task_id: None,
            target_agent_id: "coder".to_string(),
            objective: "test".to_string(),
            objective_hash: querymt_agent_core::hash::RapidHash::new(b"test"),
            context: None,
            constraints: None,
            expected_output: None,
            verification_spec: None,
            planning_summary: None,
            status: DelegationStatus::Requested,
            retry_count: 0,
            created_at: time::OffsetDateTime::now_utc(),
            completed_at: None,
        };

        let envelope = EventEnvelope::from(querymt_agent_core::events::AgentEvent {
            seq: 0,
            session_seq: 0,
            timestamp: 0,
            session_id: "session-1".to_string(),
            origin: querymt_agent_core::events::EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::DelegationRequested {
                delegation,
                tool_call_id: None,
                batch_id: None,
                cycle_id: None,
                handoff_from: None,
            },
        });
        orchestrator.handle_envelope(&envelope).await;

        // The delegation is durably failed.
        tokio::time::timeout(std::time::Duration::from_secs(5), failed_rx)
            .await
            .expect("delegation must fail closed in time")
            .expect("failure signal sender dropped early");

        assert!(
            member_handle.registry.lock().await.is_empty(),
            "no child session may be launched without a workspace service or local execution capability"
        );
        assert!(
            storage
                .workspace_repository()
                .unwrap()
                .list_workspaces()
                .await
                .unwrap()
                .is_empty(),
            "remote filesystem isolation fails before any allocation"
        );
    }

    // ── claim_delegation retry ───────────────────────────────────────────────

    /// Builds an orchestrator over a store whose `claim_delegation` pops
    /// scripted results and counts attempts.
    async fn claim_orchestrator(
        script: Vec<SessionResult<DelegationClaim>>,
    ) -> (DelegationOrchestrator, Arc<std::sync::atomic::AtomicUsize>) {
        let attempts = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let script = Arc::new(std::sync::Mutex::new(std::collections::VecDeque::from(
            script,
        )));
        let mut store = MockSessionStore::new();
        let counter = attempts.clone();
        store.expect_claim_delegation().returning(move |_| {
            counter.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            script
                .lock()
                .unwrap()
                .pop_front()
                .expect("claim attempted more often than scripted")
        });
        let store: Arc<dyn SessionStore> = Arc::new(store);
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("storage"),
        );
        let event_sink = Arc::new(EventSink::new(
            storage.event_journal(),
            Arc::new(EventFanout::new()),
        ));
        let (root, roster, _agent, _dir) = root_and_roster().await;
        let orchestrator = orchestrator_on(&root, roster, store, event_sink);
        (orchestrator, attempts)
    }

    fn busy_error() -> querymt_agent_kernel::session::error::SessionError {
        querymt_agent_sqlite::error::session_db_error(rusqlite::Error::SqliteFailure(
            rusqlite::ffi::Error::new(rusqlite::ffi::SQLITE_BUSY),
            Some("database is locked".to_string()),
        ))
    }

    #[tokio::test]
    async fn busy_database_claim_is_retried() {
        let (orchestrator, attempts) =
            claim_orchestrator(vec![Err(busy_error()), Ok(DelegationClaim::Claimed)]).await;
        let claim = orchestrator.claim_delegation("delegation-1").await;
        assert!(matches!(claim, Ok(DelegationClaim::Claimed)), "{claim:?}");
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn busy_database_claim_gives_up_after_three_attempts() {
        let (orchestrator, attempts) = claim_orchestrator(vec![
            Err(busy_error()),
            Err(busy_error()),
            Err(busy_error()),
        ])
        .await;
        let claim = orchestrator.claim_delegation("delegation-1").await;
        assert!(claim.unwrap_err().is_transient());
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 3);
    }

    #[tokio::test]
    async fn non_transient_claim_failure_is_not_retried() {
        let undecodable = rusqlite::Error::FromSqlConversionFailure(
            0,
            rusqlite::types::Type::Text,
            Box::new(std::io::Error::new(
                std::io::ErrorKind::InvalidData,
                "unknown delegation status",
            )),
        );
        let (orchestrator, attempts) = claim_orchestrator(vec![Err(
            querymt_agent_sqlite::error::session_db_error(undecodable),
        )])
        .await;
        let err = orchestrator
            .claim_delegation("delegation-1")
            .await
            .unwrap_err();
        assert!(
            matches!(
                err,
                querymt_agent_kernel::session::error::SessionError::Database(_)
            ),
            "{err:?}"
        );
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn missing_delegation_is_a_claim_outcome_not_a_failure() {
        let (orchestrator, attempts) =
            claim_orchestrator(vec![Ok(DelegationClaim::NotFound)]).await;
        let claim = orchestrator.claim_delegation("delegation-1").await;
        assert!(matches!(claim, Ok(DelegationClaim::NotFound)), "{claim:?}");
        assert_eq!(attempts.load(std::sync::atomic::Ordering::SeqCst), 1);
    }

    // ── AgentInfo serialization ──────────────────────────────────────────────

    #[test]
    fn test_agent_info_serde_round_trip() {
        let info = AgentInfo {
            isolation: Default::default(),
            id: crate::roster::AgentId::try_from("coder").unwrap(),
            name: "Coder Agent".to_string(),
            description: "Writes code".to_string(),
            capabilities: vec!["rust".to_string(), "python".to_string()],
            required_capabilities: vec![],
            meta: Some(serde_json::json!({"version": 2})),
        };

        let json = serde_json::to_string(&info).expect("serialize AgentInfo");
        let restored: AgentInfo = serde_json::from_str(&json).expect("deserialize AgentInfo");
        assert_eq!(restored.id, info.id);
        assert_eq!(restored.name, info.name);
        assert_eq!(restored.capabilities, info.capabilities);
        assert!(restored.meta.is_some());
    }

    #[test]
    fn test_agent_info_meta_none_omitted_in_json() {
        let info = AgentInfo {
            isolation: Default::default(),
            id: crate::roster::AgentId::try_from("minimal").unwrap(),
            name: "Minimal".to_string(),
            description: "No meta".to_string(),
            capabilities: vec![],
            required_capabilities: vec![],
            meta: None,
        };

        let json = serde_json::to_string(&info).expect("serialize");
        // _meta field should be absent when None
        assert!(
            !json.contains("_meta"),
            "meta=None should be omitted from JSON"
        );
    }

    // ── DelegationOrchestratorConfig ─────────────────────────────────────────

    #[test]
    fn test_orchestrator_config_defaults() {
        let config = DelegationOrchestratorConfig::new(None, &Default::default());
        assert!(!config.run_verification);
        assert_eq!(
            config.wait_policy,
            querymt_agent_config::config::DelegationWaitPolicy::Any
        );
        assert_eq!(config.wait_timeout, Some(Duration::from_secs(600)));
        assert_eq!(config.cancel_grace_secs, 5);
        assert_eq!(config.max_parallel_delegations.get(), 5);
        assert!(config.cwd.is_none());
    }

    /// A prompt that is ready in the same poll as a stop keeps its result.
    #[tokio::test]
    async fn finished_prompt_wins_over_a_simultaneous_stall() {
        let stall = || {
            StopCause::Stalled(super::super::watchdog::StallReport {
                limit: Duration::from_secs(1),
                last_event: None,
                silent_for: Duration::from_secs(1),
            })
        };
        let finished =
            prompt_or_stop(std::future::ready("done"), std::future::ready(stall())).await;
        assert!(matches!(finished, Ok("done")));
        let stopped =
            prompt_or_stop(std::future::pending::<&str>(), std::future::ready(stall())).await;
        assert!(matches!(stopped, Err(StopCause::Stalled(_))));
        let requested = prompt_or_stop(
            std::future::pending::<&str>(),
            std::future::ready(StopCause::Requested),
        )
        .await;
        assert!(matches!(requested, Err(StopCause::Requested)));
    }

    #[test]
    fn zero_wait_timeout_is_none() {
        let settings = querymt_agent_config::config::DelegationSettings {
            wait_timeout_secs: 0,
            ..Default::default()
        };
        assert_eq!(
            DelegationOrchestratorConfig::new(None, &settings).wait_timeout,
            None
        );
    }

    #[test]
    fn huge_wait_timeout_is_capped() {
        let settings = querymt_agent_config::config::DelegationSettings {
            wait_timeout_secs: u64::MAX,
            ..Default::default()
        };
        assert_eq!(
            DelegationOrchestratorConfig::new(None, &settings).wait_timeout,
            Some(MAX_WAIT_TIMEOUT)
        );
    }

    #[test]
    fn test_orchestrator_config_with_cwd() {
        use std::path::PathBuf;
        let path = PathBuf::from("/workspace");
        let config = DelegationOrchestratorConfig::new(Some(path.clone()), &Default::default());
        assert_eq!(config.cwd, Some(path));
    }

    /// The summary counts the delegate's tool calls instead of listing them,
    /// and keeps its final report.
    #[test]
    fn delegate_summary_counts_tool_calls_and_keeps_the_report() {
        let call = |id: &str| {
            MessagePart::ToolUse(querymt::ToolCall {
                id: id.into(),
                call_type: "function".into(),
                function: querymt::FunctionCall {
                    name: "shell".into(),
                    arguments: r#"{"command":"cargo nextest run -p long-command"}"#.into(),
                },
            })
        };
        let history = vec![AgentMessage {
            id: "m1".to_string(),
            session_id: "s1".to_string(),
            role: querymt::chat::ChatRole::Assistant,
            parts: vec![
                call("c1"),
                call("c2"),
                MessagePart::Text {
                    content: "Done: 1.1".into(),
                },
            ],
            created_at: 0,
            parent_message_id: None,
            source_provider: None,
            source_model: None,
        }];

        let summary = extract_session_summary_from_history(&history);

        assert!(summary.contains("Tool calls: 2"), "{summary}");
        assert!(!summary.contains("long-command"), "{summary}");
        assert!(summary.contains("Done: 1.1"), "{summary}");
    }

    #[tokio::test]
    async fn slots_are_created_per_session() {
        let slots = DelegationSlots::new(NonZeroUsize::new(1).expect("non-zero"));
        let a = slots.for_session("a");
        let b = slots.for_session("b");
        assert!(Arc::ptr_eq(&a, &slots.for_session("a")));
        assert!(!Arc::ptr_eq(&a, &b));

        let _held = a.clone().acquire_owned().await.expect("a permit");
        // A full session does not use up another session's slots.
        assert!(b.try_acquire().is_ok());
        assert!(a.try_acquire().is_err());
    }

    #[tokio::test]
    async fn idle_slots_are_released() {
        let slots = DelegationSlots::new(NonZeroUsize::new(2).expect("non-zero"));
        let semaphore = slots.for_session("a");
        let permit = semaphore.clone().acquire_owned().await.expect("permit");
        drop(permit);
        drop(semaphore);
        assert_eq!(slots.len(), 1);

        slots.release_if_idle("a");

        assert_eq!(slots.len(), 0);
        // A later request gets a full, fresh semaphore.
        assert_eq!(slots.for_session("a").available_permits(), 2);
    }

    #[tokio::test]
    async fn slots_in_use_are_kept() {
        let slots = DelegationSlots::new(NonZeroUsize::new(2).expect("non-zero"));
        let semaphore = slots.for_session("a");
        let permit = semaphore.clone().acquire_owned().await.expect("permit");

        // A permit is out.
        drop(semaphore);
        slots.release_if_idle("a");
        assert_eq!(slots.len(), 1);

        // All permits are back, but a waiter still holds the semaphore.
        drop(permit);
        let waiter = slots.for_session("a");
        slots.release_if_idle("a");
        assert_eq!(slots.len(), 1);

        drop(waiter);
        slots.release_if_idle("a");
        assert_eq!(slots.len(), 0);
    }
}
