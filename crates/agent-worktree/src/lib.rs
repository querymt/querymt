// Lint guardrails (see "Lint guardrails" in AGENTS.md; thresholds in clippy.toml).
// Suppress with `#[expect(.., reason = "..")]`, never `#[allow]`: an `expect` fails
// the build once the code no longer needs it, so the suppressions only shrink.
#![warn(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::dbg_macro,
    clippy::multiple_inherent_impl,
    clippy::todo
)]
#![forbid(clippy::too_many_arguments)]
#![cfg_attr(
    not(test),
    warn(
        clippy::excessive_nesting,
        clippy::fn_params_excessive_bools,
        clippy::large_futures,
        clippy::struct_excessive_bools,
        clippy::too_many_lines
    )
)]
#![warn(unreachable_pub)]
//! Additive ACP extension surface for managed worktree workspaces.
//!
//! The `querymt/worktree/*` extension methods and the native `/worktree`
//! command are thin adapters over [`WorktreeOps`]: each parses its own input,
//! calls the typed operation, and renders the typed response. Ownership,
//! lease and removal rules live in the operations core, so this surface
//! cannot drift from the simple API or the Python bindings. Upstream protocol
//! types are not modified.
//!
//! `create` goes through the same materialization path as ACP session
//! creation (`_meta.querymt.sessionWorkspace`), so the new session receives
//! its own workspace and the current session is never moved.

mod placement;
#[cfg(test)]
mod worktree_binding_tests;

use querymt_agent_config::config::{MemberBuildSpec, RuntimeScope};
use querymt_agent_core::events::{AgentEventKind, RunOutcome};
use querymt_agent_core::meta::{with_event_tip, with_run_outcome};
use querymt_agent_core::protocol::{
    Error, ExtRequest, ExtResponse, NewSessionRequest, PromptRequest, PromptResponse, StopReason,
};
use querymt_agent_kernel::agent::AgentRuntime;
use querymt_agent_kernel::agent::handle::SessionHost;
use querymt_agent_kernel::agent::handle::utils::ext_json_response;
use querymt_agent_kernel::agent::session_materializer::ReadOnlyReason;
use querymt_agent_kernel::extension::{
    AgentRuntimeBuilder, CallCx, Extension, ExtensionEnv, ExtensionError, ExtensionFactory,
    ExtensionId, InstallError, MemberBuilder, MemberInstaller, Method, RawParams, RawReply,
    WeakAgentRuntime,
};
use querymt_agent_services::worktree::{
    FollowUp, HandoffHost, HandoffOptions, IsolatedSessionSpawner, Issuer, MergeOptions, OwnerHost,
    OwnerHostSlot, WorkspaceService, WorkspaceTarget, WorktreeCreateRequest, WorktreeError,
    WorktreeGcReport, WorktreeOpError, WorktreeOps, WorktreeRecoverResponse,
};
use serde::{Deserialize, Serialize};
use std::path::PathBuf;
use std::sync::Arc;

/// The runtime hosting `session_id`, with the error as a typed operation
/// error.
async fn op_host<'a>(
    runtime: &'a AgentRuntime,
    session_id: &str,
) -> Result<SessionHost<'a>, WorktreeOpError> {
    runtime
        .session_host(session_id)
        .await
        .map_err(|err| WorktreeOpError::from_acp(&err))
}

const NATIVE_USAGE: &str = "usage: /worktree create [ref] [name] | create --include-local-changes [name], \
     handoff [name] [--summary], list, status [id], result [id], publish [id], \
     merge [id] [--commit <rev>] [--keep-commits] [--archive|--remove], archive [id], \
     remove [id] [--archive], recover <id>, gc [--dry-run]; no force removal";
const REMOVE_USAGE: &str = "usage: /worktree remove [id] [--archive]";
const MERGE_USAGE: &str =
    "usage: /worktree merge [id] [--commit <rev>] [--keep-commits] [--archive|--remove]";
const GC_USAGE: &str = "usage: /worktree gc [--dry-run]";
const HANDOFF_USAGE: &str = "usage: /worktree handoff [name] [--summary]";
const CREATE_USAGE: &str =
    "usage: /worktree create [ref] [name] OR /worktree create --include-local-changes [name]";

fn parse_workspace_op_request<T: serde::de::DeserializeOwned>(
    req: &ExtRequest,
) -> Result<T, Error> {
    serde_json::from_str(req.params.get())
        .map_err(|e| Error::invalid_params().data(serde_json::json!({ "error": e.to_string() })))
}

/// Map a typed operation error onto ACP error semantics. The stable `code`
/// travels in the error data on every failure; the message stays readable.
fn op_error_to_acp(err: &WorktreeOpError) -> Error {
    let base = match &err {
        WorktreeOpError::RemovalRefused { source, .. } if source.is_typed_refusal() => {
            Error::invalid_request()
        }
        WorktreeOpError::ServiceUnavailable
        | WorktreeOpError::Internal(_)
        | WorktreeOpError::SessionStart(_) => Error::internal_error(),
        WorktreeOpError::InvalidOptions(_) => Error::invalid_params(),
        WorktreeOpError::Rejected { code, .. } if code == "invalid_options" => {
            Error::invalid_params()
        }
        WorktreeOpError::Rejected { .. } | WorktreeOpError::Refused { .. } => {
            Error::invalid_request()
        }
        WorktreeOpError::UnknownWorkspace(_) | WorktreeOpError::RemovalRefused { .. } => {
            Error::invalid_request()
        }
        WorktreeOpError::Worktree(inner) => match inner {
            WorktreeError::Storage(_) | WorktreeError::Io(_) => Error::internal_error(),
            WorktreeError::SessionCwdConflict { .. } => Error::invalid_params(),
            _ => Error::invalid_request(),
        },
    };
    base.data(err.error_data())
}

/// Render a typed outcome as an ACP extension response.
fn render<T: Serialize>(outcome: Result<T, WorktreeOpError>) -> Result<ExtResponse, Error> {
    ext_json_response(&outcome.map_err(|e| op_error_to_acp(&e))?)
}

// ── Request payloads that only exist at the ACP boundary ─────────────────────

#[derive(Debug, Deserialize)]
struct WorktreeIdRequest {
    workspace_id: String,
}

/// Archive/remove target: a workspace id, or the id of the session that owns
/// it. `archive` (remove only) archives an owned workspace first.
#[derive(Debug, Deserialize)]
struct WorktreeTargetRequest {
    #[serde(default, alias = "workspaceId")]
    workspace_id: Option<String>,
    #[serde(default, alias = "sessionId")]
    session_id: Option<String>,
    #[serde(default)]
    archive: bool,
}

/// Merge target and options: a workspace id, or the id of the session that
/// owns it, plus the version to merge and an optional follow-up.
/// `archive` and `remove` are mutually exclusive.
#[derive(Debug, Deserialize)]
struct WorktreeMergeRequest {
    #[serde(default, alias = "workspaceId")]
    workspace_id: Option<String>,
    #[serde(default, alias = "sessionId")]
    session_id: Option<String>,
    #[serde(default)]
    commit: Option<String>,
    #[serde(default)]
    archive: bool,
    #[serde(default)]
    remove: bool,
    /// Keep the worktree's commits instead of one squashed commit.
    #[serde(default, alias = "keepCommits")]
    keep_commits: bool,
}

impl WorktreeMergeRequest {
    /// The follow-up the flags ask for; both together is `invalid_options`.
    fn follow_up(&self) -> Result<Option<FollowUp>, WorktreeOpError> {
        match (self.archive, self.remove) {
            (true, true) => Err(WorktreeOpError::rejected(
                "invalid_options",
                "archive and remove cannot be combined; remove already archives first",
            )),
            (true, false) => Ok(Some(FollowUp::Archive)),
            (false, true) => Ok(Some(FollowUp::Remove)),
            (false, false) => Ok(None),
        }
    }
}

/// Collection of the repository of a session's checkout.
#[derive(Debug, Deserialize)]
struct WorktreeGcRequest {
    #[serde(alias = "sessionId")]
    session_id: String,
    /// Report what would happen and change nothing.
    #[serde(default, alias = "dryRun")]
    dry_run: bool,
}

