//! Joining a mesh from an invite link (OpenSpec change
//! `redesign-gpui-mesh-page`, design D1-D4).
//!
//! One flow for every entry point (the Mesh page, the palette, a `qmt://`
//! link): the store owns it, so it survives the agent restart a join from
//! "mesh off" goes through, and the Join dialog is only a projection of it.
//!
//! ```text
//! Editing -> Connecting -> Joined | Failed
//! Editing -> ConfirmRestart -> Restarting -> Connecting   (mesh off, native)
//! ```

use std::time::Duration;

use gpui_kit::*;
use serde_json::{Value, json};

use super::{AgentRuntime, AgentsStore};

/// What an invite link starts with; a bare token is accepted too.
pub const LINK_PREFIX: &str = "qmt://mesh/join/";
/// The agent's methods, as `querymt/capabilities` lists them.
pub const INSPECT: &str = "querymt/mesh/inspectInvite";

/// `querymt/mesh/leave`, as `querymt/capabilities` lists it.
pub const LEAVE: &str = "querymt/mesh/leave";
/// The capability feature: `leave` takes `forget_peers`.
pub const LEAVE_FORGET: &str = "mesh_leave_forget";

/// How long the inviter gets to answer a join.
pub(crate) const JOIN_TIMEOUT: Duration = Duration::from_secs(45);
/// A pasted link is checked once typing has paused for this long.
pub(crate) const INSPECT_DEBOUNCE: Duration = Duration::from_millis(300);

/// What the agent says about an invite, without joining it.
#[derive(Clone, Debug, PartialEq)]
pub struct InvitePreview {
    pub mesh_name: Option<String>,
    pub inviter: String,
    /// Epoch seconds; 0 for none.
    pub expires_at: f64,
    pub expired: bool,
    pub already_joined: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Preview {
    /// Nothing to check yet.
    Idle,
    Checking,
    Ready(InvitePreview),
    /// Not an invite, or the agent refused it.
    Rejected(String),
    /// The agent cannot preview: the link looks like an invite and is
    /// joined without details.
    Blind,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Joined {
    pub mesh_name: Option<String>,
    pub inviter: String,
    pub already_joined: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub enum JoinFailure {
    InviterUnreachable,
    /// Revoked or used up: asking again for the same link cannot work.
    InviteInvalid,
    InviteExpired,
    /// The agent runs without mesh (`mesh_not_running`).
    MeshNotRunning,
    TimedOut,
    Other(String),
}

impl JoinFailure {
    /// Whether the same link may be tried again.
    pub fn retryable(&self) -> bool {
        !matches!(self, Self::InviteInvalid | Self::InviteExpired)
    }

    /// What the agent said, from the error's `data.reason` (design D4); an
    /// agent that sends only a message is read by its words.
    pub(crate) fn from_error(error: &crate::rpc::RpcError) -> Self {
        let raw = error.raw();
        // The agent's own words (`data.error`), not the JSON-RPC message
        // ("Internal error") they come wrapped in.
        let message = raw
            .and_then(|r| r.pointer("/data/error").or_else(|| r.get("message")))
            .and_then(Value::as_str)
            .map_or_else(|| error.to_string(), str::to_owned);
        let reason = raw
            .and_then(|r| r.pointer("/data/reason"))
            .and_then(Value::as_str);
        match reason {
            Some("inviter_unreachable") => Self::InviterUnreachable,
            Some("invite_revoked" | "invite_consumed") => Self::InviteInvalid,
            Some("invite_expired") => Self::InviteExpired,
            Some("mesh_not_running") => Self::MeshNotRunning,
            Some(_) => Self::Other(message),
            None => classify(&message),
        }
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum JoinStage {
    Editing,
    /// Mesh is off and sessions are open: the restart is asked first
    /// (native only: the browser starts no processes).
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "not used by the web build")
    )]
    ConfirmRestart {
        sessions: usize,
    },
    Restarting,
    Connecting,
    Joined(Joined),
    Failed(JoinFailure),
}

pub struct JoinFlow {
    pub agent: String,
    pub text: String,
    pub preview: Preview,
    pub stage: JoinStage,
    /// A second link that arrived while this one was busy or being edited.
    pub pending_link: Option<String>,
    /// The agent had to restart with mesh first (the dialog shows that step).
    pub restarted: bool,
    /// Which send an answer or the timeout belongs to.
    attempt: u64,
    /// Which preview request an answer belongs to.
    inspect: u64,
    /// The preview request waiting for typing to pause (dropped = cancelled).
    check: Option<Task<()>>,
    /// The join request racing its timeout (dropped = its answer is not
    /// waited for; the agent goes on).
    sending: Option<Task<()>>,
}

/// A number no other request of any join flow had: an answer to a request
/// of a closed dialog, or to an earlier one of this dialog, is told apart.
fn next_request() -> u64 {
    static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1
}

/// Whether `text` could be an invite: the link form, or a long bare token of
/// URL-safe base64. The agent decides whether it is a real one.
pub fn looks_like_invite(text: &str) -> bool {
    let text = text.trim();
    let token = text.strip_prefix(LINK_PREFIX).unwrap_or(text);
    let long_enough = if token.len() == text.len() {
        token.len() >= 40
    } else {
        token.len() >= 8
    };
    long_enough
        && token
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '='))
}

fn classify(message: &str) -> JoinFailure {
    let lower = message.to_lowercase();
    if lower.contains("revoked") || lower.contains("consumed") || lower.contains("used up") {
        JoinFailure::InviteInvalid
    } else if lower.contains("expired") {
        JoinFailure::InviteExpired
    } else if lower.contains("unreachable")
        || lower.contains("could not be reached")
        || lower.contains("dial")
        || lower.contains("timed out")
    {
        JoinFailure::InviterUnreachable
    } else {
        JoinFailure::Other(message.to_owned())
    }
}

impl InvitePreview {
    /// Whether the invite is past its deadline at `now` (seconds since the
    /// epoch): as the agent said when previewing it, or since then.
    /// `expires_at == 0` is no deadline.
    pub fn expired_at(&self, now: f64) -> bool {
        self.expired || (self.expires_at > 0.0 && self.expires_at <= now)
    }

    fn parse(v: &Value) -> Self {
        Self {
            mesh_name: v
                .get("mesh_name")
                .and_then(Value::as_str)
                .map(str::to_owned),
            inviter: v
                .get("inviter_peer_id")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned(),
            expires_at: v.get("expires_at").and_then(Value::as_f64).unwrap_or(0.0),
            expired: v.get("expired").and_then(Value::as_bool).unwrap_or(false),
            already_joined: v
                .get("already_joined")
                .and_then(Value::as_bool)
                .unwrap_or(false),
        }
    }
}

/// What a joined mesh is called: its name, else the machine that invited.
fn mesh_name(name: Option<&str>, inviter: &str, rt: Option<&AgentRuntime>) -> String {
    name.and_then(crate::util::known_name).map_or_else(
        || {
            rt.map_or_else(
                || crate::util::short_peer(inviter),
                |rt| rt.peer_name(inviter),
            )
        },
        str::to_owned,
    )
}

impl JoinFlow {
    /// The inviter as the dialog names it: the mesh name (an invite carries
    /// its inviter's host name unless it was named otherwise), else its name
    /// as `rt`, the joining agent, knows it.
    pub fn inviter_name(&self, rt: Option<&AgentRuntime>) -> String {
        match &self.preview {
            Preview::Ready(p) => mesh_name(p.mesh_name.as_deref(), &p.inviter, rt),
            _ => "the inviter".to_owned(),
        }
    }

    /// `Join` may be pressed: the link is acceptable and nothing runs. After
    /// a failure only when the same link may be tried again; another link
    /// (back to `Editing`) is always welcome.
    pub fn can_join(&self) -> bool {
        self.can_join_at(now_secs())
    }

    fn can_join_at(&self, now: f64) -> bool {
        let stage_allows = match &self.stage {
            JoinStage::Editing => true,
            JoinStage::Failed(failure) => failure.retryable(),
            _ => false,
        };
        stage_allows
            && match &self.preview {
                Preview::Blind => true,
                Preview::Ready(p) => !p.expired_at(now) && !p.already_joined,
                _ => false,
            }
    }

    /// The previewed invite is past its deadline now.
    fn expired_now(&self) -> bool {
        matches!(&self.preview, Preview::Ready(p) if p.expired_at(now_secs()))
    }
}

fn now_secs() -> f64 {
    crate::util::now_ms() / 1000.0
}

impl AgentsStore {
    pub fn join_flow(&self) -> Option<&JoinFlow> {
        self.join.as_ref()
    }

    fn join_supports(&self, agent: &str, method: &str) -> bool {
        self.runtime
            .get(agent)
            .is_some_and(|rt| rt.supports_method(method))
    }

