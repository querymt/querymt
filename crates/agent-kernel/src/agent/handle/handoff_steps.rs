//! The session-layer steps of an ownership handoff, an archive and a removal
//! (`OwnerHost`, `HandoffHost`), over the runtime that hosts a session. The
//! worktree operations core (`querymt_agent_services::worktree`) calls them
//! through the two traits; they are kernel work (the compaction pipeline,
//! the admin-cancel registration, the materializer's pending-session steps,
//! the session store), so they stay on the runtime for every package that
//! passes a runtime as a host (the worktree extension, delegation's tool
//! context).

use super::*;
use crate::worktree::{HandoffHost, HandoffSummary, OwnerHost, WorktreeOpError};
use querymt_agent_core::events::{AgentEventKind, ArchiveMerge, ArchiveRemoval};
use std::path::PathBuf;

/// Session-layer steps shared by handoff, archive and removal.
#[async_trait::async_trait]
impl OwnerHost for AgentRuntime {
    async fn is_local(&self, session_id: &str) -> Result<bool, WorktreeOpError> {
        if self.is_remote_session(session_id).await {
            return Ok(false);
        }
        Ok(self
            .config
            .storage
            .session_store()
            .get_session(session_id)
            .await?
            .is_some())
    }

    async fn quiesce_owner(&self, session_id: &str) -> Result<(), WorktreeOpError> {
        let busy = self
            .unload_session_if_idle(session_id)
            .await
            .map_err(|err| WorktreeOpError::from_acp(&err))?;
        if busy {
            return Err(WorktreeOpError::rejected(
                "owner_active",
                format!("session {session_id} has a running turn or queued input"),
            ));
        }
        Ok(())
    }

    async fn ensure_idle(&self, session_id: &str) -> Result<(), WorktreeOpError> {
        let busy = self
            .session_is_busy(session_id)
            .await
            .map_err(|err| WorktreeOpError::from_acp(&err))?;
        if busy {
            return Err(WorktreeOpError::rejected(
                "owner_active",
                format!("session {session_id} has a running turn or queued input"),
            ));
        }
        Ok(())
    }

    async fn session_cwd(&self, session_id: &str) -> Result<Option<PathBuf>, WorktreeOpError> {
        Ok(self
            .config
            .storage
            .session_store()
            .get_session(session_id)
            .await?
            .and_then(|session| session.cwd))
    }

    async fn announce_archived(
        &self,
        owner: &str,
        workspace_id: &str,
        by_session_id: Option<&str>,
        slash_command: Option<&querymt_agent_core::events::SlashCommandRecord>,
        removal: Option<ArchiveRemoval>,
        merged: Option<ArchiveMerge>,
    ) -> Option<i64> {
        let config = self.hosting_config(owner).await?;
        let event = config
            .emit_event_persisted(
                owner,
                AgentEventKind::WorktreeArchived {
                    slash_command: slash_command.cloned(),
                    workspace_id: workspace_id.to_string(),
                    by_session_id: by_session_id.map(str::to_owned),
                    removal,
                    merged,
                },
            )
            .await;
        // The owner was unloaded by the quiesce step: no actor retires its stream.
        config.event_sink.retire_session_stream(owner).await;
        match event {
            Ok(event) => Some(event.session_seq),
            Err(err) => {
                tracing::warn!(owner, error = %err, "failed to record archive announcement");
                None
            }
        }
    }
}

/// Session-layer steps of an ownership handoff (see [`HandoffHost`]).
#[async_trait::async_trait]
impl HandoffHost for AgentRuntime {
    async fn summarize(&self, previous: &str) -> Result<HandoffSummary, WorktreeOpError> {
        summarize_in_runtime(op_host(self, previous).await?.handle(), previous).await
    }

    async fn seed_summary(&self, successor: &str, summary: &str) -> Result<(), WorktreeOpError> {
        seed_summary_in_runtime(op_host(self, successor).await?.handle(), successor, summary).await
    }

    /// The successor is created by the runtime hosting the previous owner (so
    /// it carries that runtime's execution config) and bound to the same
    /// profile/runtime before it can be published; otherwise it could never
    /// load once ownership moved.
    async fn create_pending_successor(
        &self,
        previous: &str,
        record: &crate::worktree::WorkspaceRecord,
        name: Option<String>,
    ) -> Result<String, WorktreeOpError> {
        let host = op_host(self, previous).await?;
        let runtime = host.handle();
        let successor =
            create_pending_successor_in_runtime(runtime, previous, record, name).await?;
        if let Some(binding) = host.binding()
            && let Some(profiles) = self.profile_host()
            && let Err(err) = profiles
                .set_session_binding(&successor, binding.clone())
                .await
        {
            discard_successor_in_runtime(runtime, &successor).await;
            return Err(WorktreeOpError::SessionStart(format!(
                "failed to bind handoff successor to the owner's profile: {err}"
            )));
        }
        Ok(successor)
    }

