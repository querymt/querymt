//! When runs and messages happened, as far as the host said.
//!
//! Only times of the host's clock are kept: the timestamps of journal
//! events, the `atMs` of state updates and the acceptance time of a waiting
//! input. The live stream says nothing about when a message was stored or an
//! input accepted: those times are `None` until a load brings the journal.
//! Runs and inputs are joined by id when a time is read, so an older page
//! completes the messages of newer turns.

use super::{Store, TurnRef, push_unique};
use crate::entry::EntryKind;
use querymt_agent_protocol_types::events::{AgentEventKind, RunOutcome};
use std::collections::BTreeMap;

/// Start and end of a run in milliseconds since the epoch, whole seconds.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct RunTimes {
    pub started_ms: Option<i64>,
    /// `None` as well for an interrupted run: the agent closes it when it
    /// next opens the session, not when it stopped.
    pub ended_ms: Option<i64>,
    pub cancelled: bool,
}

/// When the host had a message, in milliseconds since the epoch.
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MessageTimes<'a> {
    /// A waiting input was accepted, the prompt of a run started it, any
    /// other message was stored.
    pub at_ms: Option<i64>,
    pub input: Option<TakenInput<'a>>,
}

/// The waiting input a user message was.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TakenInput<'a> {
    pub input_id: &'a str,
    /// It started its run from the queue; otherwise it steered a running one.
    pub queued: bool,
    /// The run started, or the steering was applied.
    pub taken_ms: Option<i64>,
}

#[derive(Debug, Default)]
pub(super) struct Run {
    times: RunTimes,
    queued_input: Option<String>,
}

/// The steering input a user message was, and when it was applied.
#[derive(Debug)]
pub(super) struct Steer {
    input_id: String,
    applied_ms: Option<i64>,
}

/// The id of the turn of run `run_id`.
pub(super) fn run_turn(run_id: &str) -> String {
    format!("run-{run_id}")
}

/// 0 stands for an unknown time.
fn known(ms: i64) -> Option<i64> {
    (ms > 0).then_some(ms)
}

