//! Attaching MCP servers to open sessions (`attach-session-mcp-servers`,
//! design D10, tasks 6.4 and 6.5): the pending / held / sending / reconciling
//! state machine, the chips drawn from it, and the follow-up after
//! `session/load`.
//!
//! ```text
//! Applied --selection changed, idle--> Sending
//! Applied --selection changed, turn--> Pending (waits for idle)
//! Pending --idle, inventory loading or its read failed--> Pending (the read's answer pumps again)
//! Pending --idle, would remove another client's servers--> Held (waits for the user)
//! Applied --the user's own change would remove another client's servers--> Held (also during a turn)
//! Held --Remove (confirm_held_mcp)--> Pending (sent when idle)
//! Held --Discard my change (drop_held_mcp)--> Applied (nothing sent)
//! Held --new selection--> Pending
//! Sending --before the request: turn started or a newer selection--> Pending
//! Sending --before the request: inventory loading or its read failed--> Pending (the read's answer pumps again)
//! Sending --before the request: idle, another client's servers--> Held
//! Sending --answer (ok or error) or connection lost--> Reconciling
//! Reconciling --newest inventory read--> Applied (attached = what the agent reports)
//! Reconciling --agent refused, inventory read failed--> Applied (the selection from before)
//! Reconciling --agent accepted, inventory read failed--> Reconciling (read again, 1 s doubling, 5 reads at most)
//! Reconciling --agent accepted, method unknown or 5 reads failed--> Applied (what was sent)
//! Reconciling --connection lost--> Reconciling (read again when the agent is back)
//! ```
//!
//! `Pending` and `Held` are not `Phase`s: both are `Phase::Applied` with a
//! pending selection, `Held` also with `Flow::held` set.
//!
//! A resume replaces every client-supplied server, so one that would remove
//! servers another client attached is held until the user confirms removing
//! them ([`AgentsStore::mcp_held`]). This is checked when the user makes the
//! change, when it would go out and again right before the request, against
//! the inventory as it is then; the session must also still be idle then, else the change waits
//! for the turn to end.
//!
//! The persisted attached list ([`McpServers::attached`]) is the *applied*
//! selection. A selection that is not applied yet is the flow's `pending`
//! list, or the `sent` list of the resume in flight; [`AgentsStore::mcp_selection`]
//! is what the user asked for. Four things change the selection and share
//! this machine: the `+` menu and a chip's remove, a chip's retry (the same
//! list again), a saved server edited while attached to an open session, and
//! the follow-up after `session/load`.
//!
//! One resume per session is in flight. The session is idle when its view
//! says so (`view.running()`); the machine is pumped when the selection
//! changes, when the session's run state turns idle
//! ([`OpenSessionEvent::Idle`]), when a load ends and when the agent's
//! connection comes back. Nothing here sends `replayFrom`.

use std::collections::HashMap;
use std::time::Duration;

use gpui_kit::*;

use super::AgentsStore;
use super::mcp_notice::{self, SkippedKind};
use super::mcp_secrets::SecretError;
use super::mcp_servers::{build_servers, resume_params};
use super::mcp_tools::{Inventories, Status, ToolsError, ToolsState};
use crate::panics::background;
use crate::session::open::SessionKey;

/// The live state of the MCP flows and inventories of open sessions. Not
/// persisted.
#[derive(Default)]
pub(crate) struct McpLive {
    pub(super) tools: Inventories,
    flows: HashMap<SessionKey, Flow>,
}

#[derive(Default)]
struct Flow {
    /// What the user selected while the session could not take a change
    /// yet; `None` when nothing waits.
    pending: Option<Vec<String>>,
    /// Send `pending` even when it equals the applied list (a retry, an
    /// edited server, the follow-up after a load).
    force: bool,
    phase: Phase,
    /// Why the last change failed, shown by the servers button and dialog.
    error: Option<McpError>,
    /// Servers another client attached that the user agreed to remove with
    /// the waiting (or sending) selection.
    approved: Vec<String>,
    /// The waiting selection would remove these servers of another client,
    /// which the user has not agreed to: it is not sent until they do.
    held: Option<Vec<String>>,
    /// The inventory was read again after a failed read for the waiting
    /// selection: a second failure is shown instead of reading in a loop.
    rechecked: bool,
}

/// Why the last change of a session's servers failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpError {
    pub(crate) text: String,
    /// `text` without the words that say what failed.
    pub(crate) reason: String,
    /// What the failed change added and removed, to name it and to try it
    /// again; empty when it was no change of the list.
    pub(crate) servers: Vec<FailedServer>,
    /// The agent's raw JSON-RPC error, when it answered with one.
    pub(crate) details: Option<String>,
}

/// A server of a change that failed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FailedServer {
    id: String,
    pub(crate) name: String,
    /// The change added it, else it removed it.
    pub(crate) added: bool,
}

/// What a held change would do to a session's servers, by their names.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct McpChange {
    /// Another client's servers it would remove.
    pub(crate) elsewhere: Vec<String>,
    /// The user's own servers it detaches.
    pub(crate) removed: Vec<String>,
    pub(crate) added: Vec<String>,
    pub(crate) kept: Vec<String>,
}