    /// Open the Join dialog on the primary agent, with `link` filled in. A
    /// link that arrives while another one is being edited or joined waits
    /// as `pending_link`; nothing is ever joined without `start_join`.
    pub fn open_join(&mut self, link: Option<String>, cx: &mut Context<Self>) {
        if let Some(flow) = &mut self.join {
            if let Some(link) = link.filter(|l| l.trim() != flow.text.trim()) {
                if flow.text.trim().is_empty() && flow.stage == JoinStage::Editing {
                    self.change_join_text(link, false, cx);
                } else if flow.pending_link.is_none() {
                    flow.pending_link = Some(link);
                    cx.notify();
                } else {
                    // The dialog offers one next link: later ones wait their
                    // turn rather than replace it.
                    self.waiting_links.push(link);
                }
            }
            return;
        }
        let Some(agent) = self.primary_agent() else {
            // No agent to ask yet (the app is starting): keep the link.
            self.waiting_links.extend(link);
            return;
        };
        self.join = Some(JoinFlow {
            agent,
            text: String::new(),
            preview: Preview::Idle,
            stage: JoinStage::Editing,
            pending_link: None,
            restarted: false,
            attempt: 0,
            inspect: 0,
            check: None,
            sending: None,
        });
        if let Some(link) = link {
            // Offered whole (clipboard, `qmt://` link): no typing to wait out.
            self.change_join_text(link, false, cx);
        }
        cx.notify();
    }

    /// The user chose the link that arrived meanwhile over the one in the
    /// field: it replaces it and is previewed (never joined).
    pub fn use_pending_link(&mut self, cx: &mut Context<Self>) {
        let Some(link) = self.join.as_mut().and_then(|f| f.pending_link.take()) else {
            return;
        };
        self.change_join_text(link, false, cx);
        self.offer_waiting_links(cx);
        cx.notify();
    }

    /// Hand waiting links to the dialog while it can hold them: it fills an
    /// empty field and offers one next link; the rest keep waiting.
    fn offer_waiting_links(&mut self, cx: &mut Context<Self>) {
        while !self.waiting_links.is_empty()
            && self.primary_agent_id().is_some()
            && self.join.as_ref().is_none_or(|f| f.pending_link.is_none())
        {
            let link = self.waiting_links.remove(0);
            self.open_join(Some(link), cx);
        }
    }

    /// The user kept the link in the field: the one that arrived is dropped.
    pub fn keep_current_link(&mut self, cx: &mut Context<Self>) {
        if let Some(flow) = &mut self.join {
            flow.pending_link = None;
            self.offer_waiting_links(cx);
            cx.notify();
        }
    }

    /// Close the dialog. A join in flight is not cancelled (the agent goes
    /// on); a restart that failed is dismissed with it. Whether it was open.
    pub fn close_join(&mut self, cx: &mut Context<Self>) -> bool {
        let Some(flow) = self.join.take() else {
            return false;
        };
        #[cfg(not(target_family = "wasm"))]
        if flow.stage == JoinStage::Restarting
            && self.mesh_restart().is_some_and(|(_, f)| f.is_some())
        {
            self.dismiss_mesh_restart(cx);
        }
        // The next link, if one waited, opens a fresh dialog.
        if let Some(link) = flow.pending_link {
            self.open_join(Some(link), cx);
        }
        self.offer_waiting_links(cx);
        cx.notify();
        true
    }

    /// The link field changed (typing or pasting): check what it holds. A
    /// link of the right shape is previewed once typing paused for 300 ms.
    pub fn set_join_text(&mut self, text: String, cx: &mut Context<Self>) {
        self.change_join_text(text, true, cx);
    }

    fn change_join_text(&mut self, text: String, debounce: bool, cx: &mut Context<Self>) {
        let Some(flow) = &mut self.join else {
            return;
        };
        if flow.text == text || matches!(flow.stage, JoinStage::Connecting | JoinStage::Restarting)
        {
            return;
        }
        let trimmed = text.trim();
        // What the field shows without asking the agent, else the link to ask
        // about (owned: the request outlives this call).
        let local = if trimmed.is_empty() {
            Some(Preview::Idle)
        } else if !looks_like_invite(trimmed) {
            Some(Preview::Rejected(
                "This is not a QueryMT invite link.".into(),
            ))
        } else {
            None
        };
        let link = local.is_none().then(|| trimmed.to_owned());
        flow.text = text;
        flow.stage = JoinStage::Editing;
        flow.check = None;
        // A preview still on its way is for the text before.
        flow.inspect = 0;
        if let Some(preview) = local {
            flow.preview = preview;
        } else if let Some(link) = link {
            let agent = flow.agent.clone();
            if !self.join_supports(&agent, INSPECT) {
                if let Some(flow) = &mut self.join {
                    flow.preview = Preview::Blind;
                }
            } else if debounce {
                if let Some(flow) = &mut self.join {
                    flow.preview = Preview::Checking;
                    flow.check = Some(cx.spawn(async move |this, cx| {
                        cx.background_executor().timer(INSPECT_DEBOUNCE).await;
                        let _ = this.update(cx, |s, cx| s.inspect_join(&agent, link, cx));
                    }));
                }
            } else {
                self.inspect_join(&agent, link, cx);
            }
        }
        cx.notify();
    }