/// Explicit publication target: a workspace id, or (defaulting to the
/// caller's own binding) a session id.
#[derive(Debug, Deserialize)]
struct WorktreePublishRequest {
    #[serde(default, alias = "workspaceId")]
    workspace_id: Option<String>,
    #[serde(default, alias = "sessionId")]
    session_id: Option<String>,
}

/// Handoff target: a workspace id or its owner session id, plus the options.
#[derive(Debug, Deserialize)]
struct WorktreeHandoffRequest {
    #[serde(default, alias = "workspaceId")]
    workspace_id: Option<String>,
    #[serde(default, alias = "sessionId")]
    session_id: Option<String>,
    #[serde(flatten)]
    options: HandoffOptions,
}

/// Recovery targets: a workspace with an interrupted provisioning/removal
/// intent, or (forks only) a session whose pending isolation startup barrier
/// still blocks load/resume.
#[derive(Debug, Deserialize)]
struct WorktreeRecoverRequest {
    #[serde(default, alias = "workspaceId")]
    workspace_id: Option<String>,
    #[serde(default, alias = "sessionId")]
    session_id: Option<String>,
}

// ── Native `/worktree` command ───────────────────────────────────────────────

/// A parsed native command. Parsing is pure so every malformed input is
/// rejected before any administration happens.
#[derive(Debug, PartialEq, Eq, strum::EnumCount)]
enum NativeCommand {
    Create {
        include_local_changes: bool,
        base_ref: Option<String>,
        name: Option<String>,
    },
    Handoff(HandoffOptions),
    List,
    Status(Option<String>),
    Result(Option<String>),
    Publish(Option<String>),
    Merge {
        id: Option<String>,
        commit: Option<String>,
        follow_up: Option<FollowUp>,
        keep_commits: bool,
    },
    Remove {
        id: Option<String>,
        archive: bool,
    },
    Recover(String),
    Archive(Option<String>),
    Gc {
        dry_run: bool,
    },
}

impl NativeCommand {
    /// Whether the command changes the session's own workspace or starts new
    /// work, so an archived (read-only) session must refuse it. Inspection and
    /// cleanup stay available. `publish` is cleanup: it only pins the working
    /// state under a retained result ref and never touches the checkout, and an
    /// archived owner needs it to preserve work before `remove`.
    fn is_mutating(&self) -> bool {
        matches!(
            self,
            Self::Create { .. } | Self::Handoff(_) | Self::Archive(_) | Self::Merge { .. }
        )
    }

    /// Subcommand name when the command's reply is durable: the mutating
    /// commands whose outcome (successful or refused) must survive a reload.
    /// `create`, `list`, `status` and `result` replies stay transient.
    fn durable_reply(&self) -> Option<&'static str> {
        match self {
            Self::Publish(_)
            | Self::Archive(_)
            | Self::Remove { .. }
            | Self::Recover(_)
            | Self::Handoff(_)
            | Self::Merge { .. }
            | Self::Gc { .. } => Some(self.subcommand()),
            Self::Create { .. } | Self::List | Self::Status(_) | Self::Result(_) => None,
        }
    }

    /// The name this command is typed and advertised as, the first word of
    /// `/worktree`'s arguments. Exhaustive on purpose: a new variant must be
    /// named here. The derived variant count then makes the test
    /// `advertised_subcommands_are_accepted` fail until the variant is also
    /// listed in `WORKTREE_SUBCOMMANDS`.
    fn subcommand(&self) -> &'static str {
        match self {
            Self::Create { .. } => "create",
            Self::Handoff(_) => "handoff",
            Self::List => "list",
            Self::Status(_) => "status",
            Self::Result(_) => "result",
            Self::Publish(_) => "publish",
            Self::Merge { .. } => "merge",
            Self::Remove { .. } => "remove",
            Self::Recover(_) => "recover",
            Self::Archive(_) => "archive",
            Self::Gc { .. } => "gc",
        }
    }

    fn parse(words: &[String]) -> Result<Self, WorktreeOpError> {
        const INCLUDE: &str = "--include-local-changes";
        let usage = || WorktreeOpError::InvalidOptions(NATIVE_USAGE.into());
        let operation = words.first().map(String::as_str).unwrap_or("");
        let args = &words[words.len().min(1)..];
        let single_id = || match args {
            [id] if !id.starts_with('-') => Ok(id.clone()),
            _ => Err(usage()),
        };
        let optional_id = || match args {
            [] => Ok(None),
            [id] => Ok(Some(id.clone())),
            _ => Err(usage()),
        };
        match operation {
            "create" => {
                let flags = args.iter().filter(|a| a.as_str() == INCLUDE).count();
                let positional: Vec<&String> =
                    args.iter().filter(|a| a.as_str() != INCLUDE).collect();
                let include = flags == 1;
                let max_positional = if include { 1 } else { 2 };
                if flags > 1
                    || positional.len() > max_positional
                    || positional.iter().any(|a| a.starts_with('-'))
                {
                    return Err(WorktreeOpError::InvalidOptions(CREATE_USAGE.into()));
                }
                let (base_ref, name) = if include {
                    (None, positional.first())
                } else {
                    (positional.first(), positional.get(1))
                };
                Ok(Self::Create {
                    include_local_changes: include,
                    base_ref: base_ref.map(|s| (*s).clone()),
                    name: name.map(|s| (*s).clone()),
                })
            }
            "handoff" => {
                const SUMMARY: &str = "--summary";
                let summary = args.iter().filter(|a| a.as_str() == SUMMARY).count();
                let positional: Vec<&String> =
                    args.iter().filter(|a| a.as_str() != SUMMARY).collect();
                if summary > 1
                    || positional.len() > 1
                    || positional.iter().any(|a| a.starts_with('-'))
                {
                    return Err(WorktreeOpError::InvalidOptions(HANDOFF_USAGE.into()));
                }
                Ok(Self::Handoff(HandoffOptions {
                    name: positional.first().map(|n| (*n).clone()),
                    summary: summary == 1,
                }))
            }
            "list" if args.is_empty() => Ok(Self::List),
            "status" => optional_id().map(Self::Status),
            "result" => optional_id().map(Self::Result),
            "publish" => optional_id().map(Self::Publish),
            "merge" => {
                let (mut id, mut commit) = (None, None);
                let (mut archive, mut remove, mut keep_commits) = (false, false, false);
                let mut words = args.iter();
                while let Some(word) = words.next() {
                    match word.as_str() {
                        "--archive" if !archive => archive = true,
                        "--remove" if !remove => remove = true,
                        "--keep-commits" if !keep_commits => keep_commits = true,
                        "--commit" if commit.is_none() => match words.next() {
                            Some(rev) if !rev.starts_with('-') => commit = Some(rev.clone()),
                            _ => return Err(WorktreeOpError::InvalidOptions(MERGE_USAGE.into())),
                        },
                        positional if !positional.starts_with('-') && id.is_none() => {
                            id = Some(positional.to_owned());
                        }
                        _ => return Err(WorktreeOpError::InvalidOptions(MERGE_USAGE.into())),
                    }
                }
                let request = WorktreeMergeRequest {
                    workspace_id: None,
                    session_id: None,
                    commit: None,
                    archive,
                    remove,
                    keep_commits,
                };
                Ok(Self::Merge {
                    id,
                    commit,
                    follow_up: request.follow_up()?,
                    keep_commits,
                })
            }
            "remove" => {
                const ARCHIVE: &str = "--archive";
                let flags = args.iter().filter(|a| a.as_str() == ARCHIVE).count();
                let positional: Vec<&String> =
                    args.iter().filter(|a| a.as_str() != ARCHIVE).collect();
                if flags > 1
                    || positional.len() > 1
                    || positional.iter().any(|a| a.starts_with('-'))
                {
                    return Err(WorktreeOpError::InvalidOptions(REMOVE_USAGE.into()));
                }
                Ok(Self::Remove {
                    id: positional.first().map(|id| (*id).clone()),
                    archive: flags == 1,
                })
            }
            "gc" => match args {
                [] => Ok(Self::Gc { dry_run: false }),
                [flag] if flag == "--dry-run" => Ok(Self::Gc { dry_run: true }),
                _ => Err(WorktreeOpError::InvalidOptions(GC_USAGE.into())),
            },
            "recover" => single_id().map(Self::Recover),
            "archive" => match args {
                [] => Ok(Self::Archive(None)),
                [id] if !id.starts_with('-') => Ok(Self::Archive(Some(id.clone()))),
                _ => Err(usage()),
            },
            _ => Err(usage()),
        }
    }
}