    async fn publish_successor(&self, successor: &str) -> Result<(), WorktreeOpError> {
        publish_successor_in_runtime(op_host(self, successor).await?.handle(), successor).await
    }

    async fn announce_handoff(
        &self,
        previous: &str,
        workspace_id: &str,
        successor: &str,
        summary_seeded: bool,
        slash_command: Option<&querymt_agent_core::events::SlashCommandRecord>,
    ) -> Option<i64> {
        self.announce_ownership_transfer(
            previous,
            workspace_id,
            successor,
            summary_seeded,
            slash_command,
        )
        .await
    }

    async fn discard_successor(&self, successor: &str) {
        match self.session_host(successor).await {
            Ok(host) => discard_successor_in_runtime(host.handle(), successor).await,
            Err(_) => discard_successor_in_runtime(self, successor).await,
        }
    }
}

/// The summary of the latest compaction in `messages` (an effective
/// history), when nothing but notices and tool records follows it: what a
/// handoff can seed without summarizing again.
fn current_compaction_summary(
    messages: &[querymt_agent_core::model::AgentMessage],
) -> Option<String> {
    use querymt_agent_core::projection::{FollowKind, request_follows};
    if request_follows(messages).answered != FollowKind::CompactionSummary {
        return None;
    }
    messages.iter().rev().find_map(|message| {
        message.parts.iter().find_map(|part| match part {
            querymt_agent_core::model::MessagePart::Compaction { summary, .. } => {
                Some(summary.clone())
            }
            _ => None,
        })
    })
}
/// [`AgentRuntime::session_host`] with the error as a typed operation error.
pub(crate) async fn op_host<'a>(
    runtime: &'a AgentRuntime,
    session_id: &str,
) -> Result<SessionHost<'a>, WorktreeOpError> {
    runtime
        .session_host(session_id)
        .await
        .map_err(|err| WorktreeOpError::from_acp(&err))
}