impl McpError {
    /// The agent refused the change of `servers`. Its reason is in the error's `data`,
    /// behind a message that only names the kind ("Invalid request").
    fn refused(err: &crate::rpc::RpcError, servers: Vec<FailedServer>) -> Self {
        let raw = err.raw();
        let reason = raw.and_then(|raw| raw.get("data")).and_then(|data| {
            [Some(data), data.get("message"), data.get("error")]
                .into_iter()
                .flatten()
                .filter_map(serde_json::Value::as_str)
                .find(|text| !text.trim().is_empty())
        });
        let reason = reason.map_or_else(|| err.to_string(), str::to_owned);
        Self {
            text: format!("Could not change the servers: {reason}"),
            reason,
            servers,
            details: raw.and_then(|raw| serde_json::to_string_pretty(raw).ok()),
        }
    }
}

/// Whether another client's servers can be told from the inventory now.
enum InventoryGate {
    /// Read, or nothing to read (the agent has no inventory to ask).
    Ready,
    /// A read is running: its answer decides.
    Loading,
    /// The last read failed: who else attached servers is unknown.
    Failed(String),
}

#[derive(Default)]
enum Phase {
    #[default]
    Applied,
    /// The `session/resume` is on its way.
    Sending { sent: Vec<String> },
    /// The answer came (or the connection was lost): the inventory decides
    /// what is attached.
    Reconciling {
        sent: Vec<String>,
        before: Vec<String>,
        /// An inventory read is running.
        reading: bool,
        /// The agent refused the change: what was attached before stands
        /// when the inventory cannot be read.
        refused: bool,
        /// Reads that failed so far, for the delay before the next one.
        failed_reads: u32,
    },
}

/// Where a session's change is in the machine (read by the tests).
#[cfg(test)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum McpPhase {
    Applied,
    /// A change waits for the turn to end.
    Pending,
    Sending,
    Reconciling,
}

/// What a chip says about one server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ChipState {
    /// Selected during a turn: applies after it.
    Pending,
    Connecting,
    Connected {
        tools: usize,
    },
    /// Connected, but the agent's tool settings leave every tool of it out
    /// (D14: a deny list, `strict_tools`, or a policy that excludes it).
    LeftOut,
    /// The agent left it out; `error` is its reason. Retry sends the list
    /// again.
    Skipped {
        kind: SkippedKind,
        error: Option<String>,
    },
    Disconnected,
    /// Attached, but its stored secrets cannot be read: it is not sent.
    SecretsUnavailable(SecretError),
    /// Attached, but its saved definition was deleted.
    Missing,
    /// Another client attached it. Read-only.
    Elsewhere,
    /// The agent's state is not known (the inventory could not be read).
    Unconfirmed,
}

/// One chip of the composer's MCP row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct McpChip {
    /// The saved server; `None` for one another client attached.
    pub(crate) id: Option<String>,
    pub(crate) name: String,
    pub(crate) state: ChipState,
}

impl McpChip {
    /// The user can detach it (in the "MCP servers" dialog).
    pub(crate) fn removable(&self) -> bool {
        self.id.is_some()
    }

    /// Sending the session's list again can change its state.
    pub(crate) fn retryable(&self) -> bool {
        matches!(
            self.state,
            ChipState::Skipped { .. } | ChipState::Disconnected | ChipState::SecretsUnavailable(_)
        )
    }
}

/// Whether, and why not, a session's servers can be changed now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum McpAvailability {
    /// The agent cannot replace servers, or this is the browser: no MCP
    /// items at all.
    Hidden,
    /// Shown, but not now; the text says why.
    Disabled(&'static str),
    Enabled,
}

pub(crate) const REASON_READ_ONLY: &str = "This session cannot be changed";
pub(crate) const REASON_REMOTE: &str = "Servers cannot be attached to remote sessions";
pub(crate) const REASON_DISCONNECTED: &str = "The agent is not connected";

/// The longest wait before reading the inventory of an unsettled change again.
const RECONCILE_RETRY_MAX: Duration = Duration::from_secs(30);

/// Failed inventory reads after an accepted change before it is settled on
/// what was sent (1 + 2 + 4 + 8 seconds of waiting between them).
const RECONCILE_READS_MAX: u32 = 5;

impl AgentsStore {
    // ---- reading -------------------------------------------------------------

    /// Where `key`'s change is.
    #[cfg(test)]
    pub(crate) fn mcp_phase(&self, key: &SessionKey) -> McpPhase {
        match self.mcp_live.flows.get(key) {
            None => McpPhase::Applied,
            Some(flow) => match flow.phase {
                Phase::Sending { .. } => McpPhase::Sending,
                Phase::Reconciling { .. } => McpPhase::Reconciling,
                Phase::Applied if flow.pending.is_some() => McpPhase::Pending,
                Phase::Applied => McpPhase::Applied,
            },
        }
    }

    /// What the user asked `key`'s session to have attached: the waiting
    /// selection, else the one in flight, else the applied one.
    pub(crate) fn mcp_selection(&self, key: &SessionKey) -> Vec<String> {
        let flow = self.mcp_live.flows.get(key);
        if let Some(pending) = flow.and_then(|f| f.pending.as_ref()) {
            return pending.clone();
        }
        match flow.map(|f| &f.phase) {
            Some(Phase::Sending { sent } | Phase::Reconciling { sent, .. }) => sent.clone(),
            _ => self.mcp.attached(key).to_vec(),
        }
    }