/// The handler of `/worktree` as a prompt: the kernel parses the prompt and
/// calls it before the session is checked for writability, without an actor.
pub(crate) struct WorktreeCommands;

#[async_trait::async_trait]
impl querymt_agent_kernel::extension::BuiltinCommandHandler for WorktreeCommands {
    async fn handle(
        &self,
        runtime: &AgentRuntime,
        invocation: querymt_agent_core::slash::builtin::BuiltinInvocation,
        request: &PromptRequest,
    ) -> Result<PromptResponse, Error> {
        WorktreeExtension::handle_native_prompt(runtime, invocation, request).await
    }
}

/// Creates worktree sessions for [`WorktreeOps::create`] through the same
/// path as `session/new`, in the runtime that hosts the source session (or,
/// without a source, the runtime `session/new` would pick). The new session
/// is bound to that runtime's profile before it can run.
struct WorktreeSpawner<'a> {
    connection: &'a AgentRuntime,
    host: SessionHost<'a>,
}

#[async_trait::async_trait]
impl IsolatedSessionSpawner for WorktreeSpawner<'_> {
    async fn spawn(
        &self,
        cwd: PathBuf,
        session_workspace: serde_json::Value,
        name: Option<String>,
    ) -> Result<String, WorktreeOpError> {
        let meta = serde_json::Map::from_iter([(
            querymt_agent_core::meta::QUERYMT_META_NAMESPACE.to_string(),
            serde_json::json!({ querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY: session_workspace }),
        )]);
        let response = self
            .connection
            .materialize_new_session(&self.host, NewSessionRequest::new(cwd).meta(meta))
            .await
            // Preserve the stable isolation `code` attached by the session layer.
            .map_err(|err| WorktreeOpError::from_acp(&err))?;
        let session_id = response.session_id.to_string();
        if let Some(name) = name {
            self.host
                .handle()
                .config
                .storage
                .session_store()
                .set_session_name(&session_id, Some(name))
                .await?;
        }
        Ok(session_id)
    }

    async fn source_session_cwd(
        &self,
        session_id: &str,
    ) -> Result<Option<PathBuf>, WorktreeOpError> {
        let Some(session) = self
            .connection
            .config
            .storage
            .session_store()
            .get_session(session_id)
            .await?
        else {
            return Ok(None);
        };
        // Remote-hosted sessions have no local filesystem to isolate from.
        if self.connection.is_remote_session(session_id).await {
            return Ok(None);
        }
        let service = WorktreeExtension::service_of(self.host.handle())
            .ok_or(WorktreeOpError::ServiceUnavailable)?;
        Ok(service.resolve_session_cwd(session_id, session.cwd).await?)
    }
}

/// A native command without an id targets the issuing session's workspace.
fn native_target(id: Option<String>, session_id: &str) -> WorkspaceTarget {
    id.map_or_else(
        || WorkspaceTarget::Session(session_id.to_owned()),
        WorkspaceTarget::Workspace,
    )
}

/// State held while a handoff successor is recovered.
struct HandoffRecoveryGuard {
    previous: String,
    workspace_id: String,
    /// Exclusive activity lease, held until the transfer commits. `None` when
    /// the transfer had already committed.
    lease: Option<querymt_agent_services::worktree::gate::CheckoutActivityLease>,
}

impl HandoffRecoveryGuard {
    fn committed(previous: String, workspace_id: String) -> Self {
        Self {
            previous,
            workspace_id,
            lease: None,
        }
    }
}

impl WorktreeExtension {
    /// Preconditions for recovering a handoff successor whose previous owner
    /// still owns the workspace (crash before the transfer): the owner must
    /// be idle and unloaded, and the exclusive activity lease is held until
    /// the transfer commits. `None` for non-handoff recovery or when the
    /// transfer already committed.
    async fn guard_handoff_recovery(
        runtime: &AgentRuntime,
        successor: &str,
    ) -> Result<Option<HandoffRecoveryGuard>, WorktreeOpError> {
        let Some(intent) = runtime
            .config
            .provider
            .history_store()
            .get_pending_fork_isolation(successor)
            .await?
        else {
            return Ok(None);
        };
        let Some(workspace_id) = intent.handoff_workspace_id.clone() else {
            return Ok(None);
        };
        let previous = intent.source_session_id;
        let ops = Self::worktree_ops(
            runtime,
            Some(&WorkspaceTarget::Workspace(workspace_id.clone())),
        )
        .await?;
        let record = ops.lookup(&workspace_id).await?;
        let owner = record.ownership.owner_session_id.as_deref();
        if owner == Some(successor) {
            // Transfer already committed; only the barrier and (possibly) the
            // announcement are missing.
            return Ok(Some(HandoffRecoveryGuard::committed(
                previous,
                workspace_id,
            )));
        }
        if owner != Some(previous.as_str()) {
            // Let the service produce its stable refusal.
            return Ok(None);
        }
        runtime.quiesce_owner(&previous).await?;
        let lease = ops.acquire_exclusive_activity(&record).await?;
        // The owner may have changed while it was being unloaded.
        let record = ops.lookup(&workspace_id).await?;
        if record.ownership.owner_session_id.as_deref() != Some(previous.as_str()) {
            return Err(WorktreeOpError::rejected(
                "not_owner",
                "workspace ownership changed while recovery was starting",
            ));
        }
        Ok(Some(HandoffRecoveryGuard {
            previous,
            workspace_id,
            lease: Some(lease),
        }))
    }

    /// Record the handoff announcement on the previous owner's stream when
    /// recovery completed a transfer that never announced it. Best effort.
    async fn announce_recovered_handoff(
        runtime: &AgentRuntime,
        previous: &str,
        successor: &str,
        workspace_id: &str,
    ) {
        let Some(config) = runtime.hosting_config(previous).await else {
            return;
        };
        let already = match config
            .event_sink
            .journal()
            .load_session_stream(previous, None, None)
            .await
        {
            Ok(events) => events.into_iter().any(|event| {
                matches!(
                    querymt_agent_core::events::AgentEvent::from(event).kind,
                    AgentEventKind::WorktreeOwnershipTransferred {
                        successor_session_id: ref s, ..
                    } if s == successor
                )
            }),
            Err(err) => {
                tracing::warn!(previous, error = %err, "handoff recovery: journal unreadable");
                return;
            }
        };
        if already {
            return;
        }
        let seeded = runtime
            .config
            .provider
            .history_store()
            .get_history(successor)
            .await
            .map(|history| !history.is_empty())
            .unwrap_or(false);
        // Recovery finishes a command from an earlier run: no record.
        runtime
            .announce_handoff(previous, workspace_id, successor, seeded, None)
            .await;
    }

    /// Operations over the workspace service that administers `target`.
    ///
    /// Each runtime's service shares the host's workspace registry but owns
    /// its storage root, where checkout locks live, so the choice matters:
    ///
    /// - a session: the service of the runtime hosting it, which is the one
    ///   its `/worktree` catalog entry was advertised from;
    /// - a workspace: its owner's, else the service whose storage root created
    ///   the checkout, else the first (enough to read the record);
    /// - nothing (listing): the first service, in [`Self::workspace_services`]
    ///   order.
    ///
    /// # Errors
    ///
    /// [`WorktreeOpError::ServiceUnavailable`] when no service applies.
    async fn worktree_ops(
        runtime: &AgentRuntime,
        target: Option<&WorkspaceTarget>,
    ) -> Result<WorktreeOps, WorktreeOpError> {
        let service = match target {
            Some(WorkspaceTarget::Session(session_id)) => {
                Self::service_of(op_host(runtime, session_id).await?.handle())
            }
            Some(WorkspaceTarget::Workspace(workspace_id)) => {
                Self::workspace_service_for(runtime, workspace_id).await?
            }
            None => Self::workspace_services(runtime).await.into_iter().next(),
        };
        service
            .map(WorktreeOps::new)
            .ok_or(WorktreeOpError::ServiceUnavailable)
    }