impl Store {
    /// The event about to be replayed: its time, and what it says of runs
    /// and inputs besides the update it stands for.
    pub(crate) fn observe_event(&mut self, timestamp: Option<i64>, kind: &AgentEventKind) {
        self.event_ms = timestamp.and_then(|secs| known(secs.checked_mul(1000)?));
        match kind {
            AgentEventKind::RunStarted { run_id, .. } => self.run_started(run_id, self.event_ms),
            AgentEventKind::RunCompleted {
                run_id, outcome, ..
            } => {
                let interrupted = outcome == RunOutcome::Interrupted.as_str();
                let at = self.event_ms.filter(|_| !interrupted);
                self.run_ended(run_id, at, outcome == RunOutcome::Cancelled.as_str());
            }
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
                let accepted = accepted_at_ms.and_then(|ms| i64::try_from(ms).ok());
                self.input_accepted(input_id, accepted.or(self.event_ms));
            }
            AgentEventKind::QueuedInputStarted { input_id, run_id } => {
                self.queued_input_started(input_id, run_id);
            }
            AgentEventKind::SteeringApplied {
                input_id, run_id, ..
            } => self.steering_applied(input_id, run_id),
            _ => {}
        }
    }

    /// Run `run_id` is active. Only the first word of a run can tell its
    /// start: a later `running` resumes it after a wait.
    pub(crate) fn run_started(&mut self, run_id: &str, at_ms: Option<i64>) {
        self.runs.entry(run_turn(run_id)).or_insert_with(|| Run {
            times: RunTimes {
                started_ms: at_ms.and_then(known),
                ..RunTimes::default()
            },
            queued_input: None,
        });
    }

    pub(crate) fn run_ended(&mut self, run_id: &str, at_ms: Option<i64>, cancelled: bool) {
        let turn = run_turn(run_id);
        let times = &mut self.runs.entry(turn.clone()).or_default().times;
        times.ended_ms = at_ms.and_then(known);
        times.cancelled = cancelled;
        if times.ended_ms.is_some() && self.turns.contains_key(&turn) {
            push_unique(&mut self.updated, &turn);
        }
    }

    pub(crate) fn input_accepted(&mut self, input_id: &str, at_ms: Option<i64>) {
        if let Some(at) = at_ms.and_then(known) {
            self.accepted.entry(input_id.to_owned()).or_insert(at);
        }
    }

    pub(crate) fn queued_input_started(&mut self, input_id: &str, run_id: &str) {
        let run = self.runs.entry(run_turn(run_id)).or_default();
        run.queued_input = Some(input_id.to_owned());
    }

    /// Run `run_id` took the steering `input_id`. The agent sends its message
    /// right before it says so: it is the newest entry, or it is missing.
    pub(crate) fn steering_applied(&mut self, input_id: &str, run_id: &str) {
        let applied_ms = self.event_ms;
        let newest = self.last_key();
        if let Some(slot) = newest.and_then(|key| self.items.get_mut(&key))
            && matches!(slot.entry.kind, EntryKind::UserMessage(_))
            && slot.turn == run_turn(run_id)
            && slot.steer.is_none()
        {
            slot.steer = Some(Steer {
                input_id: input_id.to_owned(),
                applied_ms,
            });
            push_unique(&mut self.updated, &slot.turn);
        }
    }

    /// Take over what an older page says. The turns of queued inputs that
    /// only now have an acceptance time are reported as updated.
    pub(super) fn merge_times(
        &mut self,
        runs: BTreeMap<String, Run>,
        accepted: BTreeMap<String, i64>,
    ) {
        for (turn, run) in &self.runs {
            if let Some(input) = &run.queued_input
                && accepted.contains_key(input)
                && !self.accepted.contains_key(input)
                && self.turns.contains_key(turn)
            {
                push_unique(&mut self.updated, turn);
            }
        }
        for (turn, run) in runs {
            self.runs.entry(turn).or_insert(run);
        }
        for (input, at) in accepted {
            self.accepted.entry(input).or_insert(at);
        }
    }

    /// Whether turn `id` has other times than in `before`, which holds the
    /// same entries.
    pub(super) fn times_differ(&self, before: &Store, id: &str) -> bool {
        let (Some(now), Some(old)) = (self.turn_ref(id), before.turn_ref(id)) else {
            return false;
        };
        now.run_times() != old.run_times()
            || now
                .entries()
                .any(|entry| now.message_times(&entry.id) != old.message_times(&entry.id))
    }
}

impl<'a> TurnRef<'a> {
    /// Start and end of the turn's run; `None` for a turn without a known
    /// run (a fork copies the messages, not the runs).
    pub fn run_times(self) -> Option<RunTimes> {
        self.store.runs.get(self.id).map(|run| run.times)
    }

    /// When the host had the message with entry id `id`; empty for other
    /// entries and for what it did not say.
    pub fn message_times(self, id: &str) -> MessageTimes<'a> {
        let store = self.store;
        let user = |key: &i64| matches!(store.kind(*key), Some(EntryKind::UserMessage(_)));
        let Some((key, slot)) = store
            .by_entry
            .get(id)
            .and_then(|key| Some((key, store.items.get(key)?)))
        else {
            return MessageTimes::default();
        };
        let run = store.runs.get(self.id);
        let (at_ms, input) = match &slot.entry.kind {
            EntryKind::AssistantMessage(_) => (slot.stored_ms, None),
            EntryKind::UserMessage(_) => match (&slot.steer, run) {
                (Some(steer), _) => (
                    store.accepted.get(&steer.input_id).copied(),
                    Some(TakenInput {
                        input_id: &steer.input_id,
                        queued: false,
                        taken_ms: steer.applied_ms,
                    }),
                ),
                // The message a run starts with.
                (None, Some(run)) if self.keys.iter().find(|key| user(key)) == Some(key) => {
                    match &run.queued_input {
                        Some(input_id) => (
                            store.accepted.get(input_id).copied(),
                            Some(TakenInput {
                                input_id,
                                queued: true,
                                taken_ms: run.times.started_ms,
                            }),
                        ),
                        None => (run.times.started_ms.or(slot.stored_ms), None),
                    }
                }
                _ => (slot.stored_ms, None),
            },
            _ => (None, None),
        };
        MessageTimes { at_ms, input }
    }
}