    /// Why the last change of `key` failed, if it did.
    pub(crate) fn mcp_error(&self, key: &SessionKey) -> Option<&McpError> {
        self.mcp_live.flows.get(key)?.error.as_ref()
    }

    /// The servers of another client the waiting change of `key` would
    /// remove, when it is held for the user to agree.
    pub(crate) fn mcp_held(&self, key: &SessionKey) -> Option<&[String]> {
        self.mcp_live.flows.get(key)?.held.as_deref()
    }

    /// What the held change of `key` would do.
    pub(crate) fn mcp_held_change(&self, key: &SessionKey) -> Option<McpChange> {
        let elsewhere = self.mcp_held(key)?.to_vec();
        let (applied, selection) = (self.mcp.attached(key), self.mcp_selection(key));
        let names = |ids: &[String], other: &[String], in_both: bool| -> Vec<String> {
            ids.iter()
                .filter(|id| other.contains(id) == in_both)
                .map(|id| self.mcp_label(key.agent.as_str(), id))
                .collect()
        };
        let mut kept = names(applied, &selection, true);
        // The agent keeps what the session's profile provides.
        for name in self.mcp_profile_servers(key) {
            if !kept.contains(&name) {
                kept.push(name);
            }
        }
        Some(McpChange {
            elsewhere,
            removed: names(applied, &selection, false),
            added: names(&selection, applied, false),
            kept,
        })
    }

    /// The name of server `id`. A connector keeps it when the agent stops
    /// listing it; a deleted saved server has none.
    fn mcp_label(&self, agent: &str, id: &str) -> String {
        self.mcp_name(agent, id)
            .or_else(|| super::mcp_servers::connector_name(id).map(str::to_owned))
            .unwrap_or_else(|| "Deleted server".into())
    }

    /// The selection that makes the change of `key` that failed once more;
    /// `None` when that is not possible, because a server it added is gone.
    pub(crate) fn mcp_failed_change(&self, key: &SessionKey) -> Option<Vec<String>> {
        let mut selection = self.mcp_selection(key);
        for server in &self.mcp_error(key)?.servers {
            selection.retain(|id| *id != server.id);
            if server.added {
                self.mcp_name(key.agent.as_str(), &server.id)?;
                selection.push(server.id.clone());
            }
        }
        Some(selection)
    }

    /// The user agreed to remove the servers the held change of `key`
    /// names: it goes out.
    pub(crate) fn confirm_held_mcp(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        let Some(flow) = self.mcp_live.flows.get_mut(key) else {
            return;
        };
        let Some(names) = flow.held.take() else {
            return;
        };
        flow.approved.extend(names);
        cx.notify();
        self.pump_mcp(key, cx);
    }

    /// The user keeps the other client's servers: the held change is dropped.
    pub(crate) fn drop_held_mcp(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        let Some(flow) = self.mcp_live.flows.get_mut(key) else {
            return;
        };
        if flow.held.take().is_some() {
            flow.pending = None;
            flow.force = false;
            flow.approved.clear();
            self.drop_idle_flow(key);
            cx.notify();
        }
    }

    /// The servers of another client sending `key`'s selection now would
    /// remove without the user's agreement; `None` when there are none.
    fn unapproved_removals(&self, key: &SessionKey) -> Option<Vec<String>> {
        let approved = self
            .mcp_live
            .flows
            .get(key)
            .map(|flow| flow.approved.as_slice())
            .unwrap_or_default();
        let names: Vec<String> = self
            .mcp_elsewhere(key)
            .into_iter()
            .filter(|name| !approved.contains(name))
            .collect();
        (!names.is_empty()).then_some(names)
    }

    /// Hide the error of the last change.
    pub(crate) fn dismiss_mcp_error(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        if let Some(flow) = self.mcp_live.flows.get_mut(key) {
            flow.error = None;
            cx.notify();
        }
    }

    /// Names of servers another client attached to `key`'s session: client
    /// rows of the inventory that match no server of the selection.
    pub(crate) fn mcp_elsewhere(&self, key: &SessionKey) -> Vec<String> {
        let Some(inventory) = self.tools(key).inventory() else {
            return Vec::new();
        };
        let ours: Vec<String> = self
            .mcp_selection(key)
            .iter()
            .chain(self.mcp.attached(key))
            .filter_map(|id| {
                // A connector the agent stopped listing is still this app's.
                self.mcp_name(key.agent.as_str(), id)
                    .or_else(|| super::mcp_servers::connector_name(id).map(str::to_owned))
            })
            .collect();
        inventory
            .client_servers()
            .filter(|s| !ours.contains(&s.name))
            .map(|s| s.name.clone())
            .collect()
    }