    /// Workspace services in a stable order: this handle's, then those of
    /// the loaded profile runtimes by profile id.
    async fn workspace_services(
        runtime: &AgentRuntime,
    ) -> Vec<Arc<querymt_agent_services::worktree::WorkspaceService>> {
        let mut runtimes = match runtime
            .ports()
            .profile_host()
            .filter(|host| host.configured())
        {
            Some(profiles) => profiles.materialized_runtimes().await,
            None => Vec::new(),
        };
        runtimes.sort_unstable_by(|a, b| a.profile_id().cmp(b.profile_id()));
        Self::service_of(runtime)
            .into_iter()
            .chain(
                runtimes
                    .iter()
                    .filter_map(|runtime| Self::service_of(&runtime.handle)),
            )
            .collect()
    }

    /// The service administering workspace `workspace_id` (see
    /// [`Self::worktree_ops`]).
    async fn workspace_service_for(
        runtime: &AgentRuntime,
        workspace_id: &str,
    ) -> Result<Option<Arc<querymt_agent_services::worktree::WorkspaceService>>, WorktreeOpError>
    {
        let record = match runtime.config.storage.workspace_repository() {
            Some(registry) => {
                registry
                    .get_workspace(&querymt_agent_services::worktree::WorkspaceId::from_raw(
                        workspace_id,
                    ))
                    .await?
            }
            None => None,
        };
        if let Some(owner) = record
            .as_ref()
            .and_then(|record| record.ownership.owner_session_id.as_deref())
            && let Ok(host) = runtime.session_host(owner).await
            && let Some(service) = Self::service_of(host.handle())
        {
            return Ok(Some(service));
        }
        let services = Self::workspace_services(runtime).await;
        let creator = record.as_ref().and_then(|record| {
            querymt_agent_services::worktree::gc::route_by_creating_root(
                &services,
                |service| service.storage_root(),
                &record.checkout_path,
            )
        });
        // No creator: any service can read the shared registry; an operation
        // that needs the checkout's lease refuses.
        Ok(creator.or(services.first()).cloned())
    }

    /// Create a session with its own managed worktree, in the runtime that
    /// hosts its source session (its workspace service, execution config and
    /// profile binding), or where `session/new` would create it.
    ///
    /// # Errors
    ///
    /// Fails with a stable [`WorktreeOpError::code`] when the hosting runtime
    /// has no workspace service, the options are invalid, or isolation fails.
    pub async fn create_worktree_session(
        runtime: &AgentRuntime,
        request: WorktreeCreateRequest,
    ) -> Result<querymt_agent_services::worktree::WorktreeCreateResponse, WorktreeOpError> {
        let host = runtime
            .creation_host(request.source_session_id.as_deref())
            .await?;
        let service = Self::service_of(host.handle()).ok_or(WorktreeOpError::ServiceUnavailable)?;
        let spawner = WorktreeSpawner {
            connection: runtime,
            host,
        };
        WorktreeOps::new(service).create(&spawner, request).await
    }

    async fn handle_native_prompt(
        runtime: &AgentRuntime,
        invocation: querymt_agent_core::slash::builtin::BuiltinInvocation,
        req: &PromptRequest,
    ) -> Result<PromptResponse, Error> {
        let words: Vec<String> = invocation
            .args
            .split_whitespace()
            .map(str::to_owned)
            .collect();
        let session_id = req.session_id.to_string();
        // Require an accessible, locally hosted session before any
        // administration. A read-only session has no actor, so locality comes
        // from the session store rather than the actor registry. A session
        // that is not hosted here has no local stream to answer on, so this
        // refusal is an error response, with a stable code like every other.
        if !OwnerHost::is_local(runtime, &session_id)
            .await
            .map_err(|e| op_error_to_acp(&e))?
        {
            return Err(op_error_to_acp(&WorktreeOpError::rejected(
                "not_local",
                "worktree administration requires local filesystem execution",
            )));
        }
        // A previous owner has no workspace left to administer.
        let read_only = runtime
            .session_materializer
            .read_only_reason(&session_id)
            .await?;
        if let Some(reason @ ReadOnlyReason::OwnerTransferred { .. }) = &read_only {
            return Err(reason.error(&session_id));
        }

        // The command is recognised and runs from here on, so its reply
        // carries the record; a refused request above produced none. A usage
        // error is a reply too.
        let record = invocation.record(querymt_agent_core::meta::client_prompt_id_from_meta(
            req.meta.as_ref(),
        ));

        // Every failure below, usage errors included, is a visible reply: a
        // successful turn carrying the error code, never a bare JSON-RPC error.
        let parsed = NativeCommand::parse(&words);
        let durable_command = parsed.as_ref().ok().and_then(NativeCommand::durable_reply);
        let (result, announced_tip) = match parsed {
            Err(err) => (Err(err), None),
            Ok(command) => match read_only {
                Some(ReadOnlyReason::WorkspaceArchived { workspace_id })
                    if command.is_mutating() =>
                {
                    (
                        Err(WorktreeOpError::Worktree(
                            WorktreeError::WorkspaceArchived { workspace_id },
                        )),
                        None,
                    )
                }
                _ => Self::run_native_command(runtime, &session_id, command, &record).await,
            },
        };

        let (payload, text, code, archived) = match &result {
            Ok(value) => (value.clone(), value.to_string(), None, None),
            Err(err) => {
                let data = err.error_data();
                let archived = data.get("archived").and_then(serde_json::Value::as_bool);
                (
                    serde_json::json!({ "error": data }),
                    err.to_string(),
                    Some(err.code().to_owned()),
                    archived,
                )
            }
        };

        let answer = text.clone();

        // Output is a session update on the issuing session's ordered stream,
        // so the transport's event-tip hold delivers it before the response on
        // every connection attached to the session. An announcement already
        // recorded on this stream (handoff, self-archive, self `remove
        // --archive`) is the output. Otherwise a mutating command records a
        // durable reply that is replayed on load; everything else is a
        // transient message.
        let tip = match announced_tip {
            Some(tip) => tip,
            None => match runtime.hosting_config(&session_id).await {
                Some(config) => {
                    let transient = AgentEventKind::WorktreeCommandOutput {
                        code: code.clone(),
                        slash_command: Some(record.clone()),
                        text: text.clone(),
                    };
                    let tip = match durable_command {
                        Some(command) => {
                            let reply = AgentEventKind::WorktreeCommandCompleted {
                                slash_command: Some(record.clone()),
                                id: uuid::Uuid::now_v7().to_string(),
                                command: command.to_owned(),
                                code,
                                archived,
                                text,
                            };
                            match config.emit_event_persisted(&session_id, reply).await {
                                Ok(event) => event.session_seq,
                                Err(err) => {
                                    // Delivery never fails a completed operation.
                                    tracing::warn!(
                                        session_id,
                                        command,
                                        error = %err,
                                        "failed to record the worktree command reply; sending it transiently"
                                    );
                                    config.emit_ephemeral_event(&session_id, transient).await
                                }
                            }
                        }
                        None => config.emit_ephemeral_event(&session_id, transient).await,
                    };
                    // A session without an actor has nothing else to retire
                    // its stream.
                    if !runtime.session_has_actor(&session_id).await {
                        config.event_sink.retire_session_stream(&session_id).await;
                    }
                    tip
                }
                None => 0,
            },
        };
        let mut meta = serde_json::Map::new();
        meta.insert("querymt.worktree".into(), payload);
        let response = PromptResponse::new(StopReason::EndTurn).meta(meta);
        let response = with_run_outcome(response, &RunOutcome::Completed, answer);
        Ok(with_event_tip(response, tip))
    }

    /// Execute a parsed native command against the typed operations core.
    ///
    /// Returns the outcome plus the `session_seq` of a durable announcement
    /// on the issuing session's own stream, which then is the reply (also on
    /// a refusal that followed an archive).
    async fn run_native_command(
        runtime: &AgentRuntime,
        session_id: &str,
        command: NativeCommand,
        record: &querymt_agent_core::events::SlashCommandRecord,
    ) -> (Result<serde_json::Value, WorktreeOpError>, Option<i64>) {
        let mut tip = None;
        let result =
            Self::run_native_command_inner(runtime, session_id, command, record, &mut tip).await;
        (result, tip)
    }

