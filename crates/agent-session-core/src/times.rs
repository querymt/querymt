//! When messages were written and runs started and ended.
//!
//! Every time is one an input carries: the event's own time on a load, the
//! host's time of a state update, else the client's clock when an input
//! arrived live. They are whole seconds, as the agent stores them, so a
//! message has the same time live and after a load. What no input says stays
//! `None`; a replayed notification says nothing about when it happened.

use crate::core::SessionCore;
use crate::entry::EntryKind;
use querymt_agent_protocol_types::events::{AgentEventKind, RunOutcome};

/// A time in milliseconds as the agent stores it: whole seconds. `None` for
/// 0, which stands for an unknown time.
pub(crate) fn whole_seconds(ms: i64) -> Option<i64> {
    (ms >= 1000).then(|| ms - ms % 1000)
}

/// What is known about one run.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct RunTimes {
    pub started_ms: Option<i64>,
    pub ended_ms: Option<i64>,
    /// The run was started by a queued input.
    pub queued: Option<QueuedInput>,
}

/// The queued input that started a run.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct QueuedInput {
    /// `None` when the view never saw it being queued.
    written_ms: Option<i64>,
    started_ms: Option<i64>,
}

/// The id of the turn of run `run_id`.
pub(crate) fn run_turn(run_id: &str) -> String {
    format!("run-{run_id}")
}

impl SessionCore {
    /// The times a journal event carries besides the update it stands for.
    pub(crate) fn observe_event_times(&mut self, kind: &AgentEventKind) {
        let now = self.store.now_ms;
        match kind {
            AgentEventKind::RunStarted { run_id, .. } => self.store.run_started(run_id, now),
            // An interrupted run is closed when the agent next starts, which
            // may be days after it stopped.
            AgentEventKind::RunCompleted {
                run_id, outcome, ..
            } if outcome != RunOutcome::Interrupted.as_str() => self.store.run_ended(run_id, now),
            AgentEventKind::SteeringAccepted {
                input_id,
                accepted_at_ms,
                ..
            }
            | AgentEventKind::InputQueued {
                input_id,
                accepted_at_ms,
                ..
            } => {
                let accepted = accepted_at_ms
                    .and_then(|ms| i64::try_from(ms).ok())
                    .and_then(whole_seconds);
                self.input_written(input_id, accepted.or(now));
            }
            AgentEventKind::QueuedInputStarted { input_id, run_id } => {
                self.queued_input_started(input_id, run_id);
            }
            AgentEventKind::SteeringApplied {
                input_id,
                run_id,
                latency_ms,
                ..
            } => self.steering_applied(input_id, run_id, Some(*latency_ms)),
            _ => {}
        }
    }

    /// The user wrote the steering or queued input `input_id`.
    pub(crate) fn input_written(&mut self, input_id: &str, at_ms: Option<i64>) {
        if let Some(at) = at_ms.and_then(whole_seconds) {
            self.store
                .inputs_written
                .entry(input_id.to_owned())
                .or_insert(at);
        }
    }

    /// The queued input `input_id` starts run `run_id`: the run's first
    /// message, which follows, is that input.
    pub(crate) fn queued_input_started(&mut self, input_id: &str, run_id: &str) {
        let queued = QueuedInput {
            written_ms: self.store.inputs_written.get(input_id).copied(),
            started_ms: self.store.now_ms,
        };
        self.store
            .change_run(run_id, |run| run.queued = Some(queued));
    }

    /// The run took the steering `input_id`: the message it put last into the
    /// turn. The message's own time is when the agent read it.
    pub(crate) fn steering_applied(
        &mut self,
        input_id: &str,
        run_id: &str,
        latency_ms: Option<u64>,
    ) {
        let written = self
            .store
            .inputs_written
            .get(input_id)
            .copied()
            .or_else(|| {
                let latency = i64::try_from(latency_ms?).ok()?;
                whole_seconds(self.store.now_ms?.checked_sub(latency)?)
            });
        self.store
            .change_last_user_message(&run_turn(run_id), |entry| {
                if entry.read_at_ms.is_none() {
                    entry.read_at_ms = entry.at_ms;
                    entry.at_ms = written;
                }
            });
    }

    /// When a message that enters the view was written, and when the agent
    /// took it if that was later. `sent_ms`: when this client sent it.
    ///
    /// The prompt that opens a run was sent when the run started; a hook may
    /// hold it back for a while before it is stored.
    pub(crate) fn user_message_times(&self, sent_ms: Option<i64>) -> (Option<i64>, Option<i64>) {
        let store = &self.store;
        let run = store
            .update_run
            .as_ref()
            .or(store.active_run.as_ref())
            .map(|run| run_turn(run))
            .filter(|turn| !store.has_user_message(turn))
            .and_then(|turn| store.runs.get(&turn));
        match run {
            Some(RunTimes {
                queued: Some(queued),
                ..
            }) => (queued.written_ms, queued.started_ms),
            _ => (
                run.and_then(|run| run.started_ms)
                    .or(sent_ms)
                    .or(store.now_ms),
                None,
            ),
        }
    }

    /// The agent stored the assistant message `message_id`: its text is
    /// complete now, which the last piece of it did not say.
    pub(crate) fn assistant_message_stored(&mut self, message_id: &str) {
        if let Some(key) = self.store.idx.assistant.get(message_id).copied() {
            self.store.touch(key);
        }
    }
}

/// The newest assistant message's time: the end of a turn no run is known of.
pub(crate) fn last_answer_ms<'a>(
    entries: impl DoubleEndedIterator<Item = &'a crate::entry::Entry>,
) -> Option<i64> {
    entries
        .rev()
        .find(|entry| matches!(entry.kind, EntryKind::AssistantMessage(_)))?
        .at_ms
}