    /// The chips of `key`'s composer: the selected servers with their
    /// state, then the ones another client attached.
    pub(crate) fn mcp_chips(&self, key: &SessionKey) -> Vec<McpChip> {
        let flow = self.mcp_live.flows.get(key);
        let waiting = flow.is_some_and(|f| f.pending.is_some());
        let in_flight = matches!(
            flow.map(|f| &f.phase),
            Some(Phase::Sending { .. } | Phase::Reconciling { .. })
        );
        // The applied list does not change until the inventory settles the
        // change, so it is also what was attached before the resume.
        let applied = self.mcp.attached(key);
        let left_out = self.mcp_left_out(key);
        let state = self.tools(key);
        let inventory = state.inventory();
        let skipped = self.skipped_mcp(key);

        let mut chips = Vec::new();
        for id in self.mcp_selection(key) {
            let Some(name) = self.mcp_name(key.agent.as_str(), &id) else {
                let name = self.mcp_label(key.agent.as_str(), &id);
                chips.push(McpChip {
                    id: Some(id),
                    name,
                    state: ChipState::Missing,
                });
                continue;
            };
            let row = inventory.and_then(|i| i.server(&name));
            let from_agent = || match row {
                Some(row) => match row.status {
                    Status::Connected if inventory.is_some_and(|i| i.hides_all(&name)) => {
                        ChipState::LeftOut
                    }
                    Status::Connected => ChipState::Connected {
                        tools: row.tool_count,
                    },
                    Status::Skipped => ChipState::Skipped {
                        kind: row.skip_kind.unwrap_or_default(),
                        error: row.error.clone(),
                    },
                    Status::Disconnected => ChipState::Disconnected,
                },
                None => match skipped.iter().find(|s| s.server == name) {
                    Some(s) => ChipState::Skipped {
                        kind: s.kind,
                        error: s.error.clone(),
                    },
                    None if state.is_loading()
                        || inventory.is_none() && state.error().is_none() =>
                    {
                        ChipState::Connecting
                    }
                    None => ChipState::Unconfirmed,
                },
            };
            let chip_state =
                if let Some((_, err)) = left_out.unavailable.iter().find(|(u, _)| *u == id) {
                    ChipState::SecretsUnavailable(err.clone())
                } else if in_flight {
                    // The resume is on its way or just answered: only what was
                    // connected before and stays so keeps its state.
                    let was_up =
                        applied.contains(&id) && row.is_some_and(|r| r.status == Status::Connected);
                    if was_up {
                        from_agent()
                    } else {
                        ChipState::Connecting
                    }
                } else if waiting && !applied.contains(&id) {
                    ChipState::Pending
                } else {
                    from_agent()
                };
            chips.push(McpChip {
                id: Some(id),
                name,
                state: chip_state,
            });
        }
        for name in self.mcp_elsewhere(key) {
            chips.push(McpChip {
                id: None,
                name,
                state: ChipState::Elsewhere,
            });
        }
        chips
    }

    /// Whether `key`'s servers can be changed now, from its agent, its
    /// session and its connection.
    pub(crate) fn mcp_availability(&self, key: &SessionKey, cx: &App) -> McpAvailability {
        if cfg!(target_family = "wasm") {
            return McpAvailability::Hidden;
        }
        let Some(rt) = self.runtime.get(key.agent.as_str()) else {
            return McpAvailability::Hidden;
        };
        if !rt.can_replace_session_mcp() {
            return McpAvailability::Hidden;
        }
        let remote = self
            .session_summary(key.agent.as_str(), key.session.as_str())
            .is_some_and(|s| s.remote.is_some());
        let read_only = self
            .with_session(key, cx, |view| view.access.is_some())
            .unwrap_or(false);
        if remote {
            McpAvailability::Disabled(REASON_REMOTE)
        } else if read_only {
            McpAvailability::Disabled(REASON_READ_ONLY)
        } else if !rt.is_connected() {
            McpAvailability::Disabled(REASON_DISCONNECTED)
        } else {
            McpAvailability::Enabled
        }
    }

    /// The same for the start page's composer, which has no session yet.
    pub(crate) fn launch_mcp_availability(&self, agent: &str) -> McpAvailability {
        if cfg!(target_family = "wasm") {
            return McpAvailability::Hidden;
        }
        match self.runtime.get(agent) {
            Some(rt) if rt.can_replace_session_mcp() && rt.is_connected() => {
                McpAvailability::Enabled
            }
            Some(rt) if rt.can_replace_session_mcp() => {
                McpAvailability::Disabled(REASON_DISCONNECTED)
            }
            _ => McpAvailability::Hidden,
        }
    }

    // ---- changing ------------------------------------------------------------

    /// Ask for `selection` (saved server ids) to be attached to the open
    /// session `key`. It is sent at once when the session is idle, else it
    /// waits as the pending selection (the latest one wins). `resend` sends
    /// it even when it equals the applied list.
    pub(crate) fn set_session_mcp(
        &mut self,
        key: &SessionKey,
        selection: Vec<String>,
        resend: bool,
        cx: &mut Context<Self>,
    ) {
        let flow = self.mcp_live.flows.entry(key.clone()).or_default();
        // An agreement is for the selection it was given for.
        if flow.pending.as_ref() != Some(&selection) {
            flow.approved.clear();
        }
        flow.held = None;
        flow.rechecked = false;
        flow.pending = Some(selection);
        flow.force |= resend;
        cx.notify();
        self.pump_mcp(key, cx);
    }