    async fn run_native_command_inner(
        runtime: &AgentRuntime,
        session_id: &str,
        command: NativeCommand,
        record: &querymt_agent_core::events::SlashCommandRecord,
        tip: &mut Option<i64>,
    ) -> Result<serde_json::Value, WorktreeOpError> {
        // The session and its record, for the announcements that reply to
        // this command on the session's own stream.
        let issuer = Issuer {
            session_id,
            slash_command: Some(record),
        };
        fn to_value<T: Serialize>(value: &T) -> Result<serde_json::Value, WorktreeOpError> {
            serde_json::to_value(value).map_err(|e| WorktreeOpError::Internal(e.to_string()))
        }
        // Creation resolves the source's effective cwd (never a stale row cwd
        // copied from a fork source) and its runtime itself.
        let command = match command {
            NativeCommand::Create {
                include_local_changes,
                base_ref,
                name,
            } => {
                let response = Self::create_worktree_session(
                    runtime,
                    WorktreeCreateRequest {
                        cwd: String::new(),
                        include_local_changes: include_local_changes.then_some(true),
                        base_ref,
                        name,
                        source_session_id: Some(session_id.to_string()),
                    },
                )
                .await?;
                return to_value(&response);
            }
            other => other,
        };
        let own = WorkspaceTarget::Session(session_id.to_string());
        let ops = Self::worktree_ops(runtime, Some(&own)).await?;
        // A mutation of another workspace runs under that workspace's service.
        let ops_for = async |target: &WorkspaceTarget| match target {
            WorkspaceTarget::Session(_) => Ok(ops.clone()),
            WorkspaceTarget::Workspace(_) => Self::worktree_ops(runtime, Some(target)).await,
        };
        // A read without an explicit id targets the session's own workspace.
        let own_or = async |id: Option<String>| match id {
            Some(id) => Ok(id),
            None => ops
                .workspace_of_session(session_id)
                .await
                .map(|record| record.id.to_string()),
        };
        let value = match command {
            NativeCommand::Create { .. } => unreachable!("handled above"),
            // The owner actor is unloaded by the handoff, so the reply is the
            // durable announcement on the previous owner's stream.
            NativeCommand::Handoff(options) => {
                let (response, announced) = ops
                    .handoff_announced(runtime, &own, options, Some(record))
                    .await?;
                *tip = announced;
                return to_value(&response);
            }
            NativeCommand::List => to_value(&ops.list().await?),
            NativeCommand::Status(id) => to_value(&ops.status(&own_or(id).await?).await?),
            NativeCommand::Result(id) => to_value(&ops.result(&own_or(id).await?).await?),
            NativeCommand::Publish(id) => {
                let target = native_target(id, session_id);
                to_value(&ops_for(&target).await?.publish(&target).await?)
            }
            // Like `archive`, a merge that archives the issuer's own workspace
            // unloads the owner, so the archived update is the reply.
            NativeCommand::Merge {
                id,
                commit,
                follow_up,
                keep_commits,
            } => {
                let target = native_target(id, session_id);
                let outcome = ops_for(&target)
                    .await?
                    .merge_announced(
                        runtime,
                        &target,
                        MergeOptions {
                            commit,
                            follow_up,
                            keep_commits,
                        },
                        Some(issuer),
                    )
                    .await?;
                *tip = outcome
                    .announcement
                    .filter(|announcement| announcement.session_id == session_id)
                    .map(|announcement| announcement.seq);
                return to_value(&outcome.response);
            }
            NativeCommand::Remove { id, archive } => {
                let target = native_target(id, session_id);
                let outcome = ops_for(&target)
                    .await?
                    .remove_announced(runtime, &target, archive, Some(issuer))
                    .await;
                // The archived update states the removal outcome, refused or
                // not, so on the issuer's own stream it is the reply.
                *tip = outcome
                    .announcement
                    .filter(|announcement| announcement.session_id == session_id)
                    .map(|announcement| announcement.seq);
                to_value(&outcome.result?)
            }
            NativeCommand::Gc { dry_run } => {
                to_value(&Self::collect(runtime, &ops, session_id, dry_run).await?)
            }
            NativeCommand::Recover(id) => {
                let target = WorkspaceTarget::Workspace(id);
                to_value(&ops_for(&target).await?.recover(target.id()).await?)
            }
            // The owner is unloaded by the archive, so when the issuing session
            // is the owner the reply is the durable announcement on its stream.
            NativeCommand::Archive(id) => {
                let target = native_target(id, session_id);
                let outcome = ops_for(&target)
                    .await?
                    .archive_announced(runtime, &target, Some(issuer))
                    .await?;
                *tip = outcome
                    .announcement
                    .filter(|announcement| announcement.session_id == session_id)
                    .map(|announcement| announcement.seq);
                return to_value(&outcome.summary);
            }
        }?;
        Ok(value)
    }

    /// `querymt/worktree/create`: create a new isolated session with its own
    /// managed checkout. Returns the new session identity without moving the
    /// current session's workspace.
    pub(crate) async fn handle_ext_worktree_create(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeCreateRequest = parse_workspace_op_request(&req)?;
        render(Self::create_worktree_session(runtime, parsed).await)
    }

    /// `querymt/worktree/handoff`: move ownership of a ready workspace to a
    /// new session in the same checkout. The owner must be local and idle.
    pub(crate) async fn handle_ext_worktree_handoff(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeHandoffRequest = parse_workspace_op_request(&req)?;
        render(
            async {
                let target = WorkspaceTarget::from_parts(parsed.workspace_id, parsed.session_id)?;
                Self::worktree_ops(runtime, Some(&target))
                    .await?
                    .handoff(runtime, &target, parsed.options)
                    .await
            }
            .await,
        )
    }

    /// `querymt/worktree/list`: all managed workspaces, newest first.
    pub(crate) async fn handle_ext_worktree_list(
        runtime: &AgentRuntime,
    ) -> Result<ExtResponse, Error> {
        render(async { Self::worktree_ops(runtime, None).await?.list().await }.await)
    }

    /// `querymt/worktree/status`: durable record plus live Git state.
    pub(crate) async fn handle_ext_worktree_status(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeIdRequest = parse_workspace_op_request(&req)?;
        render(
            async {
                let target = WorkspaceTarget::Workspace(parsed.workspace_id);
                Self::worktree_ops(runtime, Some(&target))
                    .await?
                    .status(target.id())
                    .await
            }
            .await,
        )
    }

    /// `querymt/worktree/result`: retained baseline-relative review of
    /// published results; absence never implies integration. Read-only.
    pub(crate) async fn handle_ext_worktree_result(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeIdRequest = parse_workspace_op_request(&req)?;
        render(
            async {
                let target = WorkspaceTarget::Workspace(parsed.workspace_id);
                Self::worktree_ops(runtime, Some(&target))
                    .await?
                    .result(target.id())
                    .await
            }
            .await,
        )
    }

    /// `querymt/worktree/publish`: explicitly publish the current working
    /// state of a workspace as an immutable, reviewable result.
    pub(crate) async fn handle_ext_worktree_publish(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreePublishRequest = parse_workspace_op_request(&req)?;
        render(
            async {
                // Default to the caller's own workspace when only a session is given.
                let target = WorkspaceTarget::from_parts(parsed.workspace_id, parsed.session_id)?;
                Self::worktree_ops(runtime, Some(&target))
                    .await?
                    .publish(&target)
                    .await
            }
            .await,
        )
    }

    /// `querymt/worktree/merge`: merge a worktree into its source checkout
    /// as one squashed commit. `{workspace_id | session_id, commit?,
    /// archive?, remove?}`; `archive` and `remove` together are
    /// `invalid_options`.
    pub(crate) async fn handle_ext_worktree_merge(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeMergeRequest = parse_workspace_op_request(&req)?;
        render(
            async {
                let follow_up = parsed.follow_up()?;
                let target = WorkspaceTarget::from_parts(parsed.workspace_id, parsed.session_id)?;
                Self::worktree_ops(runtime, Some(&target))
                    .await?
                    .merge(
                        runtime,
                        &target,
                        MergeOptions {
                            commit: parsed.commit,
                            follow_up,
                            keep_commits: parsed.keep_commits,
                        },
                    )
                    .await
            }
            .await,
        )
    }

