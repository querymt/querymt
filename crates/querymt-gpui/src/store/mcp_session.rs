//! Attaching MCP servers to open sessions (`attach-session-mcp-servers`,
//! design D10, tasks 6.4 and 6.5): the pending / sending / reconciling state
//! machine, the chips drawn from it, and the follow-up after `session/load`.
//!
//! ```text
//! Applied --selection changed, idle--> Sending
//! Applied --selection changed, turn--> Pending (waits for idle)
//! Sending --answer (ok or error) or connection lost--> Reconciling
//! Reconciling --inventory read--> Applied (attached = what the agent reports)
//! Reconciling --inventory failed--> Applied (the selection from before)
//! ```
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

use gpui_kit::*;

use super::AgentsStore;
use super::mcp_notice::{self, SkippedKind};
use super::mcp_secrets::SecretError;
use super::mcp_servers::{build_servers, resume_params};
use super::mcp_tools::{Inventories, Status, ToolsError};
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
    /// The agent's error for the last change, shown in the composer.
    error: Option<String>,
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
    /// The user can detach it from here.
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

    /// The agent's error for the last change of `key`, if it gave one.
    pub(crate) fn mcp_error(&self, key: &SessionKey) -> Option<&str> {
        self.mcp_live.flows.get(key)?.error.as_deref()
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
                // A connector keeps its name; a deleted saved server has none.
                let name = super::mcp_servers::connector_name(&id)
                    .map_or_else(|| "Deleted server".into(), str::to_owned);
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
        flow.pending = Some(selection);
        flow.force |= resend;
        cx.notify();
        self.pump_mcp(key, cx);
    }

    /// Check or uncheck saved server `id` for `key`'s session. The menu and
    /// the chips go through `ui::mcp_servers::request_selection`, which asks
    /// first when the change removes another client's servers; this is the
    /// plain change the store tests drive.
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
            .hub
            .iter()
            .filter(|(_, session)| session.upgrade().is_some())
            .map(|(key, _)| key.clone())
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
                .is_some_and(|rt| rt.rpc.is_some())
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
        if !matches!(flow.phase, Phase::Applied) {
            // One resume per session: the next one waits for this one.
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
        self.send_mcp(key, selection, cx);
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
    fn send_mcp(&mut self, key: &SessionKey, selection: Vec<String>, cx: &mut Context<Self>) {
        let Some(rpc) = self
            .runtime
            .get(key.agent.as_str())
            .and_then(|rt| rt.rpc.clone())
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
            let built = cx
                .background_spawn(
                    async move { build_servers(&sent, &saved, &connectors, &secrets) },
                )
                .await;
            let params = resume_params(key.session.as_str(), &cwd, built.servers);
            let result = rpc.request_detailed("session/resume", params).await;
            let _ = this.update(cx, |store, cx| {
                store.mcp.set_unavailable(&key, built.unavailable);
                store.finish_send(&key, selection, result, cx);
            });
        })
        .detach();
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
        let Some(flow) = self.mcp_live.flows.get_mut(key) else {
            return;
        };
        match &result {
            Ok(response) => {
                if let Some(rt) = self.runtime.get_mut(key.agent.as_str()) {
                    let skipped = mcp_notice::from_response(response);
                    mcp_notice::record(rt, key.session.as_str(), skipped, false);
                }
            }
            // The agent said no, and why.
            Err(err) if err.raw().is_some() => {
                flow.error = Some(format!("Could not change the servers: {err}"));
            }
            // The connection ended: whether the change applied is not known.
            Err(_) => {}
        }
        let before = self.mcp.attached(key).to_vec();
        flow.phase = Phase::Reconciling {
            sent,
            before,
            reading: false,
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
        let key = key.clone();
        cx.spawn(async move |this, cx| {
            let outcome = read.await;
            let _ = this.update(cx, |store, cx| store.finish_reconcile(&key, outcome, cx));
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
        let Some(Phase::Reconciling { sent, before, .. }) =
            self.mcp_live.flows.get(key).map(|f| &f.phase)
        else {
            return;
        };
        let (sent, before) = (sent.clone(), before.clone());
        let stop_reading = |store: &mut Self| {
            if let Some(Phase::Reconciling { reading, .. }) =
                store.mcp_live.flows.get_mut(key).map(|f| &mut f.phase)
            {
                *reading = false;
            }
        };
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
            // The agent cannot say: the selection from before the change.
            Err(_) => before,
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
        let busy = self
            .mcp_live
            .flows
            .get(key)
            .is_some_and(|f| !matches!(f.phase, Phase::Applied) || f.pending.is_some());
        if busy {
            // A change is on its way; it reads the inventory itself.
            self.continue_mcp(key, cx);
            return;
        }
        let attached = self.mcp.attached(key).to_vec();
        if !attached.is_empty() && self.can_send_mcp(key, cx) {
            self.set_session_mcp(key, attached, true, cx);
        } else if self.can_read_tools(key) {
            self.request_tools(key, cx).detach();
        }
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