    /// [`Self::set_session_mcp`] for a change the user just made: when it
    /// would remove another client's servers it is held at once, also while
    /// a turn runs, so the user is asked where they made it. Whether it is
    /// held.
    pub(crate) fn request_session_mcp(
        &mut self,
        key: &SessionKey,
        selection: Vec<String>,
        resend: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        self.set_session_mcp(key, selection, resend, cx);
        let waits = self.mcp_live.flows.get(key).is_some_and(|flow| {
            // Behind a change on its way, only that one's end tells what is left.
            matches!(flow.phase, Phase::Applied)
                && flow
                    .pending
                    .as_ref()
                    .is_some_and(|new| flow.force || new != self.mcp.attached(key))
        });
        if waits && self.mcp_held(key).is_none() && self.hold_if_unapproved(key) {
            cx.notify();
        }
        self.mcp_held(key).is_some()
    }

    /// Check or uncheck saved server `id` for `key`'s session: the plain
    /// change the store tests drive. The app's own changes go through
    /// [`Self::request_session_mcp`].
    #[cfg(test)]
    pub(crate) fn toggle_session_mcp(
        &mut self,
        key: &SessionKey,
        id: &str,
        cx: &mut Context<Self>,
    ) {
        let selection = self.mcp_selection_toggled(key, id);
        self.set_session_mcp(key, selection, false, cx);
    }

    /// `key`'s selection with saved server `id` checked or unchecked.
    pub(crate) fn mcp_selection_toggled(&self, key: &SessionKey, id: &str) -> Vec<String> {
        let mut selection = self.mcp_selection(key);
        match selection.iter().position(|s| s == id) {
            Some(at) => {
                selection.remove(at);
            }
            None => selection.push(id.to_owned()),
        }
        selection
    }

    /// A chip's retry: the session's list again, unchanged (see above).
    #[cfg(test)]
    pub(crate) fn retry_session_mcp(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        let selection = self.mcp_selection(key);
        self.set_session_mcp(key, selection, true, cx);
    }

    /// A saved server's settings changed: every open session that has it
    /// selected sends its list again with the new settings. A session with
    /// servers another client attached is left alone: sending would remove
    /// them, so the editor asks first ([`Self::edit_needs_confirmation`],
    /// `ui::mcp_servers`).
    pub(super) fn resend_after_edit(&mut self, id: &str, cx: &mut Context<Self>) {
        for key in self.open_sessions_selecting(id) {
            if !self.mcp_elsewhere(&key).is_empty() {
                continue;
            }
            let selection = self.mcp_selection(&key);
            self.set_session_mcp(&key, selection, true, cx);
        }
    }

    /// The open sessions that select saved server `id` and whose resend
    /// after an edit of it waits for the user: another client attached
    /// servers that the resend would remove.
    pub(crate) fn edit_needs_confirmation(&self, id: &str) -> Vec<SessionKey> {
        self.open_sessions_selecting(id)
            .into_iter()
            .filter(|key| !self.mcp_elsewhere(key).is_empty())
            .collect()
    }

    fn open_sessions_selecting(&self, id: &str) -> Vec<SessionKey> {
        self.open_sessions
            .live_keys()
            .into_iter()
            .filter(|key| self.mcp_selection(key).iter().any(|s| s == id))
            .collect()
    }

    /// Whether a resume for `key` can be sent: the session is open and
    /// writable, its agent is connected and replaces servers.
    fn can_send_mcp(&self, key: &SessionKey, cx: &App) -> bool {
        self.mcp_availability(key, cx) == McpAvailability::Enabled
            && self
                .runtime
                .get(key.agent.as_str())
                .is_some_and(|rt| rt.connection.rpc.is_some())
    }

    /// Move the machine on: send the waiting selection when the session is
    /// idle and the change is not a no-op.
    pub(super) fn pump_mcp(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        let Some(flow) = self.mcp_live.flows.get(key) else {
            return;
        };
        let Some(selection) = flow.pending.clone() else {
            return;
        };
        if !matches!(flow.phase, Phase::Applied) || flow.held.is_some() {
            // One resume per session: the next one waits for this one. A
            // held one waits for the user.
            return;
        }
        let force = flow.force;
        let Some(running) = self.with_session(key, cx, |view| view.running()) else {
            // The session is closed: nothing to send it.
            self.mcp_live.flows.remove(key);
            return;
        };
        if running || !self.can_send_mcp(key, cx) {
            return;
        }
        if !force && selection == self.mcp.attached(key) {
            // Changed and changed back during the turn: nothing to send.
            if let Some(flow) = self.mcp_live.flows.get_mut(key) {
                flow.pending = None;
                flow.force = false;
            }
            self.drop_idle_flow(key);
            cx.notify();
            return;
        }
        // A resume replaces what other clients attached: it waits until the
        // inventory says which servers those are.
        match self.inventory_gate(key) {
            InventoryGate::Ready => {}
            InventoryGate::Loading => return,
            InventoryGate::Failed(error) => {
                let Some(flow) = self.mcp_live.flows.get_mut(key) else {
                    return;
                };
                if flow.rechecked {
                    let text = format!("Could not check which servers other apps added: {error}");
                    flow.error = Some(McpError {
                        reason: text.clone(),
                        text,
                        servers: Vec::new(),
                        details: None,
                    });
                } else {
                    flow.rechecked = true;
                    // Its answer pumps again.
                    self.request_tools(key, cx).detach();
                }
                cx.notify();
                return;
            }
        }
        if self.hold_if_unapproved(key) {
            cx.notify();
            return;
        }
        self.send_mcp(key, selection, force, cx);
    }