/// The previous owner's handoff summary, produced by the compaction
/// pipeline ([`summarize_history`]) with trigger `handoff`: both
/// compaction hooks run, a `pre_compaction` block is reported as
/// [`HandoffSummary::Blocked`], and the owner's active task is appended.
/// No compaction events are emitted and nothing is stored on the owner.
///
/// When the owner's latest compaction summary is current (only notices
/// and tool records follow it), that summary is returned as it is: no
/// hook runs and no request is sent.
async fn summarize_in_runtime(
    runtime: &AgentRuntime,
    previous: &str,
) -> Result<HandoffSummary, WorktreeOpError> {
    use crate::agent::execution::{
        SummaryContext, SummaryOutcome, TRIGGER_HANDOFF, summarize_history,
    };
    let failed = |message: String| WorktreeOpError::rejected("summary_failed", message);
    let cancelled = || {
        WorktreeOpError::rejected(
            "summary_cancelled",
            "the handoff summary was cancelled; ownership is unchanged",
        )
    };
    // The owner's actor is already unloaded, so `session/cancel` finds no
    // actor to stop: it reaches this step through the registration.
    let cancel = runtime.admin_cancels.begin(previous);
    let handle = runtime
        .config
        .provider
        .with_session(previous)
        .await
        .map_err(|err| failed(err.to_string()))?;
    let messages = handle
        .get_effective_agent_history()
        .await
        .map_err(|err| failed(err.to_string()))?;
    if messages.is_empty() {
        return Ok(HandoffSummary::Empty);
    }
    if let Some(summary) = current_compaction_summary(&messages) {
        // Honour a cancel accepted while the history was read.
        let token = cancel.token().clone();
        drop(cancel);
        if token.is_cancelled() {
            return Err(cancelled());
        }
        return Ok(HandoffSummary::Summary(
            crate::session::summary_fit::for_handoff(summary, previous),
        ));
    }
    // The task the previous owner was working on, from its stored state:
    // its actor is unloaded, so there is no live run to read it from.
    let active_task = runtime
        .config
        .provider
        .history_store()
        .get_current_task(previous)
        .await
        .map_err(|err| failed(err.to_string()))?;
    // The handoff summary is a paid request outside any prompt: charge it
    // to a maintenance cycle of the previous session.
    let accounting = runtime
        .config
        .event_sink
        .session_accounting(previous)
        .await
        .map_err(|err| failed(format!("accounting unavailable: {err}")))?;
    let cycle = querymt_agent_services::accounting::CycleAccounting::begin_maintenance(accounting);
    // One id for both hooks: the handoff is not part of any run.
    let turn_id = uuid::Uuid::now_v7().to_string();
    // The owner's actor is unloaded, so the mode it ran in is not live
    // state; hooks are told the agent's current default.
    let default_mode = runtime
        .config
        .default_mode
        .lock()
        .map_or(crate::agent::core::AgentMode::Build, |mode| *mode);
    let permission_mode = crate::extension::hook_stages::permission_mode_label(default_mode);
    let session_cwd = handle.session().cwd.clone();
    // The summary is sent where `[agent.execution.compaction]` says (the
    // previous session's provider and model when it says nothing), like
    // any other compaction. Building a provider can wait (a retry, a
    // credential refresh, a mesh lookup) while the workspace is held
    // exclusively, so the cancel reaches this step too, and the request
    // itself (between retries, for a reply, between stream chunks).
    let outcome = summarize_history(
        &runtime.config,
        SummaryContext {
            session: &handle,
            session_id: previous,
            turn_id: &turn_id,
            cwd: session_cwd.as_deref(),
            permission_mode,
            trigger: TRIGGER_HANDOFF,
            instructions: None,
            prompt_limit: None,
            tool_changes: false,
            cancel: cancel.token(),
            cycle: &cycle,
            active_task: active_task.as_ref(),
            turn: None,
            lifecycle: None,
        },
        &messages,
    )
    .await;
    // The previous owner was unloaded by quiesce, so no actor retires the
    // stream and accounting set up above. Release them now so no later
    // failure leaks them; a successful announcement reopens the stream.
    // The local holders must go first or the stream is not released.
    drop(cycle);
    runtime
        .config
        .event_sink
        .retire_session_stream(previous)
        .await;
    // The step stays cancellable until here: deregister it, then honour
    // any cancel it accepted, including one that arrived as the summary
    // finished or while the stream was retired. The handoff has created
    // nothing, so nothing is left behind.
    let token = cancel.token().clone();
    drop(cancel);
    if token.is_cancelled() {
        return Err(cancelled());
    }
    match outcome.map_err(|err| failed(err.to_string()))? {
        SummaryOutcome::Summary(summarized) => Ok(HandoffSummary::Summary(
            crate::session::summary_fit::for_handoff(summarized.result.summary, previous),
        )),
        SummaryOutcome::Blocked { message } => Ok(HandoffSummary::Blocked(message)),
        // Nothing was sent: say so, instead of blaming the provider.
        SummaryOutcome::PriceLimit { message } => {
            let mut chars = message.chars();
            let message = match chars.next() {
                Some(first) => first.to_lowercase().chain(chars).collect(),
                None => message,
            };
            Err(failed(format!("summary not requested: {message}")))
        }
    }
}

async fn seed_summary_in_runtime(
    runtime: &AgentRuntime,
    successor: &str,
    summary: &str,
) -> Result<(), WorktreeOpError> {
    runtime
        .session_materializer
        .seed_handoff_summary(successor, summary)
        .await
        .map_err(|err| WorktreeOpError::rejected("summary_failed", err.to_string()))
}

async fn create_pending_successor_in_runtime(
    runtime: &AgentRuntime,
    previous: &str,
    record: &crate::worktree::WorkspaceRecord,
    name: Option<String>,
) -> Result<String, WorktreeOpError> {
    runtime
        .session_materializer
        .create_pending_handoff_successor(previous, record, name)
        .await
        .map_err(|err| WorktreeOpError::from_acp(&err))
}

async fn publish_successor_in_runtime(
    runtime: &AgentRuntime,
    successor: &str,
) -> Result<(), WorktreeOpError> {
    runtime
        .session_materializer
        .publish_handoff_successor(successor)
        .await
        .map_err(|err| WorktreeOpError::from_acp(&err))
}

async fn discard_successor_in_runtime(runtime: &AgentRuntime, successor: &str) {
    runtime
        .session_materializer
        .discard_pending_handoff_successor(successor)
        .await;
}