    fn inspect_join(&mut self, agent: &str, text: String, cx: &mut Context<Self>) {
        let Some(rpc) = self
            .runtime
            .get(agent)
            .and_then(|rt| rt.connection.rpc.clone())
        else {
            if let Some(flow) = &mut self.join {
                flow.preview = Preview::Rejected("The agent is not connected.".into());
                cx.notify();
            }
            return;
        };
        let Some(flow) = &mut self.join else {
            return;
        };
        flow.preview = Preview::Checking;
        flow.inspect = next_request();
        let request = flow.inspect;
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request("_querymt/mesh/inspectInvite", json!({ "invite": text }))
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(flow) = &mut s.join else {
                    return;
                };
                // A later check (or another dialog) asked since: this answer
                // is for text the field no longer holds, even when it was
                // typed again.
                if flow.inspect != request {
                    return;
                }
                flow.preview = match result {
                    Ok(v) => Preview::Ready(InvitePreview::parse(&v)),
                    Err(_) => Preview::Rejected("This is not a QueryMT invite link.".into()),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// `Join` was pressed. With mesh off, the bundled agent first restarts
    /// with mesh (asking when sessions are open).
    pub fn start_join(&mut self, cx: &mut Context<Self>) {
        let Some(flow) = &self.join else {
            return;
        };
        if !flow.can_join() {
            return;
        }
        let agent = flow.agent.clone();
        let mesh_on = self
            .runtime
            .get(&agent)
            .is_some_and(|rt| rt.feature("mesh"));
        if mesh_on {
            self.send_join(cx);
            return;
        }
        #[cfg(not(target_family = "wasm"))]
        if self.mesh_switch_state(&agent) == Some(false) {
            let sessions = self.open_session_count(&agent, cx);
            if sessions > 0 {
                self.set_join_stage(JoinStage::ConfirmRestart { sessions }, cx);
            } else {
                self.begin_join_restart(cx);
            }
            return;
        }
        self.set_join_stage(
            JoinStage::Failed(JoinFailure::Other(
                "Mesh is set in this agent's command line. Turn it on there first.".into(),
            )),
            cx,
        );
    }

    fn set_join_stage(&mut self, stage: JoinStage, cx: &mut Context<Self>) {
        if let Some(flow) = &mut self.join {
            flow.stage = stage;
        }
        cx.notify();
    }

    /// The restart was confirmed.
    pub fn confirm_join_restart(&mut self, cx: &mut Context<Self>) {
        #[cfg(target_family = "wasm")]
        let _ = &cx;
        if matches!(
            self.join.as_ref().map(|f| &f.stage),
            Some(JoinStage::ConfirmRestart { .. })
        ) && !self.fail_if_join_expired(cx)
        {
            #[cfg(not(target_family = "wasm"))]
            self.begin_join_restart(cx);
        }
    }

    /// The invite ran out while the dialog waited (for a confirmation, a
    /// restart, a retry): say so instead of going on. Whether it did.
    fn fail_if_join_expired(&mut self, cx: &mut Context<Self>) -> bool {
        if !self.join.as_ref().is_some_and(JoinFlow::expired_now) {
            return false;
        }
        self.set_join_stage(JoinStage::Failed(JoinFailure::InviteExpired), cx);
        true
    }

    /// The restart was declined: back to the link.
    pub fn cancel_join_restart(&mut self, cx: &mut Context<Self>) {
        if matches!(
            self.join.as_ref().map(|f| &f.stage),
            Some(JoinStage::ConfirmRestart { .. })
        ) {
            self.set_join_stage(JoinStage::Editing, cx);
        }
    }

    #[cfg(not(target_family = "wasm"))]
    fn begin_join_restart(&mut self, cx: &mut Context<Self>) {
        let Some(agent) = self.join.as_ref().map(|f| f.agent.clone()) else {
            return;
        };
        self.set_mesh_enabled(&agent, true, cx);
        // The switch may refuse (another switch is running, an update is
        // being installed): say why rather than wait for a restart that
        // does not come.
        let switching = self
            .mesh_restart()
            .is_some_and(|(restart, _)| restart.agent == agent && restart.on);
        if !switching {
            let reason = self
                .runtime
                .get(&agent)
                .and_then(|rt| rt.action_error.clone())
                .unwrap_or_else(|| {
                    "Mesh is being switched for another agent; try again when that is done.".into()
                });
            self.set_join_stage(JoinStage::Failed(JoinFailure::Other(reason)), cx);
            return;
        }
        if let Some(flow) = &mut self.join {
            flow.restarted = true;
        }
        self.set_join_stage(JoinStage::Restarting, cx);
    }

    /// Agent `id` was disconnected: a join waiting for it to restart with
    /// mesh waits no more (nothing will bring it back by itself).
    pub(super) fn join_agent_stopped(&mut self, id: &str, cx: &mut Context<Self>) {
        if self
            .join
            .as_ref()
            .is_some_and(|f| f.agent == id && f.stage == JoinStage::Restarting)
        {
            self.set_join_stage(
                JoinStage::Failed(JoinFailure::Other(
                    "The agent was stopped before mesh was turned on.".into(),
                )),
                cx,
            );
        }
    }

    /// The agent is connected again and its capabilities were read (or
    /// could not be: `capabilities_error`): a join that waited for the
    /// restart goes on.
    pub(super) fn join_after_connect(
        &mut self,
        id: &str,
        capabilities_error: Option<String>,
        cx: &mut Context<Self>,
    ) {
        // Links that came in before any agent was connected: the first fills
        // the dialog, the next waits in it, the others wait their turn.
        self.offer_waiting_links(cx);
        let waiting = self
            .join
            .as_ref()
            .is_some_and(|f| f.agent == id && f.stage == JoinStage::Restarting);
        if !waiting {
            return;
        }
        if let Some(error) = capabilities_error {
            // What it had before the restart is no guide to what it has now.
            self.set_join_stage(
                JoinStage::Failed(JoinFailure::Other(format!(
                    "The agent restarted but did not say what it supports: {error}"
                ))),
                cx,
            );
        } else if self.runtime.get(id).is_some_and(|rt| rt.feature("mesh")) {
            self.send_join(cx);
        } else {
            self.set_join_stage(
                JoinStage::Failed(JoinFailure::Other(
                    "The agent restarted without mesh support.".into(),
                )),
                cx,
            );
        }
    }

    /// `Try again` after a failure: the same path as `Join`.
    pub fn retry_join(&mut self, cx: &mut Context<Self>) {
        #[cfg(not(target_family = "wasm"))]
        if let Some(flow) = &self.join
            && flow.stage == JoinStage::Restarting
        {
            // The restart itself failed: start the agent again, once the old
            // process is gone (it holds the mesh identity, so starting now
            // would be refused). Not for an invite that ran out meanwhile.
            let agent = flow.agent.clone();
            if self.fail_if_join_expired(cx) {
                return;
            }
            if self.still_exiting(&agent) {
                self.connect_after_exit(&agent, cx);
            } else {
                self.connect(&agent, cx);
            }
            return;
        }
        self.start_join(cx);
    }

    fn send_join(&mut self, cx: &mut Context<Self>) {
        // Every way to the request (Join, Try again, after a restart) ends
        // here: an invite past its deadline is not sent.
        if self.fail_if_join_expired(cx) {
            return;
        }
        let Some(flow) = &mut self.join else {
            return;
        };
        let text = flow.text.trim().to_owned();
        let Some(rpc) = self
            .runtime
            .get(&flow.agent)
            .and_then(|rt| rt.connection.rpc.clone())
        else {
            flow.stage =
                JoinStage::Failed(JoinFailure::Other("The agent is not connected.".into()));
            cx.notify();
            return;
        };
        // Unique across flows: a reply of a closed dialog's join must not
        // land on the next dialog's join.
        flow.attempt = next_request();
        let attempt = flow.attempt;
        flow.stage = JoinStage::Connecting;
        // One task races the answer against the timeout; the loser is
        // dropped, so a timed-out request stops waiting for its answer.
        flow.sending = Some(cx.spawn(async move |this, cx| {
            let request = rpc.request_detailed("_querymt/mesh/join", json!({ "invite": text }));
            let timeout = cx.background_executor().timer(JOIN_TIMEOUT);
            let answer =
                match futures::future::select(std::pin::pin!(request), std::pin::pin!(timeout))
                    .await
                {
                    futures::future::Either::Left((result, _)) => Some(result),
                    futures::future::Either::Right(_) => None,
                };
            let _ = this.update(cx, |s, cx| match answer {
                Some(result) => s.join_answered(attempt, result, cx),
                None => s.join_failed(attempt, JoinFailure::TimedOut, cx),
            });
        }));
        cx.notify();
    }

    fn join_answered(
        &mut self,
        attempt: u64,
        result: Result<Value, crate::rpc::RpcError>,
        cx: &mut Context<Self>,
    ) {
        let Some(flow) = &self.join else {
            return;
        };
        let agent = flow.agent.clone();
        match result {
            Ok(v) => {
                if flow.attempt != attempt || flow.stage != JoinStage::Connecting {
                    return;
                }
                let joined = Joined {
                    mesh_name: v
                        .get("mesh_name")
                        .and_then(Value::as_str)
                        .map(str::to_owned),
                    inviter: v
                        .get("inviter_peer_id")
                        .and_then(Value::as_str)
                        .unwrap_or_default()
                        .to_owned(),
                    already_joined: v
                        .get("already_joined")
                        .and_then(Value::as_bool)
                        .unwrap_or(false),
                };
                self.set_join_stage(JoinStage::Joined(joined), cx);
                // The peers of the new mesh, read once with the agent's own
                // `mesh/joined`.
                self.on_mesh_membership_changed(&agent, cx);
            }
            Err(error) => {
                self.join_failed(attempt, JoinFailure::from_error(&error), cx);
            }
        }
    }

    /// The meshes this agent joined (not the ones it hosts), as the status
    /// lists them, with the name to show for each.
    pub fn joined_meshes(&self, agent: &str) -> Vec<(String, String)> {
        let Some(rt) = self.runtime.get(agent) else {
            return Vec::new();
        };
        rt.mesh_state
            .mesh
            .iter()
            .flat_map(|m| m.scopes.iter())
            // A mesh this agent hosts (role `host` or `both`) cannot be left;
            // an agent that sends no role lists every iroh scope.
            .filter(|s| s.kind == "iroh" && s.role.as_deref().is_none_or(|r| r == "member"))
            .map(|s| {
                // The ID is `<inviter's peer ID>:<mesh name>`.
                let inviter = s.id.split(':').next().unwrap_or(&s.id);
                (
                    s.id.clone(),
                    mesh_name(s.name.as_deref(), inviter, Some(rt)),
                )
            })
            .collect()
    }

    /// `Leave mesh` may be offered: the agent advertises it.
    pub fn can_leave_mesh(&self, agent: &str) -> bool {
        self.join_supports(agent, LEAVE)
    }

    /// `Leave mesh` may also forget the sharing of the machines only that
    /// mesh shared: the agent advertises `features.mesh_leave_forget`.
    pub fn can_forget_on_leave(&self, agent: &str) -> bool {
        self.runtime
            .get(agent)
            .is_some_and(|rt| rt.feature(LEAVE_FORGET))
    }

    /// Leave the joined mesh `mesh_id`, and with `forget` (when the agent
    /// can) remove the saved sharing of the machines only it shared. On
    /// success the mesh and its peers are read again and forgotten machines
    /// leave the list at once; on failure the reason shows and the mesh stays.
    pub fn leave_mesh(&mut self, agent: &str, mesh_id: &str, forget: bool, cx: &mut Context<Self>) {
        if !self.can_leave_mesh(agent) {
            return;
        }
        let mut params = json!({ "mesh_id": mesh_id });
        if forget && self.can_forget_on_leave(agent) {
            params["forget_peers"] = json!(true);
        }
        self.ext(
            agent,
            &format!("leave:{mesh_id}"),
            "_querymt/mesh/leave",
            params,
            cx,
            move |s, id, res, cx| {
                let Ok(reply) = res else {
                    // The reason shows on the page; the mesh stays.
                    return;
                };
                if let Some(rt) = s.runtime.get_mut(id) {
                    let peers = |key: &str| -> Vec<String> {
                        reply
                            .get(key)
                            .and_then(Value::as_array)
                            .into_iter()
                            .flatten()
                            .filter_map(|p| p.as_str().map(str::to_owned))
                            .collect()
                    };
                    let forgotten = peers("forgotten_peers");
                    let failed = peers("failed_peers");
                    let left = reply.get("left").and_then(Value::as_bool) != Some(false);
                    if !failed.is_empty() {
                        // Left (or left before), but some sharing is still
                        // saved: those machines stay as offline rows. The
                        // agent saved the intent and retries on its own.
                        rt.action_error = Some(format!(
                            "The sharing of {} could not be forgotten; it stays listed as \
                             offline. The agent tries again when it restarts.",
                            if failed.len() == 1 {
                                "1 machine".to_owned()
                            } else {
                                format!("{} machines", failed.len())
                            }
                        ));
                    } else if !left && forgotten.is_empty() {
                        // Not a member (any more): nothing was left. The
                        // re-read below drops the row that said otherwise.
                        rt.action_error = Some("This agent is not a member of that mesh.".into());
                    }
                    if reply.get("unconfirmed").and_then(Value::as_bool) == Some(true) {
                        rt.log_warn(
                            "The mesh was left, but its connections had not closed yet; \
                             its machines go once they time out.",
                        );
                    }
                    rt.mesh_state
                        .managed_peers
                        .retain(|p| !forgotten.contains(p));
                    for peer in &forgotten {
                        rt.mesh_state.sharing.remove(peer);
                    }
                }
                // Shares the re-read with the agent's `mesh/left` and the
                // `peerExpired` of the peers it let go.
                s.on_mesh_membership_changed(id, cx);
            },
        );
    }

    fn join_failed(&mut self, attempt: u64, failure: JoinFailure, cx: &mut Context<Self>) {
        let Some(flow) = &self.join else {
            return;
        };
        if flow.attempt != attempt || flow.stage != JoinStage::Connecting {
            return;
        }
        self.set_join_stage(JoinStage::Failed(failure), cx);
    }
}

#[cfg(test)]
mod tests {
    use std::rc::Rc;
    use std::time::Duration;

    use gpui_kit::{AppContext as _, Entity, TestAppContext};
    use serde_json::{Value, json};

    // Not `super::*`: that would bring the kit's `test` macro over `#[test]`.
    use super::{
        INSPECT, INSPECT_DEBOUNCE, JOIN_TIMEOUT, JoinFailure, JoinStage, LEAVE, LINK_PREFIX,
        Preview, classify, looks_like_invite,
    };
    use crate::rpc::RpcClient;
    use crate::store::mesh_toggle::MeshSwitch;
    use crate::store::{AgentsStore, ConnState, Endpoint, automations};

    const AGENT: &str = "test-agent";

    fn link(tail: char) -> String {
        format!("{LINK_PREFIX}{}", tail.to_string().repeat(48))
    }

    struct Rig {
        store: Entity<AgentsStore>,
        rpc: Rc<RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    /// The bundled agent running `command`, connected over the fake
    /// connector, advertising `methods` and reporting mesh as `mesh`.
    fn rig(cx: &mut TestAppContext, command: &str, methods: &[&str], mesh: bool) -> Rig {
        crate::local_agent::hide_qmtcode_for_test();
        let mut store = automations::schedule_ui_fixture();
        store.mesh_switch = MeshSwitch::new(true);
        store.configs[0].endpoint = Endpoint::Process {
            command: command.to_owned(),
        };
        let (rpc, requests) = store.rpc_for_test(AGENT);
        let rt = store.runtime_mut_for_test(AGENT);
        rt.connection.state = ConnState::Connected;
        rt.connection.capabilities =
            Some(json!({ "methods": methods, "features": { "mesh": mesh } }));
        let store = cx.new(|_| store);
        Rig {
            store,
            rpc,
            requests,
        }
    }

    /// A mesh-on agent that can preview.
    fn previewing(cx: &mut TestAppContext) -> Rig {
        rig(cx, "qmtcode --acp --mesh", &[INSPECT], true)
    }

    fn sent(r: &Rig) -> Vec<Value> {
        std::iter::from_fn(|| r.requests.try_recv().ok())
            .map(|m| serde_json::from_str(&m).unwrap())
            .collect()
    }

    fn only(r: &Rig, method: &str) -> Value {
        let mut all = sent(r);
        assert_eq!(all.len(), 1, "one request: {all:?}");
        let request = all.remove(0);
        assert_eq!(request["method"], method);
        request
    }

    fn reply(r: &Rig, request: &Value, result: Value) {
        r.rpc
            .handle(&json!({ "id": request["id"], "result": result }).to_string());
    }

    fn refuse(r: &Rig, request: &Value, message: &str, reason: Option<&str>) {
        let data = reason.map_or(Value::Null, |reason| json!({ "reason": reason }));
        r.rpc.handle(
            &json!({ "id": request["id"], "error": {
                "code": -32000, "message": message, "data": data
            }})
            .to_string(),
        );
    }

    fn open(cx: &mut TestAppContext, r: &Rig, text: Option<String>) {
        r.store.update(cx, |s, cx| s.open_join(text, cx));
    }

    fn stage(cx: &TestAppContext, r: &Rig) -> JoinStage {
        r.store
            .read_with(cx, |s, _| s.join_flow().expect("a join flow").stage.clone())
    }

    fn preview(cx: &TestAppContext, r: &Rig) -> Preview {
        r.store.read_with(cx, |s, _| {
            s.join_flow().expect("a join flow").preview.clone()
        })
    }

    fn can_join(cx: &TestAppContext, r: &Rig) -> bool {
        r.store
            .read_with(cx, |s, _| s.join_flow().expect("a join flow").can_join())
    }

    fn press_join(cx: &mut TestAppContext, r: &Rig) {
        r.store.update(cx, |s, cx| s.start_join(cx));
        cx.run_until_parked();
    }

    /// The preview request, answered with `result`.
    fn preview_answered(cx: &mut TestAppContext, r: &Rig, text: &str, result: Value) {
        r.store
            .update(cx, |s, cx| s.set_join_text(text.to_owned(), cx));
        cx.run_until_parked();
        assert!(r.requests.try_recv().is_err(), "nothing before the pause");
        cx.executor().advance_clock(INSPECT_DEBOUNCE);
        cx.run_until_parked();
        let request = only(r, "_querymt/mesh/inspectInvite");
        assert_eq!(request["params"]["invite"], text);
        reply(r, &request, result);
        cx.run_until_parked();
    }

    fn studio() -> Value {
        json!({ "mesh_name": "studio.local", "inviter_peer_id": "12D3KooWinviter0000",
                "expires_at": 0, "expired": false, "already_joined": false })
    }

    #[test]
    fn only_invite_shaped_text_is_checked() {
        let token = "A".repeat(48);
        assert!(looks_like_invite(&format!("{LINK_PREFIX}{token}")));
        assert!(looks_like_invite(&token));
        assert!(!looks_like_invite("https://example.com"));
        assert!(!looks_like_invite("hello"));
        assert!(!looks_like_invite(LINK_PREFIX));
    }

    #[test]
    fn failures_are_told_apart_by_their_words() {
        assert_eq!(classify("invite was revoked"), JoinFailure::InviteInvalid);
        assert_eq!(classify("the invite expired"), JoinFailure::InviteExpired);
        assert_eq!(
            classify("inviter unreachable"),
            JoinFailure::InviterUnreachable
        );
        assert_eq!(classify("boom"), JoinFailure::Other("boom".into()));
        assert!(JoinFailure::TimedOut.retryable());
        assert!(!JoinFailure::InviteInvalid.retryable());
    }

    #[gpui_kit::test]
    fn an_agent_without_preview_joins_blind(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp --mesh", &[], true);
        open(cx, &r, None);
        r.store.update(cx, |s, cx| s.set_join_text(link('A'), cx));
        cx.run_until_parked();
        // Accepted as it is: no preview was asked for, `Join` is enabled.
        assert_eq!(preview(cx, &r), Preview::Blind);
        assert!(can_join(cx, &r));
        cx.executor().advance_clock(INSPECT_DEBOUNCE);
        cx.run_until_parked();
        assert!(r.requests.try_recv().is_err());
        press_join(cx, &r);
        let join = only(&r, "_querymt/mesh/join");
        assert_eq!(join["params"]["invite"], link('A'));
        assert_eq!(stage(cx, &r), JoinStage::Connecting);
    }

    #[gpui_kit::test]
    fn pasting_a_non_invite_disables_join(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        r.store.update(cx, |s, cx| {
            s.set_join_text("https://example.com".into(), cx)
        });
        cx.executor().advance_clock(INSPECT_DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(
            preview(cx, &r),
            Preview::Rejected("This is not a QueryMT invite link.".into())
        );
        assert!(!can_join(cx, &r));
        press_join(cx, &r);
        assert!(r.requests.try_recv().is_err(), "nothing was sent");
    }

    #[gpui_kit::test]
    fn typing_is_previewed_once_after_the_pause(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        for end in [20, 30, 49] {
            let text: String = link('B')
                .chars()
                .take(LINK_PREFIX.len() + end - 16)
                .collect();
            r.store.update(cx, |s, cx| s.set_join_text(text, cx));
            cx.executor().advance_clock(INSPECT_DEBOUNCE / 2);
            cx.run_until_parked();
        }
        assert!(r.requests.try_recv().is_err(), "still typing");
        cx.executor().advance_clock(INSPECT_DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(sent(&r).len(), 1, "one preview for the last text");
    }

    #[gpui_kit::test]
    fn an_expired_preview_blocks_join(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        let mut expired = studio();
        expired["expired"] = json!(true);
        preview_answered(cx, &r, &link('A'), expired);
        assert!(matches!(preview(cx, &r), Preview::Ready(p) if p.expired));
        assert!(!can_join(cx, &r));
        press_join(cx, &r);
        assert!(r.requests.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn an_already_joined_preview_offers_show_mesh(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        let mut joined = studio();
        joined["already_joined"] = json!(true);
        preview_answered(cx, &r, &link('A'), joined);
        assert!(matches!(preview(cx, &r), Preview::Ready(p) if p.already_joined));
        assert!(!can_join(cx, &r), "Show mesh replaces Join");
        press_join(cx, &r);
        assert!(r.requests.try_recv().is_err());
    }

    #[gpui_kit::test]
    fn a_clipboard_link_is_previewed_without_joining(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, Some(link('A')));
        cx.run_until_parked();
        let request = only(&r, "_querymt/mesh/inspectInvite");
        reply(&r, &request, studio());
        cx.run_until_parked();
        assert!(
            matches!(preview(cx, &r), Preview::Ready(p) if p.mesh_name.as_deref() == Some("studio.local"))
        );
        assert_eq!(stage(cx, &r), JoinStage::Editing);
        assert!(r.requests.try_recv().is_err(), "no join request");
    }

    #[gpui_kit::test]
    fn joining_with_mesh_on_walks_the_steps(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        assert!(can_join(cx, &r));
        press_join(cx, &r);
        let join = only(&r, "_querymt/mesh/join");
        assert_eq!(stage(cx, &r), JoinStage::Connecting);
        // Not pressable twice.
        assert!(!can_join(cx, &r));
        press_join(cx, &r);
        assert!(r.requests.try_recv().is_err());
        reply(
            &r,
            &join,
            json!({ "joined": true, "mesh_id": "mesh-1", "mesh_name": "studio.local",
                    "inviter_peer_id": "12D3KooWinviter0000", "already_joined": false }),
        );
        cx.run_until_parked();
        match stage(cx, &r) {
            JoinStage::Joined(j) => {
                assert_eq!(j.mesh_name.as_deref(), Some("studio.local"));
                assert_eq!(j.inviter, "12D3KooWinviter0000");
            }
            other => panic!("joined, not {other:?}"),
        }
        // The peers of the new mesh are read (with the agent's `mesh/joined`).
        cx.executor()
            .advance_clock(super::super::mesh_live::MESH_DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(sent(&r)[0]["method"], "_querymt/mesh/status");
    }

    /// An earlier preview answering late (the same link typed again
    /// meanwhile) does not replace the newer answer.
    #[gpui_kit::test]
    fn a_late_preview_answer_is_dropped(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, Some(link('A')));
        cx.run_until_parked();
        let first = only(&r, "_querymt/mesh/inspectInvite");
        // A, then B, then A again: a second request for the same text.
        for tail in ['B', 'A'] {
            r.store.update(cx, |s, cx| s.set_join_text(link(tail), cx));
            cx.executor().advance_clock(INSPECT_DEBOUNCE);
            cx.run_until_parked();
        }
        let requests = sent(&r);
        let second = requests.last().unwrap().clone();
        assert_eq!(second["params"]["invite"], link('A'));
        reply(&r, &second, studio());
        cx.run_until_parked();
        let mut stale = studio();
        stale["expired"] = json!(true);
        reply(&r, &first, stale);
        cx.run_until_parked();
        assert!(
            matches!(preview(cx, &r), Preview::Ready(p) if !p.expired),
            "the newer answer stays"
        );
    }

    #[gpui_kit::test]
    fn a_failure_shows_the_agents_words(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        press_join(cx, &r);
        let join = only(&r, "_querymt/mesh/join");
        r.rpc.handle(
            &json!({ "id": join["id"], "error": {
                "code": -32603, "message": "Internal error",
                "data": { "error": "publishing the mesh failed", "reason": "other" }
            }})
            .to_string(),
        );
        cx.run_until_parked();
        assert_eq!(
            stage(cx, &r),
            JoinStage::Failed(JoinFailure::Other("publishing the mesh failed".into()))
        );
    }

    #[gpui_kit::test]
    fn a_closed_dialogs_join_does_not_land_on_the_next_one(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        press_join(cx, &r);
        let first = only(&r, "_querymt/mesh/join");
        // Closed while connecting; later a new dialog joins another link.
        r.store.update(cx, |s, cx| s.close_join(cx));
        cx.executor().advance_clock(Duration::from_secs(10));
        open(cx, &r, None);
        preview_answered(cx, &r, &link('B'), studio());
        press_join(cx, &r);
        let _second = only(&r, "_querymt/mesh/join");
        reply(
            &r,
            &first,
            json!({ "joined": true, "mesh_id": "mesh-1", "mesh_name": "studio.local",
                    "inviter_peer_id": "12D3KooWinviter0000", "already_joined": false }),
        );
        cx.run_until_parked();
        assert_eq!(
            stage(cx, &r),
            JoinStage::Connecting,
            "not the first join's answer"
        );
        // Nor its timeout (due 10 s before the second join's own).
        cx.executor()
            .advance_clock(JOIN_TIMEOUT - Duration::from_secs(5));
        cx.run_until_parked();
        assert_eq!(stage(cx, &r), JoinStage::Connecting);
        cx.executor().advance_clock(Duration::from_secs(6));
        cx.run_until_parked();
        assert_eq!(stage(cx, &r), JoinStage::Failed(JoinFailure::TimedOut));
    }

    #[gpui_kit::test]
    fn joining_from_the_off_state_restarts_first(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp", &[], false);
        open(cx, &r, None);
        r.store.update(cx, |s, cx| s.set_join_text(link('A'), cx));
        cx.run_until_parked();
        press_join(cx, &r);
        assert_eq!(stage(cx, &r), JoinStage::Restarting);
        assert!(
            r.store
                .read_with(cx, |s, _| s.join_flow().unwrap().restarted)
        );
        r.store.read_with(cx, |s, _| match &s.configs[0].endpoint {
            Endpoint::Process { command } => assert_eq!(command, "qmtcode --acp --mesh"),
            other => panic!("a process agent, not {other:?}"),
        });
        assert!(r.requests.try_recv().is_err(), "nothing is joined yet");
        // The agent is back with mesh: the join goes on by itself.
        let back = {
            let store = r.store.clone();
            store.update(cx, |s, cx| {
                let (rpc, requests) = s.rpc_for_test(AGENT);
                let rt = s.runtime_mut_for_test(AGENT);
                rt.connection.state = ConnState::Connected;
                rt.connection.capabilities = Some(json!({ "features": { "mesh": true } }));
                s.join_after_connect(AGENT, None, cx);
                Rig {
                    store: store.clone(),
                    rpc,
                    requests,
                }
            })
        };
        cx.run_until_parked();
        let join = only(&back, "_querymt/mesh/join");
        assert_eq!(join["params"]["invite"], link('A'));
        assert_eq!(stage(cx, &back), JoinStage::Connecting);
    }

    /// A link pasted into the field and joined from the off state.
    fn restarting(cx: &mut TestAppContext) -> Rig {
        let r = rig(cx, "qmtcode --acp", &[], false);
        open(cx, &r, Some(link('A')));
        press_join(cx, &r);
        assert_eq!(stage(cx, &r), JoinStage::Restarting);
        r
    }

    #[gpui_kit::test]
    fn a_refused_restart_says_why(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp", &[], false);
        r.store.update(cx, |s, _| {
            s.updates.state = crate::update::check::UpdateState::Installing;
        });
        open(cx, &r, Some(link('A')));
        press_join(cx, &r);
        let JoinStage::Failed(JoinFailure::Other(reason)) = stage(cx, &r) else {
            panic!("failed, not {:?}", stage(cx, &r));
        };
        assert!(reason.contains("update"), "{reason}");
    }

    /// The old process did not exit in time: `Try again` waits for it instead
    /// of being refused because it still runs.
    #[gpui_kit::test]
    fn try_again_after_a_slow_exit_waits_for_the_process(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp", &[], false);
        // Not set until the end: an agent that ignores its teardown.
        let exit = crate::transport::Exit::default();
        r.store.update(cx, |s, _| {
            s.mesh_switch.stop_timeout = Duration::from_millis(20);
            s.runtime_mut_for_test(AGENT).connection.exit = Some(exit.clone());
        });
        open(cx, &r, Some(link('A')));
        press_join(cx, &r);
        let failed = |cx: &TestAppContext| {
            r.store.read_with(cx, |s, _| {
                s.mesh_restart()
                    .and_then(|(_, failure)| failure.map(str::to_owned))
            })
        };
        assert!(failed(cx).is_some_and(|f| f.contains("did not exit")));
        r.store.update(cx, |s, cx| s.retry_join(cx));
        r.store.read_with(cx, |s, _| {
            let rt = s.runtime(AGENT).unwrap();
            assert_eq!(
                rt.connection.state,
                ConnState::Connecting,
                "waiting, not refused"
            );
            assert_eq!(rt.action_error, None);
        });
        assert_eq!(failed(cx), None);
        assert_eq!(stage(cx, &r), JoinStage::Restarting);
        // It exits: the wait ends (and the agent is started).
        exit.mark();
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn stopping_the_agent_ends_a_waiting_join(cx: &mut TestAppContext) {
        let r = restarting(cx);
        r.store.update(cx, |s, cx| s.disconnect(AGENT, cx));
        assert!(matches!(
            stage(cx, &r),
            JoinStage::Failed(JoinFailure::Other(_))
        ));
    }

    #[gpui_kit::test]
    fn a_restart_without_capabilities_is_not_read_from_the_old_ones(cx: &mut TestAppContext) {
        let r = restarting(cx);
        r.store.update(cx, |s, cx| {
            // What the agent said before the restart: mesh off.
            s.runtime_mut_for_test(AGENT).connection.state = ConnState::Connected;
            s.join_after_connect(AGENT, Some("timed out".into()), cx);
        });
        let JoinStage::Failed(JoinFailure::Other(reason)) = stage(cx, &r) else {
            panic!("failed, not {:?}", stage(cx, &r));
        };
        assert!(reason.contains("timed out"), "{reason}");
    }

    #[gpui_kit::test]
    fn joining_with_open_sessions_asks_before_restarting(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp", &[], false);
        let _sessions: Vec<_> = ["s1", "s2"]
            .into_iter()
            .map(|id| {
                r.store.update(cx, |s, cx| {
                    s.open(
                        crate::session::open::SessionRef {
                            key: crate::session::open::SessionKey::new(AGENT, id),
                            cwd: "/w".into(),
                            title: id.into(),
                        },
                        cx,
                    )
                })
            })
            .collect();
        open(cx, &r, Some(link('A')));
        press_join(cx, &r);
        assert_eq!(stage(cx, &r), JoinStage::ConfirmRestart { sessions: 2 });
        r.store.read_with(cx, |s, _| match &s.configs[0].endpoint {
            Endpoint::Process { command } => assert_eq!(command, "qmtcode --acp"),
            other => panic!("a process agent, not {other:?}"),
        });
        // Declined: back to the link, nothing restarted.
        r.store.update(cx, |s, cx| s.cancel_join_restart(cx));
        assert_eq!(stage(cx, &r), JoinStage::Editing);
        press_join(cx, &r);
        r.store.update(cx, |s, cx| s.confirm_join_restart(cx));
        cx.run_until_parked();
        assert_eq!(stage(cx, &r), JoinStage::Restarting);
        r.store.read_with(cx, |s, _| match &s.configs[0].endpoint {
            Endpoint::Process { command } => assert_eq!(command, "qmtcode --acp --mesh"),
            other => panic!("a process agent, not {other:?}"),
        });
    }

    #[gpui_kit::test]
    fn an_unreachable_inviter_keeps_the_link(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        press_join(cx, &r);
        let join = only(&r, "_querymt/mesh/join");
        refuse(&r, &join, "dial failed", Some("inviter_unreachable"));
        cx.run_until_parked();
        assert_eq!(
            stage(cx, &r),
            JoinStage::Failed(JoinFailure::InviterUnreachable)
        );
        r.store.read_with(cx, |s, _| {
            assert_eq!(s.join_flow().unwrap().text, link('A'));
        });
        assert!(JoinFailure::InviterUnreachable.retryable());
        // Try again sends the same link.
        r.store.update(cx, |s, cx| s.retry_join(cx));
        cx.run_until_parked();
        let again = only(&r, "_querymt/mesh/join");
        assert_eq!(again["params"]["invite"], link('A'));
    }

    #[gpui_kit::test]
    fn a_revoked_invite_offers_no_retry(cx: &mut TestAppContext) {
        for reason in ["invite_revoked", "invite_consumed"] {
            let r = previewing(cx);
            open(cx, &r, None);
            preview_answered(cx, &r, &link('A'), studio());
            press_join(cx, &r);
            let join = only(&r, "_querymt/mesh/join");
            refuse(&r, &join, "no", Some(reason));
            cx.run_until_parked();
            let JoinStage::Failed(failure) = stage(cx, &r) else {
                panic!("failed");
            };
            assert_eq!(failure, JoinFailure::InviteInvalid);
            assert!(!failure.retryable());
            assert!(
                !can_join(cx, &r),
                "{reason}: the same link is not offered again"
            );
            press_join(cx, &r);
            r.store.update(cx, |s, cx| s.retry_join(cx));
            cx.run_until_parked();
            assert!(
                r.requests.try_recv().is_err(),
                "{reason}: no second join is sent"
            );

            // A replacement invite can still be joined.
            preview_answered(cx, &r, &link('B'), studio());
            assert_eq!(stage(cx, &r), JoinStage::Editing);
            assert!(can_join(cx, &r), "{reason}: another link is welcome");
        }
    }

    #[gpui_kit::test]
    fn an_older_agent_is_read_by_its_message(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        press_join(cx, &r);
        let join = only(&r, "_querymt/mesh/join");
        refuse(&r, &join, "something odd", None);
        cx.run_until_parked();
        assert_eq!(
            stage(cx, &r),
            JoinStage::Failed(JoinFailure::Other("something odd".into()))
        );
        press_join(cx, &r);
        let join = only(&r, "_querymt/mesh/join");
        refuse(&r, &join, "mesh is off", Some("mesh_not_running"));
        cx.run_until_parked();
        assert_eq!(
            stage(cx, &r),
            JoinStage::Failed(JoinFailure::MeshNotRunning)
        );
    }

    #[gpui_kit::test]
    fn a_silent_inviter_times_out_after_45_seconds(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        press_join(cx, &r);
        let _join = only(&r, "_querymt/mesh/join");
        cx.executor()
            .advance_clock(JOIN_TIMEOUT - Duration::from_secs(1));
        cx.run_until_parked();
        assert_eq!(stage(cx, &r), JoinStage::Connecting);
        cx.executor().advance_clock(Duration::from_secs(2));
        cx.run_until_parked();
        assert_eq!(stage(cx, &r), JoinStage::Failed(JoinFailure::TimedOut));
        assert!(JoinFailure::TimedOut.retryable());
        r.store.read_with(cx, |s, _| {
            assert_eq!(s.join_flow().unwrap().text, link('A'), "the link is kept");
        });
    }

    #[gpui_kit::test]
    fn a_link_during_a_join_waits(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        press_join(cx, &r);
        let join = only(&r, "_querymt/mesh/join");
        open(cx, &r, Some(link('B')));
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let flow = s.join_flow().unwrap();
            assert_eq!(flow.text, link('A'), "the running join is not touched");
            assert_eq!(flow.pending_link.as_deref(), Some(link('B').as_str()));
        });
        assert_eq!(stage(cx, &r), JoinStage::Connecting);
        assert!(
            r.requests.try_recv().is_err(),
            "nothing sent for the new link"
        );
        reply(
            &r,
            &join,
            json!({ "joined": true, "mesh_name": "studio.local" }),
        );
        cx.run_until_parked();
        let _ = sent(&r);
        // Closing the finished dialog offers the waiting link, joins nothing.
        r.store.update(cx, |s, cx| s.close_join(cx));
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            assert_eq!(s.join_flow().unwrap().text, link('B'));
        });
        assert_eq!(stage(cx, &r), JoinStage::Editing);
        assert!(sent(&r).iter().all(|m| m["method"] != "_querymt/mesh/join"));
    }

    #[gpui_kit::test]
    fn a_second_link_is_offered_not_applied(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        open(cx, &r, Some(link('B')));
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let flow = s.join_flow().unwrap();
            assert_eq!(flow.text, link('A'), "A is still the link");
            assert_eq!(flow.pending_link.as_deref(), Some(link('B').as_str()));
        });
        assert!(sent(&r).is_empty(), "nothing is joined or checked");
        // Choosing B replaces A and previews it.
        r.store.update(cx, |s, cx| s.use_pending_link(cx));
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let flow = s.join_flow().unwrap();
            assert_eq!(flow.text, link('B'));
            assert!(flow.pending_link.is_none());
        });
        assert_eq!(
            only(&r, "_querymt/mesh/inspectInvite")["params"]["invite"],
            link('B')
        );
    }

    #[gpui_kit::test]
    fn peers_appear_after_the_join(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        press_join(cx, &r);
        let join = only(&r, "_querymt/mesh/join");
        reply(
            &r,
            &join,
            json!({ "joined": true, "mesh_name": "studio.local" }),
        );
        cx.run_until_parked();
        // The agent says so too: the answer and the notification share the
        // re-read.
        let generation = r
            .store
            .read_with(cx, |s, _| s.runtime(AGENT).unwrap().connection.generation);
        r.store.update(cx, |s, cx| {
            s.on_incoming(
                AGENT,
                generation,
                crate::rpc::Incoming::Notification {
                    method: "querymt/mesh/joined".into(),
                    params: json!({}),
                },
                cx,
            )
        });
        cx.run_until_parked();
        cx.executor().advance_clock(Duration::from_millis(300));
        cx.run_until_parked();
        let status = only_first(&r, "_querymt/mesh/status");
        reply(&r, &status, json!({ "enabled": true }));
        cx.run_until_parked();
        let nodes = only_first(&r, "_querymt/mesh/nodes");
        reply(
            &r,
            &nodes,
            json!({ "nodes": [
                { "id": "p1", "label": "thor" }, { "id": "p2", "label": "odin" }
            ]}),
        );
        cx.run_until_parked();
        let invites = only_first(&r, "_querymt/mesh/listInvites");
        reply(&r, &invites, json!({ "invites": [] }));
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let labels: Vec<_> = s
                .runtime(AGENT)
                .unwrap()
                .mesh_state
                .mesh_nodes
                .iter()
                .map(|n| n.label.clone())
                .collect();
            assert_eq!(labels, ["odin", "thor"]);
        });
    }

    /// A mesh whose name is no name (its host could not read its own) is
    /// called by the machine that invited, on the Mesh page and in the
    /// dialog; that machine by its short ID while it has no name either.
    #[gpui_kit::test]
    fn a_mesh_without_a_name_is_called_by_its_inviter(cx: &mut TestAppContext) {
        const PEER: &str = "12D3KooWExamplePeerIdForTests000000000000000000002";
        let r = rig(cx, "qmtcode --acp --mesh", &[INSPECT], true);
        open(cx, &r, Some(link('A')));
        cx.run_until_parked();
        for (label, mesh_name, expected) in [
            ("studio", "unknown", "studio"),
            ("studio", "", "studio"),
            ("unknown", "unknown", "12D3KooWExam\u{2026}00000002"),
            ("unknown", "home", "home"),
        ] {
            r.store.update(cx, |s, _| {
                let mesh = &mut s.runtime_mut_for_test(AGENT).mesh_state;
                mesh.mesh_nodes = vec![crate::store::MeshNode {
                    id: PEER.into(),
                    label: label.into(),
                    active_sessions: 0,
                    capabilities: Vec::new(),
                    transport: String::new(),
                }];
                mesh.mesh = Some(crate::store::MeshStatus {
                    enabled: true,
                    scopes: vec![crate::store::MeshScope {
                        kind: "iroh".into(),
                        id: format!("{PEER}:{mesh_name}"),
                        name: Some(mesh_name.into()),
                        role: Some("member".into()),
                    }],
                    ..Default::default()
                });
                let flow = s.join.as_mut().expect("a join flow");
                flow.preview = Preview::Ready(super::InvitePreview::parse(&json!({
                    "mesh_name": mesh_name, "inviter_peer_id": PEER
                })));
            });
            r.store.read_with(cx, |s, _| {
                assert_eq!(s.joined_meshes(AGENT)[0].1, expected);
                let flow = s.join_flow().unwrap();
                assert_eq!(flow.inviter_name(s.runtime(AGENT)), expected);
            });
        }
    }

    /// The first pending request, which must be `method`.
    fn only_first(r: &Rig, method: &str) -> Value {
        let request: Value =
            serde_json::from_str(&r.requests.try_recv().expect("a request")).unwrap();
        assert_eq!(request["method"], method);
        request
    }

    #[gpui_kit::test]
    fn leaving_sends_the_mesh_id_and_rereads(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp --mesh", &[LEAVE], true);
        r.store.update(cx, |s, _| {
            s.runtime_mut_for_test(AGENT).mesh_state.mesh = Some(crate::store::MeshStatus {
                enabled: true,
                scopes: vec![
                    crate::store::MeshScope {
                        kind: "iroh".into(),
                        id: "mesh-1".into(),
                        name: Some("studio".into()),
                        role: Some("member".into()),
                    },
                    // As the agent lists them: a mesh it hosts (created by
                    // an invite) or both hosts and joined is an iroh scope.
                    crate::store::MeshScope {
                        kind: "iroh".into(),
                        id: "own".into(),
                        name: None,
                        role: Some("host".into()),
                    },
                    crate::store::MeshScope {
                        kind: "iroh".into(),
                        id: "both".into(),
                        name: None,
                        role: Some("both".into()),
                    },
                    crate::store::MeshScope {
                        kind: "lan".into(),
                        id: "lan".into(),
                        name: None,
                        role: None,
                    },
                ],
                ..Default::default()
            });
        });
        assert_eq!(
            r.store.read_with(cx, |s, _| s.joined_meshes(AGENT)),
            [("mesh-1".to_owned(), "studio".to_owned())],
            "only joined meshes can be left"
        );
        r.store
            .update(cx, |s, cx| s.leave_mesh(AGENT, "mesh-1", true, cx));
        cx.run_until_parked();
        let leave = only(&r, "_querymt/mesh/leave");
        assert_eq!(
            leave["params"],
            json!({ "mesh_id": "mesh-1" }),
            "an agent that cannot forget is not asked to"
        );
        reply(&r, &leave, json!({ "left": true }));
        // The agent's own announcement of the leave arrives too.
        let generation = r
            .store
            .read_with(cx, |s, _| s.runtime(AGENT).unwrap().connection.generation);
        r.store.update(cx, |s, cx| {
            s.on_incoming(
                AGENT,
                generation,
                crate::rpc::Incoming::Notification {
                    method: "_querymt/mesh/left".into(),
                    params: json!({ "peer_id": "me", "mesh_id": "mesh-1" }),
                },
                cx,
            )
        });
        cx.run_until_parked();
        cx.executor()
            .advance_clock(super::super::mesh_live::MESH_DEBOUNCE);
        cx.run_until_parked();
        let reads = sent(&r);
        assert_eq!(reads[0]["method"], "_querymt/mesh/status", "re-read");
        assert_eq!(
            reads
                .iter()
                .filter(|m| m["method"] == "_querymt/mesh/status")
                .count(),
            1,
            "the reply and the notification share one re-read: {reads:?}"
        );
    }

    #[gpui_kit::test]
    fn a_failed_leave_keeps_the_mesh_and_says_why(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp --mesh", &[LEAVE], true);
        r.store
            .update(cx, |s, cx| s.leave_mesh(AGENT, "mesh-1", false, cx));
        cx.run_until_parked();
        let leave = only(&r, "_querymt/mesh/leave");
        refuse(&r, &leave, "not allowed", None);
        cx.run_until_parked();
        assert!(sent(&r).is_empty(), "no re-read");
        r.store.read_with(cx, |s, _| {
            assert!(s.runtime(AGENT).unwrap().action_error.is_some());
        });
    }

    #[gpui_kit::test]
    fn no_leave_without_the_capability(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp --mesh", &[INSPECT], true);
        assert!(!r.store.read_with(cx, |s, _| s.can_leave_mesh(AGENT)));
        r.store
            .update(cx, |s, cx| s.leave_mesh(AGENT, "mesh-1", false, cx));
        cx.run_until_parked();
        assert!(sent(&r).is_empty(), "an older agent is not asked");
    }

    #[gpui_kit::test]
    fn leaving_and_forgetting_drops_the_forgotten_machines_at_once(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp --mesh", &[LEAVE], true);
        r.store.update(cx, |s, _| {
            let rt = s.runtime_mut_for_test(AGENT);
            rt.connection.capabilities = Some(json!({
                "methods": [LEAVE],
                "features": { "mesh": true, "mesh_leave_forget": true }
            }));
            rt.mesh_state.managed_peers = vec!["only-a".into(), "shared".into()];
            rt.mesh_state
                .sharing
                .insert("only-a".into(), Default::default());
        });
        assert!(r.store.read_with(cx, |s, _| s.can_forget_on_leave(AGENT)));
        r.store
            .update(cx, |s, cx| s.leave_mesh(AGENT, "mesh-1", true, cx));
        cx.run_until_parked();
        let leave = only(&r, "_querymt/mesh/leave");
        assert_eq!(
            leave["params"],
            json!({ "mesh_id": "mesh-1", "forget_peers": true })
        );
        reply(
            &r,
            &leave,
            json!({ "left": true, "forgotten_peers": ["only-a"] }),
        );
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let rt = s.runtime(AGENT).unwrap();
            assert_eq!(
                rt.mesh_state.managed_peers,
                ["shared"],
                "no offline row is left"
            );
            assert!(!rt.mesh_state.sharing.contains_key("only-a"));
        });
        cx.executor()
            .advance_clock(super::super::mesh_live::MESH_DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(sent(&r)[0]["method"], "_querymt/mesh/status", "re-read");
    }

    #[gpui_kit::test]
    fn a_preview_past_its_deadline_blocks_join(cx: &mut TestAppContext) {
        let now = crate::util::now_ms() / 1000.0;
        let r = previewing(cx);
        open(cx, &r, None);
        let mut past = studio();
        past["expires_at"] = json!(now - 1.0);
        preview_answered(cx, &r, &link('A'), past);
        assert!(
            !can_join(cx, &r),
            "the agent said not expired, but the deadline passed"
        );
        press_join(cx, &r);
        assert!(r.requests.try_recv().is_err());

        let mut later = studio();
        later["expires_at"] = json!(now + 3600.0);
        preview_answered(cx, &r, &link('B'), later);
        assert!(can_join(cx, &r));
    }

    /// The previewed invite of the open dialog runs out now.
    fn run_out(cx: &mut TestAppContext, r: &Rig, stage: JoinStage) {
        r.store.update(cx, |s, _| {
            let flow = s.join.as_mut().unwrap();
            flow.stage = stage;
            if let Preview::Ready(p) = &mut flow.preview {
                p.expires_at = 1.0;
            }
        });
    }

    #[gpui_kit::test]
    fn an_invite_that_runs_out_while_waiting_is_not_sent(cx: &mut TestAppContext) {
        // While the restart is being confirmed.
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        run_out(cx, &r, JoinStage::ConfirmRestart { sessions: 1 });
        r.store.update(cx, |s, cx| s.confirm_join_restart(cx));
        assert_eq!(stage(cx, &r), JoinStage::Failed(JoinFailure::InviteExpired));

        // While the agent restarted with mesh.
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        run_out(cx, &r, JoinStage::Restarting);
        r.store
            .update(cx, |s, cx| s.join_after_connect(AGENT, None, cx));
        cx.run_until_parked();
        assert_eq!(stage(cx, &r), JoinStage::Failed(JoinFailure::InviteExpired));
        assert!(r.requests.try_recv().is_err(), "no join is sent");
    }

    #[gpui_kit::test]
    fn a_third_link_waits_its_turn(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, None);
        preview_answered(cx, &r, &link('A'), studio());
        open(cx, &r, Some(link('B')));
        open(cx, &r, Some(link('C')));
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let flow = s.join_flow().unwrap();
            assert_eq!(
                flow.pending_link.as_deref(),
                Some(link('B').as_str()),
                "not replaced"
            );
            assert_eq!(s.waiting_links, [link('C')]);
        });
        // B is declined: C is offered next.
        r.store.update(cx, |s, cx| s.keep_current_link(cx));
        r.store.read_with(cx, |s, _| {
            let flow = s.join_flow().unwrap();
            assert_eq!(flow.text, link('A'));
            assert_eq!(flow.pending_link.as_deref(), Some(link('C').as_str()));
            assert!(s.waiting_links.is_empty());
        });
        assert!(sent(&r).is_empty(), "nothing is joined or checked");
    }

    #[gpui_kit::test]
    fn links_before_any_agent_are_offered_one_at_a_time(cx: &mut TestAppContext) {
        let r = previewing(cx);
        r.store.update(cx, |s, cx| {
            s.waiting_links = vec![link('A'), link('B'), link('C')];
            s.join_after_connect(AGENT, None, cx);
        });
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let flow = s.join_flow().unwrap();
            assert_eq!(flow.text, link('A'));
            assert_eq!(flow.pending_link.as_deref(), Some(link('B').as_str()));
            assert_eq!(s.waiting_links, [link('C')], "C is kept, not dropped");
        });
    }

    #[gpui_kit::test]
    fn a_reconnect_does_not_hold_back_mesh_refreshes(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp --mesh", &[LEAVE], true);
        r.store
            .update(cx, |s, cx| s.on_mesh_membership_changed(AGENT, cx));
        // What a reconnect does to the old connection's debounce.
        r.store.update(cx, |s, _| {
            let rt = s.runtime_mut_for_test(AGENT);
            rt.connection.tasks.clear();
            rt.connection.generation += 1;
        });
        r.store
            .update(cx, |s, cx| s.on_mesh_membership_changed(AGENT, cx));
        cx.executor()
            .advance_clock(super::super::mesh_live::MESH_DEBOUNCE);
        cx.run_until_parked();
        assert_eq!(
            sent(&r).first().map(|m| m["method"].clone()),
            Some(json!("_querymt/mesh/status")),
            "the new connection re-reads"
        );
    }

    #[gpui_kit::test]
    fn sharing_that_could_not_be_forgotten_is_reported(cx: &mut TestAppContext) {
        let r = rig(cx, "qmtcode --acp --mesh", &[LEAVE], true);
        r.store.update(cx, |s, _| {
            let rt = s.runtime_mut_for_test(AGENT);
            rt.connection.capabilities = Some(json!({
                "methods": [LEAVE],
                "features": { "mesh": true, "mesh_leave_forget": true }
            }));
            rt.mesh_state.managed_peers = vec!["only-a".into()];
        });
        r.store
            .update(cx, |s, cx| s.leave_mesh(AGENT, "mesh-1", true, cx));
        cx.run_until_parked();
        let leave = only(&r, "_querymt/mesh/leave");
        reply(
            &r,
            &leave,
            json!({ "left": true, "forgotten_peers": [], "failed_peers": ["only-a"] }),
        );
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let rt = s.runtime(AGENT).unwrap();
            assert_eq!(
                rt.mesh_state.managed_peers,
                ["only-a"],
                "its sharing is still saved"
            );
            assert!(
                rt.action_error
                    .as_deref()
                    .is_some_and(|e| e.contains("could not be forgotten")),
                "{:?}",
                rt.action_error
            );
        });
    }

    #[gpui_kit::test]
    fn an_unknown_qmt_link_is_reported(cx: &mut TestAppContext) {
        let r = previewing(cx);
        open(cx, &r, Some("qmt://something/else".into()));
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            assert_eq!(s.join_flow().unwrap().text, "qmt://something/else");
        });
        assert_eq!(
            preview(cx, &r),
            Preview::Rejected("This is not a QueryMT invite link.".into())
        );
        assert!(!can_join(cx, &r));
        // Not passed to the agent, not even for a preview.
        cx.executor().advance_clock(INSPECT_DEBOUNCE);
        cx.run_until_parked();
        assert!(sent(&r).is_empty());
    }

    #[gpui_kit::test]
    fn a_link_before_any_agent_waits_for_one(cx: &mut TestAppContext) {
        let r = previewing(cx);
        r.store.update(cx, |s, _| {
            s.runtime_mut_for_test(AGENT).connection.state = ConnState::Connecting;
        });
        open(cx, &r, Some(link('A')));
        assert!(r.store.read_with(cx, |s, _| s.join_flow().is_none()));
        // A second link before the agent: it waits in the dialog as the next.
        open(cx, &r, Some(link('B')));
        r.store.update(cx, |s, cx| {
            s.runtime_mut_for_test(AGENT).connection.state = ConnState::Connected;
            s.join_after_connect(AGENT, None, cx);
        });
        cx.run_until_parked();
        r.store.read_with(cx, |s, _| {
            let flow = s.join_flow().unwrap();
            assert_eq!(flow.text, link('A'));
            assert_eq!(flow.pending_link.as_deref(), Some(link('B').as_str()));
        });
        assert_eq!(stage(cx, &r), JoinStage::Editing, "offered, not joined");
    }
}