    /// Whether `key`'s inventory can be relied on to tell another client's
    /// servers from this app's. An agent whose tools cannot be read gives
    /// nothing to wait for.
    fn inventory_gate(&self, key: &SessionKey) -> InventoryGate {
        if !self.can_read_tools(key) {
            return InventoryGate::Ready;
        }
        match self.tools(key) {
            ToolsState::Loading { .. } => InventoryGate::Loading,
            ToolsState::Failed {
                error,
                unsupported: false,
            } => InventoryGate::Failed(error.clone()),
            _ => InventoryGate::Ready,
        }
    }

    /// Hold `key`'s waiting change when it would remove servers of another
    /// client the user did not agree to remove. Whether it held.
    fn hold_if_unapproved(&mut self, key: &SessionKey) -> bool {
        let Some(names) = self.unapproved_removals(key) else {
            return false;
        };
        if let Some(flow) = self.mcp_live.flows.get_mut(key) {
            flow.held = Some(names);
        }
        true
    }

    /// Forget a flow that has nothing left to do: applied, nothing waiting
    /// and no error to show.
    fn drop_idle_flow(&mut self, key: &SessionKey) {
        let idle = self.mcp_live.flows.get(key).is_some_and(|flow| {
            flow.error.is_none() && flow.pending.is_none() && matches!(flow.phase, Phase::Applied)
        });
        if idle {
            self.mcp_live.flows.remove(key);
        }
    }