    /// Operations over every workspace service this runtime can see (its
    /// own and those of the loaded profile runtimes), for a collection that
    /// routes each workspace to the service whose storage root created its
    /// checkout (DEV-16, DEV-40).
    #[doc(hidden)]
    pub async fn collection_ops(runtime: &AgentRuntime) -> Vec<WorktreeOps> {
        Self::workspace_services(runtime)
            .await
            .into_iter()
            .map(WorktreeOps::new)
            .collect()
    }

    /// Collect the worktrees of the repository `session_id` works in.
    async fn collect(
        runtime: &AgentRuntime,
        ops: &WorktreeOps,
        session_id: &str,
        dry_run: bool,
    ) -> Result<WorktreeGcReport, WorktreeOpError> {
        // An unknown or remote-hosted session has no local checkout: its
        // persisted cwd is a path on another node and names no repository
        // here.
        if !OwnerHost::is_local(runtime, session_id).await? {
            return Err(WorktreeOpError::rejected(
                "not_local",
                "worktree administration requires local filesystem execution",
            ));
        }
        let cwd = OwnerHost::session_cwd(runtime, session_id)
            .await?
            .ok_or_else(|| {
                WorktreeOpError::InvalidOptions(format!(
                    "session {session_id} has no working directory to find the repository from"
                ))
            })?;
        let others = Self::collection_ops(runtime).await;
        ops.gc_for_cwd(runtime, &cwd, dry_run, &others).await
    }

    /// `querymt/worktree/gc`: archive and remove the integrated worktrees of
    /// the repository of a session, reconcile missing checkouts and expire
    /// old refs. `{session_id, dry_run?}`; the reply lists every workspace
    /// with its action and, when kept, a reason code.
    pub(crate) async fn handle_ext_worktree_gc(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeGcRequest = parse_workspace_op_request(&req)?;
        render(
            async {
                let target = WorkspaceTarget::Session(parsed.session_id.clone());
                let ops = Self::worktree_ops(runtime, Some(&target)).await?;
                Self::collect(runtime, &ops, &parsed.session_id, parsed.dry_run).await
            }
            .await,
        )
    }

    /// `querymt/worktree/remove`: conservative removal. Refuses active
    /// ownership or any content that would be lost; reports retained refs.
    pub(crate) async fn handle_ext_worktree_remove(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeTargetRequest = parse_workspace_op_request(&req)?;
        render(
            async {
                let target = WorkspaceTarget::from_parts(parsed.workspace_id, parsed.session_id)?;
                Self::worktree_ops(runtime, Some(&target))
                    .await?
                    .remove(runtime, &target, parsed.archive)
                    .await
            }
            .await,
        )
    }

    /// Archive inactive execution while preserving the durable session binding.
    pub(crate) async fn handle_ext_worktree_archive(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeTargetRequest = parse_workspace_op_request(&req)?;
        render(
            async {
                let target = WorkspaceTarget::from_parts(parsed.workspace_id, parsed.session_id)?;
                Self::worktree_ops(runtime, Some(&target))
                    .await?
                    .archive(runtime, &target)
                    .await
            }
            .await,
        )
    }

    /// Explicitly recover persisted allocation/removal intent, or release a
    /// pending fork-isolation startup barrier by session id; never starts an
    /// actor.
    pub(crate) async fn handle_ext_worktree_recover(
        runtime: &AgentRuntime,
        req: ExtRequest,
    ) -> Result<ExtResponse, Error> {
        let parsed: WorktreeRecoverRequest = parse_workspace_op_request(&req)?;
        match (parsed.workspace_id, parsed.session_id) {
            (None, Some(session_id)) => {
                // Session-scoped recovery: complete a pending isolated fork's
                // provisioning (reusing its bound workspace when a previous
                // attempt already attached it) and release the startup barrier.
                //
                // A handoff successor may still be waiting on the previous
                // owner: quiesce it and hold the exclusive lease around the
                // ownership transfer, exactly like a live handoff.
                let guard = Self::guard_handoff_recovery(runtime, &session_id)
                    .await
                    .map_err(|e| op_error_to_acp(&e))?;
                let response = runtime
                    .session_materializer
                    .recover_pending_fork(&session_id)
                    .await?;
                if let Some(guard) = guard {
                    drop(guard.lease);
                    Self::announce_recovered_handoff(
                        runtime,
                        &guard.previous,
                        &session_id,
                        &guard.workspace_id,
                    )
                    .await;
                }
                let workspace = response
                    .meta
                    .as_ref()
                    .and_then(|meta| meta.get("querymt"))
                    .and_then(|querymt| {
                        querymt.get(querymt_agent_services::worktree::SESSION_WORKSPACE_META_KEY)
                    })
                    .cloned()
                    .unwrap_or(serde_json::Value::Null);
                ext_json_response(&serde_json::json!({
                    "session_id": session_id,
                    "sessionWorkspace": workspace,
                }))
            }
            (workspace_id, session_id) => render(
                async {
                    // Rejects "both" and "neither" with the shared diagnostics.
                    match WorkspaceTarget::from_parts(workspace_id, session_id)? {
                        target @ WorkspaceTarget::Workspace(_) => {
                            let recovered: WorktreeRecoverResponse =
                                Self::worktree_ops(runtime, Some(&target))
                                    .await?
                                    .recover(target.id())
                                    .await?;
                            Ok(recovered)
                        }
                        WorkspaceTarget::Session(_) => unreachable!("handled above"),
                    }
                }
                .await,
            ),
        }
    }
}

// ── worktree ──────────────────────────────────────────────────────────────

/// A [`Method`] type and the function that serves it.
macro_rules! served {
    ($ext:ty, $method:ident, $name:expr, $serve:ident, |$h:ident, $req:ident| $call:expr) => {
        pub(crate) struct $method;

        impl Method for $method {
            const NAME: &'static str = $name;
            type Params = RawParams;
            type Reply = RawReply;
        }

        async fn $serve(_: &$ext, cx: CallCx<'_>, params: RawParams) -> Result<RawReply, Error> {
            let $h = cx.runtime();
            #[allow(unused_variables, reason = "unused in some build configs")]
            let $req = params.into_request($name);
            $call.await.map(RawReply::from)
        }
    };
}

/// Whether the runtime manages worktrees (its worktree extension holds a
/// workspace service).
fn with_workspace_service(h: &AgentRuntime) -> bool {
    WorktreeExtension::service_of(h).is_some()
}

/// The workspace service a runtime's worktree extension holds, kept in the
/// runtime's state: the one value the tools, the placement provider and the
/// readers of other runtimes look up.
struct WorktreeState(Arc<WorkspaceService>);

/// The runtime's workspace service, shared with the member.
struct WorktreeMember {
    service: Option<Arc<querymt_agent_services::worktree::WorkspaceService>>,
}

impl MemberInstaller for WorktreeMember {
    fn install_member(
        &self,
        member: &MemberBuildSpec,
        builder: &mut MemberBuilder,
    ) -> Result<(), InstallError> {
        // A member shares the service of the runtime that derives it when it
        // inherits the runtime's scope.
        let service = if member.scope == RuntimeScope::Inherit {
            self.service.clone()
        } else {
            None
        };
        // A member has the worktree extension of its own (it handles
        // `/worktree` as a prompt, lists the methods while it has the
        // service), and derives no members of its own.
        // The member is its own owner: its slot is filled once the member
        // is built (a member does not rely on `start`).
        let owner = Arc::new(OwnerHostSlot::new());
        builder.extension(WorktreeExtension::member_factory(owner.clone(), service));
        builder.after_build(move |runtime| {
            let weak: std::sync::Weak<AgentRuntime> = Arc::downgrade(runtime);
            let host: std::sync::Weak<dyn OwnerHost> = weak;
            owner.bind(host);
        });
        Ok(())
    }
}

