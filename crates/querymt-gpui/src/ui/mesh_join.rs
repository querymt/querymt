//! The Join dialog: one field for an invite link, a preview of what it
//! opens, the steps of joining, and what to do next (OpenSpec change
//! `redesign-gpui-mesh-page`). A projection of the store's `JoinFlow`: the
//! dialog holds no state of its own beyond the text field.

use gpui_kit::assets::IconName;
use gpui_kit::component::h_flex;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use self::cards::JoinView;
use super::agents::modal_scrim;
use super::{Page, QmtApp, kit};
use crate::store::mesh_join::{JoinFailure, JoinStage};
use crate::theme::{Palette, palette};

mod cards;

/// Typing or pasting in the field feeds the store's flow; Enter joins.
pub(super) fn subscribe(
    input: &Entity<InputState>,
    window: &mut Window,
    cx: &mut Context<QmtApp>,
) -> Subscription {
    cx.subscribe_in(
        input,
        window,
        |this, input, ev: &InputEvent, _, cx| match ev {
            InputEvent::Change => {
                let text = input.read(cx).value().to_string();
                this.mesh.join_seen.clone_from(&text);
                this.store.update(cx, |s, cx| s.set_join_text(text, cx));
            }
            InputEvent::PressEnter { .. } => this.store.update(cx, |s, cx| s.start_join(cx)),
            _ => {}
        },
    )
}

#[derive(Clone, Copy, PartialEq)]
enum Step {
    Done,
    Active,
    Todo,
}

fn step_row(id: &'static str, label: String, step: Step, p: &Palette) -> Div {
    h_flex()
        .gap_2p5()
        .h(px(24.))
        .child(match step {
            Step::Done => kit::icon(IconName::CircleCheck, 16., p.success).into_any_element(),
            Step::Active => kit::spinner(id, 16., p.accent).into_any_element(),
            Step::Todo => div()
                .size(px(16.))
                .flex()
                .items_center()
                .justify_center()
                .child(kit::dot(p.dim).size(px(6.)))
                .into_any_element(),
        })
        .child(
            div()
                .text_sm()
                .when(step == Step::Todo, |el| el.text_color(p.dim))
                .when(step == Step::Done, |el| el.text_color(p.muted))
                .child(label),
        )
}

fn failure_text(failure: &JoinFailure, name: &str) -> String {
    match failure {
        JoinFailure::InviterUnreachable => {
            format!("{name} could not be reached. Check that it is online, then try again.")
        }
        JoinFailure::InviteInvalid => {
            format!("This invite is no longer valid. Ask {name} for a new one.")
        }
        JoinFailure::InviteExpired => {
            format!("This invite expired. Ask {name} for a new one.")
        }
        JoinFailure::TimedOut => {
            format!("{name} did not answer. Check that it is online, then try again.")
        }
        JoinFailure::MeshNotRunning => {
            "Mesh is not running on this agent. Turn it on, then try again.".to_string()
        }
        JoinFailure::Other(message) => message.clone(),
    }
}

fn cancel_button(cx: &mut Context<QmtApp>) -> impl IntoElement {
    kit::button("join-cancel")
        .label("Cancel")
        .on_click(cx.listener(|this, _, _, cx| {
            this.close_join_dialog(cx);
        }))
}

impl QmtApp {
    /// Whether the Join dialog is open.
    pub(super) fn join_open(&self, cx: &App) -> bool {
        self.store.read(cx).join_flow().is_some()
    }

    /// Escape: close the dialog. Whether it was open.
    pub(super) fn close_join_dialog(&mut self, cx: &mut Context<Self>) -> bool {
        // The restart question is the top layer: Escape answers "no" and
        // the dialog stays with its link.
        let confirming = self
            .store
            .read(cx)
            .join_flow()
            .is_some_and(|f| matches!(f.stage, JoinStage::ConfirmRestart { .. }));
        if confirming {
            self.store.update(cx, |s, cx| s.cancel_join_restart(cx));
            return true;
        }
        self.store.update(cx, |s, cx| s.close_join(cx))
    }