    /// Start the `session/resume` that carries `selection`.
    fn send_mcp(
        &mut self,
        key: &SessionKey,
        selection: Vec<String>,
        force: bool,
        cx: &mut Context<Self>,
    ) {
        let Some(rpc) = self
            .runtime
            .get(key.agent.as_str())
            .and_then(|rt| rt.connection.rpc.clone())
        else {
            return;
        };
        let Some(cwd) = self.with_session(key, cx, |view| view.cwd.clone()) else {
            return;
        };
        if let Some(flow) = self.mcp_live.flows.get_mut(key) {
            flow.pending = None;
            flow.force = false;
            flow.error = None;
            flow.phase = Phase::Sending {
                sent: selection.clone(),
            };
        }
        cx.notify();

        let saved = self.mcp.saved().to_vec();
        let connectors = self.mcp_connectors(key.agent.as_str());
        let secrets = self.mcp.secrets().clone();
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let sent = selection.clone();
            let built = background(cx.background_executor(), async move {
                build_servers(&sent, &saved, &connectors, &secrets)
            })
            .await;
            // The build took a while: the session may be running now, or
            // another client may have attached servers meanwhile.
            let go = this
                .update(cx, |store, cx| {
                    store.still_sendable(&key, &selection, force, cx)
                })
                .unwrap_or(false);
            if !go {
                return;
            }
            let built = match built {
                Ok(built) => built,
                Err(why) => {
                    let _ = this.update(cx, |store, cx| {
                        store.fail_unsent(&key, &selection, why, cx);
                    });
                    return;
                }
            };
            let params = resume_params(key.session.as_str(), &cwd, built.servers);
            let result = rpc.request_detailed("session/resume", params).await;
            let _ = this.update(cx, |store, cx| {
                store.mcp.set_unavailable(&key, built.unavailable);
                store.finish_send(&key, selection, result, cx);
            });
        })
        .detach();
    }

    /// Right before the request: whether the resume carrying `selection`
    /// can still go out. When the session is running now, the inventory is
    /// being read or its read failed (see [`Self::inventory_gate`]), or the change
    /// would remove servers another client attached that the user did not
    /// agree to remove, it goes back to waiting, unless a newer selection
    /// already waits (that one goes next instead).
    fn still_sendable(
        &mut self,
        key: &SessionKey,
        selection: &[String],
        force: bool,
        cx: &mut Context<Self>,
    ) -> bool {
        let Some(flow) = self.mcp_live.flows.get(key) else {
            return false;
        };
        if !matches!(&flow.phase, Phase::Sending { sent } if sent == selection) {
            return false;
        }
        let newer = flow.pending.is_some();
        let Some(running) = self.with_session(key, cx, |view| view.running()) else {
            // The session is closed: nothing to send it.
            self.mcp_live.flows.remove(key);
            cx.notify();
            return false;
        };
        // With nothing newer waiting, the selection is `selection`, so the
        // servers it removes are measured against it.
        let ready = matches!(self.inventory_gate(key), InventoryGate::Ready);
        if !newer && !running && ready && self.unapproved_removals(key).is_none() {
            return true;
        }
        let Some(flow) = self.mcp_live.flows.get_mut(key) else {
            return false;
        };
        flow.phase = Phase::Applied;
        if !newer {
            flow.pending = Some(selection.to_vec());
            flow.force |= force;
            // Not on an inventory that is being read again: `pump_mcp`
            // checks it when the read answers.
            if !running && ready {
                self.hold_if_unapproved(key);
            }
        }
        cx.notify();
        // The newer selection goes instead; a running session sends it when
        // its turn ends.
        self.pump_mcp(key, cx);
        false
    }

    /// The resume that carries `selection` could not be built. Nothing was
    /// sent, so there is nothing to reconcile: what was attached stays.
    fn fail_unsent(
        &mut self,
        key: &SessionKey,
        selection: &[String],
        reason: String,
        cx: &mut Context<Self>,
    ) {
        let servers = self.changed_servers(key, selection);
        if let Some(flow) = self.mcp_live.flows.get_mut(key) {
            flow.error = Some(McpError {
                text: format!("Could not change the servers: {reason}"),
                reason,
                servers,
                details: None,
            });
            flow.approved.clear();
            flow.phase = Phase::Applied;
        }
        cx.notify();
    }

    /// What `selection` adds to and removes from the attached servers.
    fn changed_servers(&self, key: &SessionKey, selection: &[String]) -> Vec<FailedServer> {
        let attached = self.mcp.attached(key);
        let changed = |ids: &[String], other: &[String], added: bool| -> Vec<FailedServer> {
            ids.iter()
                .filter(|id| !other.contains(id))
                .map(|id| FailedServer {
                    id: id.clone(),
                    name: self.mcp_label(key.agent.as_str(), id),
                    added,
                })
                .collect()
        };
        let mut servers = changed(selection, attached, true);
        servers.extend(changed(attached, selection, false));
        servers
    }

    /// The resume was answered, with a result or an error, or the connection
    /// ended: the agent's inventory says what happened.
    fn finish_send(
        &mut self,
        key: &SessionKey,
        sent: Vec<String>,
        result: Result<serde_json::Value, crate::rpc::RpcError>,
        cx: &mut Context<Self>,
    ) {
        let before = self.mcp.attached(key).to_vec();
        let servers = self.changed_servers(key, &sent);
        let Some(flow) = self.mcp_live.flows.get_mut(key) else {
            return;
        };
        let mut refused = false;
        match &result {
            Ok(response) => {
                if let Some(rt) = self.runtime.get_mut(key.agent.as_str()) {
                    let skipped = mcp_notice::from_response(response);
                    mcp_notice::record(rt, key.session.as_str(), skipped, false);
                }
            }
            // The agent said no, and why.
            Err(err) if err.raw().is_some() => {
                refused = true;
                flow.error = Some(McpError::refused(err, servers));
            }
            // The connection ended: whether the change applied is not known.
            Err(_) => {}
        }
        flow.approved.clear();
        flow.phase = Phase::Reconciling {
            sent,
            before,
            reading: false,
            refused,
            failed_reads: 0,
        };
        cx.notify();
        self.reconcile_mcp(key, cx);
    }

    /// Read the inventory that settles a change.
    fn reconcile_mcp(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        match self.mcp_live.flows.get_mut(key).map(|f| &mut f.phase) {
            Some(Phase::Reconciling { reading, .. }) if !*reading => *reading = true,
            _ => return,
        }
        let read = self.request_tools(key, cx);
        let seq = self.mcp_live.tools.seq(key);
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let outcome = read.await;
            let _ = this.update(cx, |store, cx| {
                if store.mcp_live.tools.seq(&key) != seq {
                    // A newer read started meanwhile: this answer may be
                    // older than what the agent reports now. Read again, so
                    // the change is settled by the newest inventory.
                    store.stop_reconcile_read(&key);
                    store.reconcile_mcp(&key, cx);
                    return;
                }
                store.finish_reconcile(&key, outcome, cx)
            });
        })
        .detach();
    }

    /// The inventory read of `key`'s change ended without settling it.
    fn stop_reconcile_read(&mut self, key: &SessionKey) {
        if let Some(Phase::Reconciling { reading, .. }) =
            self.mcp_live.flows.get_mut(key).map(|f| &mut f.phase)
        {
            *reading = false;
        }
    }

    /// Read `key`'s inventory again after a failed read, later each time
    /// (1 s, 2 s, 4 s, … up to 30 s), while the change is unsettled and
    /// fewer than `RECONCILE_READS_MAX` reads failed.
    /// The read that just failed was the last one `key`'s change may make
    /// (`RECONCILE_READS_MAX`, counting it).
    fn reconcile_reads_exhausted(&self, key: &SessionKey) -> bool {
        matches!(
            self.mcp_live.flows.get(key).map(|f| &f.phase),
            Some(Phase::Reconciling { failed_reads, .. })
                if failed_reads + 1 >= RECONCILE_READS_MAX
        )
    }

    fn retry_reconcile_later(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        let Some(Phase::Reconciling { failed_reads, .. }) =
            self.mcp_live.flows.get_mut(key).map(|f| &mut f.phase)
        else {
            return;
        };
        *failed_reads = failed_reads.saturating_add(1);
        let delay =
            Duration::from_secs(1u64 << (*failed_reads - 1).min(5)).min(RECONCILE_RETRY_MAX);
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(delay).await;
            let _ = this.update(cx, |store, cx| store.reconcile_mcp(&key, cx));
        })
        .detach();
    }

    fn finish_reconcile(
        &mut self,
        key: &SessionKey,
        outcome: Result<std::sync::Arc<super::mcp_tools::ToolInventory>, ToolsError>,
        cx: &mut Context<Self>,
    ) {
        let connected = self
            .runtime
            .get(key.agent.as_str())
            .is_some_and(|rt| rt.is_connected());
        let Some(Phase::Reconciling {
            sent,
            before,
            refused,
            ..
        }) = self.mcp_live.flows.get(key).map(|f| &f.phase)
        else {
            return;
        };
        let (sent, before, refused) = (sent.clone(), before.clone(), *refused);
        let stop_reading = |store: &mut Self| store.stop_reconcile_read(key);
        let applied = match outcome {
            Ok(inventory) => {
                let name_of = |id: &String| self.mcp_name(key.agent.as_str(), id);
                let unbuildable = |id: &String| {
                    name_of(id).is_none()
                        || self
                            .mcp
                            .unavailable_ids(key)
                            .iter()
                            .any(|unavailable| unavailable == id)
                };
                let reported = |id: &String| {
                    name_of(id)
                        .is_some_and(|name| inventory.client_servers().any(|row| row.name == name))
                };
                // What the agent reports, in the order of the selection. A
                // server the app could not send stays attached, as the
                // selection says; one the agent does not report is not.
                let mut kept: Vec<String> = sent
                    .iter()
                    .filter(|id| reported(id) || unbuildable(id))
                    .cloned()
                    .collect();
                kept.extend(
                    before
                        .iter()
                        .filter(|id| !sent.contains(id) && reported(id) && !unbuildable(id))
                        .cloned(),
                );
                kept
            }
            // Gone, and nothing to ask: wait for the connection to return.
            Err(ToolsError::Disconnected) => {
                stop_reading(self);
                cx.notify();
                return;
            }
            Err(ToolsError::Unavailable) if !connected => {
                stop_reading(self);
                cx.notify();
                return;
            }
            // The agent refused the change and cannot say what it has: the
            // selection from before the change.
            Err(_) if refused => before,
            // The agent took the change but has no inventory to read (it
            // does not list the method, or does not know it): it has what
            // was sent. Asking again cannot help.
            Err(ToolsError::Unavailable | ToolsError::Unsupported(_)) => sent,
            // The agent took the change but its inventory could not be read
            // so many times: settle on what was sent; the chips show the
            // failed read's state as unknown.
            Err(ToolsError::Agent(_)) if self.reconcile_reads_exhausted(key) => sent,
            // The agent took the change but its inventory could not be
            // read: unsettled, read again later.
            Err(ToolsError::Agent(_)) => {
                stop_reading(self);
                self.retry_reconcile_later(key, cx);
                cx.notify();
                return;
            }
        };
        self.mcp.set_attached(key, applied);
        self.save();
        self.sync_mcp_snapshots(cx);
        if let Some(flow) = self.mcp_live.flows.get_mut(key) {
            flow.phase = Phase::Applied;
        }
        // A selection made meanwhile goes next.
        self.pump_mcp(key, cx);
        self.drop_idle_flow(key);
        cx.notify();
    }

    // ---- after a load and after a reconnect ------------------------------------

    /// `session/load` of `key` answered. A session with attached servers
    /// sends them again through `session/resume`, held until it is idle, so
    /// a session that was already running on the agent uses them. Without
    /// attached servers nothing is sent: the inventory is read, and servers
    /// another client attached show as read-only chips.
    pub(super) fn after_load_mcp(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        if self.mcp_flow_busy(key) {
            // A change is on its way; it reads the inventory itself.
            self.continue_mcp(key, cx);
            return;
        }
        let attached = self.mcp.attached(key).to_vec();
        // The resend replaces every client-supplied server: the inventory is
        // read first, and `pump_mcp` holds the resend until it says who else
        // attached some, so removing theirs waits for the user.
        if self.can_read_tools(key) {
            self.request_tools(key, cx).detach();
        }
        if !attached.is_empty() && self.can_send_mcp(key, cx) {
            self.set_session_mcp(key, attached, true, cx);
        }
    }

    /// A change of `key` is waiting or on its way.
    fn mcp_flow_busy(&self, key: &SessionKey) -> bool {
        self.mcp_live
            .flows
            .get(key)
            .is_some_and(|f| !matches!(f.phase, Phase::Applied) || f.pending.is_some())
    }

    /// The agent's connection is back: settle what the loss left open.
    pub(super) fn continue_mcp_agent(&mut self, agent: &str, cx: &mut Context<Self>) {
        let keys: Vec<SessionKey> = self
            .mcp_live
            .flows
            .keys()
            .filter(|k| k.agent.as_str() == agent)
            .cloned()
            .collect();
        for key in keys {
            self.continue_mcp(&key, cx);
        }
    }

    fn continue_mcp(&mut self, key: &SessionKey, cx: &mut Context<Self>) {
        self.reconcile_mcp(key, cx);
        self.pump_mcp(key, cx);
    }
}