/// The worktree extension. It states at install that a runtime with a
/// workspace service cannot resume a stored session from cold for a turn
/// that does not act for the owner (task 7.6, design D6). It does not state
/// owner rules: a workspace service does not refuse a restricted prompt
/// turn. It handles `/worktree` as a prompt, managed or not, and gives a
/// member the shared workspace service.
pub struct WorktreeExtension {
    managed: bool,
    /// The runtime's workspace service, as its configuration holds it: the
    /// one value the tools look up (design D5, task 7.10).
    service: Option<Arc<WorkspaceService>>,
    /// The placement provider: present if and only if the runtime holds a
    /// service (design D6, task 8.11).
    placement: Option<Arc<placement::WorktreePlacement>>,
    /// The session layer a tool reaches, filled with the runtime itself: by
    /// `start` for a root, after the build for a member.
    owner: Arc<OwnerHostSlot>,
    binds_on_start: bool,
    /// What a member of this runtime gets of it; `None` for a member, which
    /// derives no members.
    member_installer: Option<Arc<dyn MemberInstaller>>,
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl WorktreeExtension {
    const ID: ExtensionId = ExtensionId::new("worktree");

    /// The extension of a runtime that holds `service` (or none). The
    /// service is put in the runtime's state, where [`Self::service_of`]
    /// finds it, and the placement provider is built from it: both exist if
    /// and only if the runtime holds a service.
    fn of(service: Option<Arc<WorkspaceService>>, env: &ExtensionEnv, root: bool) -> Self {
        if let Some(service) = &service {
            env.state.get_or_init(|| WorktreeState(Arc::clone(service)));
        }
        Self {
            managed: service.is_some(),
            placement: service
                .clone()
                .map(|service| placement::WorktreePlacement::new(service, &env.config)),
            service: service.clone(),
            owner: Arc::new(OwnerHostSlot::new()),
            binds_on_start: root,
            member_installer: root
                .then(|| Arc::new(WorktreeMember { service }) as Arc<dyn MemberInstaller>),
        }
    }

    /// The extension of a member runtime, which gives nothing to members;
    /// `owner` is filled when the member is built.
    fn member_factory(
        owner: Arc<OwnerHostSlot>,
        service: Option<Arc<WorkspaceService>>,
    ) -> ExtensionFactory {
        Box::new(move |env| {
            Arc::new(Self {
                owner,
                ..Self::of(service, env, false)
            })
        })
    }

    /// The factory the composition root lists: the extension of a runtime
    /// that holds `service`, or of one that manages no worktrees.
    pub fn factory(service: Option<Arc<WorkspaceService>>) -> ExtensionFactory {
        Box::new(move |env| Arc::new(Self::of(service, env, true)))
    }

    /// The workspace service the worktree extension of `runtime` holds;
    /// `None` when the runtime has no worktree extension or the extension
    /// holds no service (the runtime then manages no worktrees).
    #[must_use]
    pub fn service_of(runtime: &AgentRuntime) -> Option<Arc<WorkspaceService>> {
        runtime
            .runtime_state()
            .get::<WorktreeState>()
            .map(|state| Arc::clone(&state.0))
    }
}

served!(
    WorktreeExtension,
    WorktreeCreate,
    "querymt/worktree/create",
    serve_worktree_create,
    |h, req| WorktreeExtension::handle_ext_worktree_create(h, req)
);
served!(
    WorktreeExtension,
    WorktreeHandoff,
    "querymt/worktree/handoff",
    serve_worktree_handoff,
    |h, req| WorktreeExtension::handle_ext_worktree_handoff(h, req)
);
served!(
    WorktreeExtension,
    WorktreeList,
    "querymt/worktree/list",
    serve_worktree_list,
    |h, req| WorktreeExtension::handle_ext_worktree_list(h)
);
served!(
    WorktreeExtension,
    WorktreeStatus,
    "querymt/worktree/status",
    serve_worktree_status,
    |h, req| WorktreeExtension::handle_ext_worktree_status(h, req)
);
served!(
    WorktreeExtension,
    WorktreeResult,
    "querymt/worktree/result",
    serve_worktree_result,
    |h, req| WorktreeExtension::handle_ext_worktree_result(h, req)
);
served!(
    WorktreeExtension,
    WorktreePublish,
    "querymt/worktree/publish",
    serve_worktree_publish,
    |h, req| WorktreeExtension::handle_ext_worktree_publish(h, req)
);
served!(
    WorktreeExtension,
    WorktreeMerge,
    "querymt/worktree/merge",
    serve_worktree_merge,
    |h, req| WorktreeExtension::handle_ext_worktree_merge(h, req)
);
served!(
    WorktreeExtension,
    WorktreeRemove,
    "querymt/worktree/remove",
    serve_worktree_remove,
    |h, req| WorktreeExtension::handle_ext_worktree_remove(h, req)
);
served!(
    WorktreeExtension,
    WorktreeRecover,
    "querymt/worktree/recover",
    serve_worktree_recover,
    |h, req| WorktreeExtension::handle_ext_worktree_recover(h, req)
);
served!(
    WorktreeExtension,
    WorktreeArchive,
    "querymt/worktree/archive",
    serve_worktree_archive,
    |h, req| WorktreeExtension::handle_ext_worktree_archive(h, req)
);

served!(
    WorktreeExtension,
    WorktreeGc,
    "querymt/worktree/gc",
    serve_worktree_gc,
    |h, req| WorktreeExtension::handle_ext_worktree_gc(h, req)
);

#[async_trait::async_trait]
impl Extension for WorktreeExtension {
    fn id(&self) -> ExtensionId {
        Self::ID
    }

    async fn start(&self, runtime: &WeakAgentRuntime) -> Result<(), ExtensionError> {
        if self.binds_on_start {
            let host: std::sync::Weak<dyn OwnerHost> = runtime.clone();
            self.owner.bind(host);
        }
        Ok(())
    }

    fn install(self: Arc<Self>, b: &mut AgentRuntimeBuilder) -> Result<(), InstallError> {
        if self.managed {
            b.restricted_cold_resume(|| false);
        }
        // What the worktree tools read from their context: the service the
        // extension holds, and the slot of the session layer. The initialize
        // answer's `querymt.workspace` entry is contributed here too, only
        // when the extension holds a service.
        if let Some(service) = &self.service {
            b.tool_state(service.clone());
            let service = Arc::clone(service);
            b.report(move |parts, _| {
                parts.initialize_meta.insert(
                    querymt_agent_core::meta::QUERYMT_META_NAMESPACE.to_string(),
                    serde_json::json!({ "workspace": service.capability_meta() }),
                );
            });
        }
        b.tool_state(self.owner.clone());
        // Where a session lives: the runtime's service places its sessions.
        // Root and member alike register the provider if and only if they
        // hold a service.
        if let Some(placement) = &self.placement {
            b.ports().session_placement(placement.clone())?;
        }
        // `/worktree` as a prompt, managed or not: without a workspace
        // service the handler answers with the unavailable reply itself.
        b.ports().builtin_command(
            querymt_agent_core::slash::builtin::Builtin::Worktree,
            Arc::new(WorktreeCommands),
        )?;
        if let Some(installer) = &self.member_installer {
            b.ports().member_installer(installer.clone());
        }
        // The eleven worktree methods are listed while the runtime manages
        // worktrees (it has a workspace service).
        b.method::<WorktreeCreate, _, _>(&self, serve_worktree_create)
            .when(with_workspace_service);
        b.method::<WorktreeHandoff, _, _>(&self, serve_worktree_handoff)
            .when(with_workspace_service);
        b.method::<WorktreeList, _, _>(&self, serve_worktree_list)
            .when(with_workspace_service);
        b.method::<WorktreeStatus, _, _>(&self, serve_worktree_status)
            .when(with_workspace_service);
        b.method::<WorktreeResult, _, _>(&self, serve_worktree_result)
            .when(with_workspace_service);
        b.method::<WorktreePublish, _, _>(&self, serve_worktree_publish)
            .when(with_workspace_service);
        b.method::<WorktreeMerge, _, _>(&self, serve_worktree_merge)
            .when(with_workspace_service);
        b.method::<WorktreeRemove, _, _>(&self, serve_worktree_remove)
            .when(with_workspace_service);
        b.method::<WorktreeRecover, _, _>(&self, serve_worktree_recover)
            .when(with_workspace_service);
        b.method::<WorktreeArchive, _, _>(&self, serve_worktree_archive)
            .when(with_workspace_service);
        b.method::<WorktreeGc, _, _>(&self, serve_worktree_gc)
            .when(with_workspace_service);
        Ok(())
    }
}

#[cfg(test)]
mod native_command_tests {
    use super::*;

    fn parse(line: &str) -> Result<NativeCommand, WorktreeOpError> {
        let words: Vec<String> = line.split_whitespace().map(str::to_owned).collect();
        NativeCommand::parse(&words)
    }