    /// Open the dialog from a button of the app: a link on the clipboard is
    /// offered in the field, never joined.
    pub(super) fn open_join_dialog(&mut self, cx: &mut Context<Self>) {
        let clipboard = cx
            .read_from_clipboard()
            .and_then(|item| item.text())
            .filter(|text| crate::store::mesh_join::looks_like_invite(text));
        self.store.update(cx, |s, cx| s.open_join(clipboard, cx));
    }

    /// The step after a join: the inviting machine's sheet on the Mesh page,
    /// with its sessions listed when asked.
    fn join_next(&mut self, show_sessions: bool, cx: &mut Context<Self>) {
        let Some(flow) = self.store.read(cx).join_flow() else {
            return;
        };
        let agent = flow.agent.clone();
        let inviter = match &flow.stage {
            JoinStage::Joined(j) => j.inviter.clone(),
            _ => String::new(),
        };
        self.store.update(cx, |s, cx| {
            s.close_join(cx);
            if show_sessions && !inviter.is_empty() {
                s.set_show_remote_sessions(true, cx);
                s.set_remote_session_peer(&inviter, true, cx);
            }
            if !inviter.is_empty() {
                s.load_peer_sharing(&agent, &inviter, cx);
            }
        });
        self.go(Page::Mesh, cx);
        // The Mesh page shows the primary agent: open the inviter only on the
        // agent that joined, never on another one's machine list.
        let same_agent = self.store.read(cx).primary_agent_id() == Some(agent.as_str());
        if !inviter.is_empty() && same_agent {
            self.mesh.sharing.open_machine(&inviter);
        }
        cx.notify();
    }

    pub(super) fn render_join_dialog(
        &mut self,
        radii: Corners<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // The field follows the flow (a link that arrived from elsewhere).
        // Setting it needs `&mut App`, so it happens before the flow is
        // read for the rest of the dialog.
        let flow = self.store.read(cx).join_flow()?;
        if self.mesh.join_seen != flow.text {
            self.mesh.join_seen.clone_from(&flow.text);
            let value = SharedString::from(flow.text.clone());
            self.mesh
                .join_input
                .update(cx, |s, cx| s.set_value(value, window, cx));
        }

        let p = *palette(cx);
        let v = JoinView::read(self.store.read(cx))?;
        let card = self.modal_card(&p).w(px(500.));
        let card = match &v.stage {
            JoinStage::ConfirmRestart { sessions } => {
                cards::confirm_restart_card(card, &v, *sessions, &p, cx)
            }
            JoinStage::Restarting | JoinStage::Connecting | JoinStage::Joined(_) => {
                cards::progress_card(card, &v, &p, cx)
            }
            JoinStage::Editing | JoinStage::Failed(_) => {
                cards::editing_card(card, &v, &self.mesh.join_input, &p, cx)
            }
        };
        Some(self.centered(modal_scrim("scrim-join", radii, &p), card, cx))
    }
}

