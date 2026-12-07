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

use super::AgentsStore;

/// What an invite link starts with; a bare token is accepted too.
pub const LINK_PREFIX: &str = "qmt://mesh/join/";
/// The agent's methods, as `querymt/capabilities` lists them.
pub const INSPECT: &str = "querymt/mesh/inspectInvite";

/// How long the inviter gets to answer a join.
const JOIN_TIMEOUT: Duration = Duration::from_secs(45);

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
    TimedOut,
    Other(String),
}

impl JoinFailure {
    /// Whether the same link may be tried again.
    pub fn retryable(&self) -> bool {
        !matches!(self, Self::InviteInvalid | Self::InviteExpired)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub enum JoinStage {
    Editing,
    /// Mesh is off and sessions are open: the restart is asked first
    /// (native only: the browser starts no processes).
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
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

impl JoinFlow {
    /// The inviter as the dialog names it: the mesh name (an invite carries
    /// its inviter's host name unless it was named otherwise), else the ID.
    pub fn inviter_name(&self) -> String {
        match &self.preview {
            Preview::Ready(p) => p
                .mesh_name
                .clone()
                .filter(|n| !n.is_empty())
                .unwrap_or_else(|| crate::util::short_peer(&p.inviter)),
            _ => "the inviter".to_owned(),
        }
    }

    /// `Join` may be pressed: the link is acceptable and nothing runs.
    pub fn can_join(&self) -> bool {
        matches!(self.stage, JoinStage::Editing | JoinStage::Failed(_))
            && match &self.preview {
                Preview::Blind => true,
                Preview::Ready(p) => !p.expired && !p.already_joined,
                _ => false,
            }
    }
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
                    self.set_join_text(link, cx);
                } else {
                    flow.pending_link = Some(link);
                    cx.notify();
                }
            }
            return;
        }
        let Some(agent) = self.primary_agent() else {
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
        });
        if let Some(link) = link {
            self.set_join_text(link, cx);
        }
        cx.notify();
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
        cx.notify();
        true
    }

    /// The link field changed: check what it holds.
    pub fn set_join_text(&mut self, text: String, cx: &mut Context<Self>) {
        let Some(flow) = &mut self.join else {
            return;
        };
        if flow.text == text {
            return;
        }
        if matches!(flow.stage, JoinStage::Connecting | JoinStage::Restarting) {
            return;
        }
        flow.text = text.clone();
        flow.stage = JoinStage::Editing;
        let trimmed = text.trim().to_owned();
        if trimmed.is_empty() {
            flow.preview = Preview::Idle;
        } else if !looks_like_invite(&trimmed) {
            flow.preview = Preview::Rejected("This is not a QueryMT invite link.".into());
        } else {
            let agent = flow.agent.clone();
            if self.join_supports(&agent, INSPECT) {
                self.inspect_join(agent, trimmed, cx);
            } else if let Some(flow) = &mut self.join {
                flow.preview = Preview::Blind;
            }
        }
        cx.notify();
    }

    fn inspect_join(&mut self, agent: String, text: String, cx: &mut Context<Self>) {
        let Some(rpc) = self.runtime.get(&agent).and_then(|rt| rt.rpc.clone()) else {
            return;
        };
        if let Some(flow) = &mut self.join {
            flow.preview = Preview::Checking;
        }
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request("_querymt/mesh/inspectInvite", json!({ "invite": text }))
                .await;
            let _ = this.update(cx, |s, cx| {
                let Some(flow) = &mut s.join else {
                    return;
                };
                // The field moved on meanwhile: this answer is for old text.
                if flow.text.trim() != text {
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
        ) {
            #[cfg(not(target_family = "wasm"))]
            self.begin_join_restart(cx);
        }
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
        if let Some(flow) = &mut self.join {
            flow.restarted = true;
        }
        self.set_join_stage(JoinStage::Restarting, cx);
        self.set_mesh_enabled(&agent, true, cx);
    }

    /// The agent is connected again and knows what it can do (called at the
    /// end of connecting): a join that waited for the restart goes on.
    pub(super) fn join_after_connect(&mut self, id: &str, cx: &mut Context<Self>) {
        let waiting = self
            .join
            .as_ref()
            .is_some_and(|f| f.agent == id && f.stage == JoinStage::Restarting);
        if !waiting {
            return;
        }
        if self.runtime.get(id).is_some_and(|rt| rt.feature("mesh")) {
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
            // The restart itself failed: start the agent again.
            let agent = flow.agent.clone();
            self.connect(&agent, cx);
            return;
        }
        self.start_join(cx);
    }

    fn send_join(&mut self, cx: &mut Context<Self>) {
        let Some(flow) = &mut self.join else {
            return;
        };
        let agent = flow.agent.clone();
        let text = flow.text.trim().to_owned();
        let Some(rpc) = self.runtime.get(&agent).and_then(|rt| rt.rpc.clone()) else {
            flow.stage =
                JoinStage::Failed(JoinFailure::Other("The agent is not connected.".into()));
            cx.notify();
            return;
        };
        flow.attempt += 1;
        let attempt = flow.attempt;
        flow.stage = JoinStage::Connecting;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = rpc
                .request("_querymt/mesh/join", json!({ "invite": text }))
                .await;
            let _ = this.update(cx, |s, cx| s.join_answered(attempt, result, cx));
        })
        .detach();
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(JOIN_TIMEOUT).await;
            let _ = this.update(cx, |s, cx| {
                s.join_failed(attempt, JoinFailure::TimedOut, cx);
            });
        })
        .detach();
    }

    fn join_answered(
        &mut self,
        attempt: u64,
        result: Result<Value, String>,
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
                // The peers of the new mesh: no waiting for a notification.
                self.refresh_extras(&agent, cx);
            }
            Err(message) => {
                self.join_failed(attempt, classify(&message), cx);
            }
        }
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
    // Not `super::*`: that would bring the kit's `test` macro over `#[test]`.
    use super::{JoinFailure, LINK_PREFIX, classify, looks_like_invite};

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
}