    #[test]
    fn advertised_subcommands_are_accepted() {
        use querymt_agent_core::slash::builtin::WORKTREE_SUBCOMMANDS;
        use strum::EnumCount as _;
        // The count is derived, so a new variant fails here until it is
        // advertised.
        assert_eq!(
            WORKTREE_SUBCOMMANDS.len(),
            NativeCommand::COUNT,
            "every NativeCommand variant is advertised, and nothing else"
        );
        for sub in WORKTREE_SUBCOMMANDS {
            // The minimal arguments each operation needs.
            let line = match sub.name {
                "recover" => "recover ws-1".to_owned(),
                name => name.to_owned(),
            };
            let parsed = parse(&line).unwrap_or_else(|err| {
                panic!("`/worktree {line}` is advertised but rejected: {err}")
            });
            assert_eq!(parsed.subcommand(), sub.name);
        }
        let mut names: Vec<&str> = WORKTREE_SUBCOMMANDS.iter().map(|sub| sub.name).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names.len(), WORKTREE_SUBCOMMANDS.len(), "names are unique");
    }

    #[test]
    fn parses_every_supported_command() {
        assert_eq!(
            parse("create").unwrap(),
            NativeCommand::Create {
                include_local_changes: false,
                base_ref: None,
                name: None
            }
        );
        assert_eq!(
            parse("create v1 child").unwrap(),
            NativeCommand::Create {
                include_local_changes: false,
                base_ref: Some("v1".into()),
                name: Some("child".into())
            }
        );
        assert_eq!(
            parse("create --include-local-changes child").unwrap(),
            NativeCommand::Create {
                include_local_changes: true,
                base_ref: None,
                name: Some("child".into())
            }
        );
        assert_eq!(
            parse("handoff").unwrap(),
            NativeCommand::Handoff(HandoffOptions::default())
        );
        let HandoffOptions { name, summary } = match parse("handoff next --summary").unwrap() {
            NativeCommand::Handoff(options) => options,
            other => panic!("unexpected {other:?}"),
        };
        assert_eq!((name.as_deref(), summary), (Some("next"), true));
        assert_eq!(parse("list").unwrap(), NativeCommand::List);
        assert_eq!(parse("status").unwrap(), NativeCommand::Status(None));
        assert_eq!(
            parse("publish ws-1").unwrap(),
            NativeCommand::Publish(Some("ws-1".into()))
        );
        assert_eq!(
            parse("remove ws-1").unwrap(),
            NativeCommand::Remove {
                id: Some("ws-1".into()),
                archive: false
            }
        );
        assert_eq!(
            parse("remove --archive").unwrap(),
            NativeCommand::Remove {
                id: None,
                archive: true
            }
        );
        assert_eq!(
            parse("remove ws-1 --archive").unwrap(),
            NativeCommand::Remove {
                id: Some("ws-1".into()),
                archive: true
            }
        );
        assert_eq!(parse("archive").unwrap(), NativeCommand::Archive(None));
        assert_eq!(
            parse("archive ws-1").unwrap(),
            NativeCommand::Archive(Some("ws-1".into()))
        );
        for mutating in ["create", "handoff", "archive", "merge"] {
            assert!(parse(mutating).unwrap().is_mutating(), "{mutating}");
        }
        assert_eq!(parse("merge").unwrap().durable_reply(), Some("merge"));
        // `publish` stays available to an archived owner: it only pins a
        // result ref, which a refused `remove --archive` needs.
        for allowed in [
            "list",
            "status",
            "result",
            "publish",
            "remove",
            "recover ws-1",
        ] {
            assert!(!parse(allowed).unwrap().is_mutating(), "{allowed}");
        }
    }

    #[test]
    fn parses_merge_commands() {
        let merge = |id: Option<&str>, commit: Option<&str>, follow_up| NativeCommand::Merge {
            id: id.map(str::to_owned),
            commit: commit.map(str::to_owned),
            follow_up,
            keep_commits: false,
        };
        assert_eq!(parse("merge").unwrap(), merge(None, None, None));
        assert_eq!(
            parse("merge ws-1").unwrap(),
            merge(Some("ws-1"), None, None)
        );
        assert_eq!(
            parse("merge --commit abc1234").unwrap(),
            merge(None, Some("abc1234"), None)
        );
        assert_eq!(
            parse("merge ws-1 --commit HEAD~1 --archive").unwrap(),
            merge(Some("ws-1"), Some("HEAD~1"), Some(FollowUp::Archive))
        );
        assert_eq!(
            parse("merge --remove ws-1").unwrap(),
            merge(Some("ws-1"), None, Some(FollowUp::Remove))
        );
    }

    #[test]
    fn parses_keep_commits_in_any_position() {
        let kept = |id: Option<&str>, commit: Option<&str>, follow_up| NativeCommand::Merge {
            id: id.map(str::to_owned),
            commit: commit.map(str::to_owned),
            follow_up,
            keep_commits: true,
        };
        assert_eq!(
            parse("merge --keep-commits").unwrap(),
            kept(None, None, None)
        );
        assert_eq!(
            parse("merge ws-1 --keep-commits --commit abc --archive").unwrap(),
            kept(Some("ws-1"), Some("abc"), Some(FollowUp::Archive))
        );
        assert_eq!(
            parse("merge --remove --keep-commits ws-1").unwrap(),
            kept(Some("ws-1"), None, Some(FollowUp::Remove))
        );
    }

    /// `--archive --remove` together is `invalid_options` before anything runs.
    #[test]
    fn archive_and_remove_together_are_rejected() {
        for line in ["merge --archive --remove", "merge ws-1 --remove --archive"] {
            let err = parse(line).unwrap_err();
            assert_eq!(err.code(), "invalid_options", "{line}");
        }
    }

    #[test]
    fn parses_gc_commands() {
        assert_eq!(parse("gc").unwrap(), NativeCommand::Gc { dry_run: false });
        assert_eq!(
            parse("gc --dry-run").unwrap(),
            NativeCommand::Gc { dry_run: true }
        );
        for invalid in ["gc --dry-run --dry-run", "gc ws-1", "gc --force", "gc -n"] {
            let err = parse(invalid).unwrap_err();
            assert!(
                matches!(&err, WorktreeOpError::InvalidOptions(m) if m == GC_USAGE),
                "{invalid}: {err:?}"
            );
        }
        // Cleanup of other workspaces: allowed from an archived session, and
        // its reply survives a reload.
        let gc = parse("gc").unwrap();
        assert!(!gc.is_mutating());
        assert_eq!(gc.durable_reply(), Some("gc"));
    }

    #[test]
    fn rejects_malformed_merge_commands() {
        for invalid in [
            "merge a b",
            "merge --commit",
            "merge --commit --archive",
            "merge --commit a --commit b",
            "merge --archive --archive",
            "merge --remove --remove",
            "merge --keep-commits --keep-commits",
            "merge --force",
            "merge -x",
        ] {
            let err = parse(invalid).unwrap_err();
            assert!(
                matches!(&err, WorktreeOpError::InvalidOptions(m) if m == MERGE_USAGE),
                "{invalid}: {err:?}"
            );
        }
    }

    #[test]
    fn rejects_malformed_and_forced_commands() {
        for invalid in [
            "",
            "list extra",
            "handoff a b",
            "handoff --summary --summary",
            "handoff --force",
            "create --force",
            "create HEAD name extra",
            "create --include-local-changes HEAD name",
            "create --include-local-changes --include-local-changes",
            "remove a b",
            "remove --archive --archive",
            "remove --force",
            "archive a b",
            "archive --force",
            "status a b",
            "bogus",
        ] {
            assert!(parse(invalid).is_err(), "{invalid:?} must be rejected");
        }
    }
}

/// Log targets: the worktree code logs under the crate's own module path,
/// which keeps the `querymt_agent` prefix that `querymt_agent=debug` filters
/// match; the old `querymt_agent_kernel::agent::handle::ext_worktree_ops`
/// path no longer does.
#[cfg(test)]
mod log_target_tests {
    const WORKTREE_PATH: &str = module_path!();

    #[test]
    fn agent_log_targets_keep_querymt_agent_prefix() {
        assert!(
            WORKTREE_PATH.starts_with("querymt_agent"),
            "{WORKTREE_PATH}"
        );
        assert_eq!(WORKTREE_PATH, "querymt_agent_worktree::log_target_tests");
    }
}