#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, AppContext as _, ClipboardItem, Entity, TestAppContext};
    use serde_json::{Value, json};

    use super::super::{Page, QmtApp};
    use crate::store::MeshStatus;
    use crate::store::mesh_join::{JoinStage, LINK_PREFIX};

    const PEER: &str = "peer-a-id";

    struct Rig {
        handle: AnyWindowHandle,
        app: Entity<QmtApp>,
        rpc: std::rc::Rc<crate::rpc::RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    fn link() -> String {
        format!("{LINK_PREFIX}{}", "A".repeat(48))
    }

    /// The Sessions page of a mesh-on agent that can preview invites.
    fn rig(cx: &mut TestAppContext) -> Rig {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let rt = store.runtime_mut_for_test("test-agent");
        rt.connection.state = crate::store::ConnState::Connected;
        rt.connection.capabilities = Some(json!({
            "features": { "mesh": true },
            "methods": [crate::store::mesh_join::INSPECT],
        }));
        rt.mesh_state.mesh = Some(MeshStatus {
            enabled: true,
            hostname: Some("studio.local".into()),
            ..Default::default()
        });
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| store);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.go(Page::Sessions, cx));
            window.render_frame(cx);
        })
        .unwrap();
        Rig {
            handle,
            app,
            rpc,
            requests,
        }
    }

    fn render(cx: &mut TestAppContext, r: &Rig) {
        cx.run_until_parked();
        cx.update_window(r.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    fn drawn(cx: &mut TestAppContext, r: &Rig, id: &'static str) -> bool {
        gpui_kit::VisualTestContext::from_window(r.handle, cx)
            .debug_bounds(id)
            .is_some()
    }

    fn click(cx: &mut TestAppContext, r: &Rig, id: &'static str) {
        let mut vcx = gpui_kit::VisualTestContext::from_window(r.handle, cx);
        let at = vcx
            .debug_bounds(id)
            .unwrap_or_else(|| panic!("{id} is drawn"))
            .center();
        vcx.simulate_click(at, gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|window, cx| window.render_frame(cx));
    }

    fn requests(r: &Rig) -> Vec<Value> {
        std::iter::from_fn(|| r.requests.try_recv().ok())
            .map(|m| serde_json::from_str(&m).unwrap())
            .filter(|m: &Value| {
                m["method"]
                    .as_str()
                    .is_some_and(|m| m.contains("mesh/inspect") || m.contains("mesh/join"))
            })
            .collect()
    }

    fn reply(cx: &mut TestAppContext, r: &Rig, request: &Value, result: Value) {
        r.rpc
            .handle(&json!({ "id": request["id"], "result": result }).to_string());
        render(cx, r);
    }

    fn stage(cx: &mut TestAppContext, r: &Rig) -> Option<JoinStage> {
        cx.update(|cx| {
            r.app
                .read(cx)
                .store
                .read(cx)
                .join_flow()
                .map(|f| f.stage.clone())
        })
    }

    fn preview_reply() -> Value {
        json!({ "mesh_name": "studio.local", "inviter_peer_id": PEER,
                "expires_at": 0, "expired": false, "already_joined": false })
    }

    /// Open the dialog from the clipboard, preview answered.
    fn previewed(cx: &mut TestAppContext) -> Rig {
        let r = rig(cx);
        cx.update(|cx| cx.write_to_clipboard(ClipboardItem::new_string(link())));
        cx.update(|cx| r.app.update(cx, |app, cx| app.open_join_dialog(cx)));
        render(cx, &r);
        let asked = requests(&r);
        assert_eq!(asked.len(), 1);
        assert_eq!(asked[0]["method"], "_querymt/mesh/inspectInvite");
        reply(cx, &r, &asked[0], preview_reply());
        r
    }

    #[gpui_kit::test]
    fn mesh_join_a_clipboard_link_is_offered_not_used(cx: &mut TestAppContext) {
        let r = previewed(cx);
        let text = cx.update(|cx| {
            r.app
                .read(cx)
                .store
                .read(cx)
                .join_flow()
                .map(|f| f.text.clone())
        });
        assert_eq!(
            text.as_deref(),
            Some(link().as_str()),
            "the field holds the link"
        );
        assert!(
            drawn(cx, &r, "join-preview"),
            "mesh name, inviter and expiry"
        );
        assert_eq!(stage(cx, &r), Some(JoinStage::Editing));
        assert!(requests(&r).is_empty(), "no join request has been sent");
    }

    #[gpui_kit::test]
    fn mesh_join_enter_joins_like_the_button(cx: &mut TestAppContext) {
        use gpui_kit::component::input::InputEvent;
        let r = previewed(cx);
        // Enter in the field is the same path as pressing `Join`.
        cx.update(|cx| {
            r.app.update(cx, |app, cx| {
                app.mesh.join_input.update(cx, |_, cx| {
                    cx.emit(InputEvent::PressEnter {
                        secondary: false,
                        shift: false,
                    })
                })
            })
        });
        render(cx, &r);
        assert_eq!(stage(cx, &r), Some(JoinStage::Connecting));
        let sent = requests(&r);
        assert_eq!(sent.len(), 1);
        assert_eq!(sent[0]["method"], "_querymt/mesh/join");
        assert_eq!(sent[0]["params"]["invite"], link());
    }

    #[gpui_kit::test]
    fn mesh_join_escape_answers_the_restart_question_first(cx: &mut TestAppContext) {
        let r = previewed(cx);
        cx.update(|cx| {
            r.app.update(cx, |app, cx| {
                app.store.update(cx, |s, cx| {
                    if let Some(flow) = s.join.as_mut() {
                        flow.stage = JoinStage::ConfirmRestart { sessions: 2 };
                    }
                    cx.notify();
                })
            })
        });
        // The question closes; the dialog stays with its link.
        assert!(cx.update(|cx| r.app.update(cx, |app, cx| app.close_topmost(cx))));
        assert_eq!(stage(cx, &r), Some(JoinStage::Editing));
        // Then the dialog itself.
        assert!(cx.update(|cx| r.app.update(cx, |app, cx| app.close_topmost(cx))));
        assert_eq!(stage(cx, &r), None);
    }

    #[gpui_kit::test]
    fn mesh_join_the_next_step_opens_the_inviter_dialog(cx: &mut TestAppContext) {
        let r = previewed(cx);
        click(cx, &r, "join-submit");
        let join = requests(&r).remove(0);
        reply(
            cx,
            &r,
            &join,
            json!({ "joined": true, "mesh_name": "studio.local", "inviter_peer_id": PEER }),
        );
        assert!(drawn(cx, &r, "join-next-access"));
        assert!(drawn(cx, &r, "join-next-sessions"));
        click(cx, &r, "join-next-access");
        assert_eq!(cx.update(|cx| r.app.read(cx).page), Page::Mesh);
        assert_eq!(
            cx.update(|cx| r.app.read(cx).mesh.sharing.open_for_test()),
            Some(PEER.to_string()),
            "the inviter's dialog is open"
        );
        assert_eq!(stage(cx, &r), None, "the Join dialog is closed");
    }

    /// The web build has no mesh switch (`mesh_switch` unavailable): a pasted
    /// link is previewed and joined as in the native app.
    #[gpui_kit::test]
    fn mesh_join_the_web_build_joins_a_pasted_link(cx: &mut TestAppContext) {
        let r = rig(cx);
        cx.update(|cx| {
            r.app.read(cx).store.clone().update(cx, |s, _| {
                s.mesh_switch = crate::store::mesh_toggle::MeshSwitch::new(false);
            })
        });
        // Pasted, not offered from the clipboard.
        cx.update(|cx| r.app.update(cx, |app, cx| app.open_join_dialog(cx)));
        cx.update(|cx| {
            r.app.update(cx, |app, cx| {
                app.store.update(cx, |s, cx| s.set_join_text(link(), cx))
            })
        });
        cx.executor()
            .advance_clock(crate::store::mesh_join::INSPECT_DEBOUNCE);
        render(cx, &r);
        let asked = requests(&r);
        assert_eq!(asked[0]["method"], "_querymt/mesh/inspectInvite");
        reply(cx, &r, &asked[0], preview_reply());
        assert!(drawn(cx, &r, "join-preview"));
        click(cx, &r, "join-submit");
        let sent = requests(&r);
        assert_eq!(
            sent[0]["method"], "_querymt/mesh/join",
            "no restart in between"
        );
        assert_eq!(stage(cx, &r), Some(JoinStage::Connecting));
    }

    #[gpui_kit::test]
    fn mesh_join_a_failure_keeps_the_link_and_offers_try_again(cx: &mut TestAppContext) {
        let r = previewed(cx);
        click(cx, &r, "join-submit");
        let join = requests(&r).remove(0);
        r.rpc.handle(
            &json!({ "id": join["id"], "error": { "code": -32000, "message": "dial failed",
                "data": { "reason": "inviter_unreachable" } } })
            .to_string(),
        );
        render(cx, &r);
        assert!(drawn(cx, &r, "join-failure"));
        assert!(drawn(cx, &r, "join-submit"), "Try again is the same button");
        click(cx, &r, "join-submit");
        assert_eq!(requests(&r)[0]["params"]["invite"], link());
    }
}
