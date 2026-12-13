//! The Join dialog: one field for an invite link, a preview of what it
//! opens, the steps of joining, and what to do next (OpenSpec change
//! `redesign-gpui-mesh-page`). A projection of the store's `JoinFlow`: the
//! dialog holds no state of its own beyond the text field.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{Disableable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agents::modal_scrim;
use super::mesh::{expires_label, findable_button};
use super::{Page, QmtApp, kit};
use crate::store::mesh_join::{JoinFailure, JoinStage, Preview};
use crate::theme::{Palette, palette};
use crate::util::short_peer;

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

    #[expect(
        clippy::too_many_lines,
        reason = "split pending: finish-gpui-restructure"
    )]
    pub(super) fn render_join_dialog(
        &mut self,
        radii: Corners<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // The field follows the flow (a link that arrived from elsewhere).
        // Setting it needs `&mut App`, so it happens before the flow is
        // borrowed for the rest of the dialog.
        let flow = self.store.read(cx).join_flow()?;
        if self.mesh.join_seen != flow.text {
            self.mesh.join_seen.clone_from(&flow.text);
            let value = SharedString::from(flow.text.clone());
            self.mesh
                .join_input
                .update(cx, |s, cx| s.set_value(value, window, cx));
        }

        let p = *palette(cx);
        let store = self.store.read(cx);
        let flow = store.join_flow()?;
        let (agent, text) = (flow.agent.as_str(), flow.text.as_str());
        let (preview, stage) = (&flow.preview, &flow.stage);
        let inviter_name = flow.inviter_name();
        let restarted = flow.restarted;
        let pending_link = flow.pending_link.as_deref();
        let can_join = flow.can_join();
        let agent_name = store.config(agent).map_or("the agent", |c| c.name.as_str());
        let rt = store.runtime(agent);
        let mesh_on = rt.is_some_and(|rt| rt.feature("mesh"));
        // Only the bundled agent restarts with mesh from here (never in the
        // browser, which starts no processes).
        #[cfg(not(target_family = "wasm"))]
        let can_restart = store.mesh_switch_state(agent) == Some(false);
        #[cfg(target_family = "wasm")]
        let can_restart = false;
        let hostname = rt
            .and_then(|rt| rt.mesh_state.mesh.as_ref())
            .and_then(|m| m.hostname.as_deref());
        #[cfg(not(target_family = "wasm"))]
        // Only this flow's own restart: another agent's failed restart is not
        // this join's business.
        let restart_failure = store
            .mesh_restart()
            .filter(|(restart, _)| restart.agent == agent && *stage == JoinStage::Restarting)
            .and_then(|(_, failure)| failure);
        #[cfg(target_family = "wasm")]
        let restart_failure: Option<&str> = None;

        let card = self.modal_card(&p).w(px(500.));
        let card = match stage {
            JoinStage::ConfirmRestart { sessions } => card
                .child(
                    div()
                        .text_lg()
                        .font_semibold()
                        .child(format!("Restart {agent_name} to join?")),
                )
                .child(div().text_sm().text_color(p.muted).child(format!(
                    "Mesh is off, so {agent_name} restarts with it on first. {sessions} open \
                     session{} reconnect{} when it is back. A turn running now is interrupted.",
                    if *sessions == 1 { "" } else { "s" },
                    if *sessions == 1 { "s" } else { "" },
                )))
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(kit::button("join-restart-cancel").label("Cancel").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.cancel_join_restart(cx));
                            }),
                        ))
                        .child(findable_button(
                            "join-restart-ok-target",
                            kit::button("join-restart-ok")
                                .primary()
                                .label("Restart and join")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.store.update(cx, |s, cx| s.confirm_join_restart(cx));
                                })),
                        )),
                ),
            JoinStage::Restarting | JoinStage::Connecting | JoinStage::Joined(_) => {
                let joined = matches!(stage, JoinStage::Joined(_));
                let restarting = matches!(stage, JoinStage::Restarting);
                let mut steps = v_flex().gap_1().py_1();
                if restarted || restarting {
                    steps = steps.child(step_row(
                        "join-step-mesh",
                        "Turning mesh on…".into(),
                        if restarting {
                            if restart_failure.is_some() {
                                Step::Todo
                            } else {
                                Step::Active
                            }
                        } else {
                            Step::Done
                        },
                        &p,
                    ));
                }
                steps = steps.child(step_row(
                    "join-step-connect",
                    format!("Connecting to {inviter_name}…"),
                    if joined {
                        Step::Done
                    } else if restarting {
                        Step::Todo
                    } else {
                        Step::Active
                    },
                    &p,
                ));
                steps = steps.child(step_row(
                    "join-step-done",
                    if joined {
                        format!("Joined {inviter_name}")
                    } else {
                        "Joined".into()
                    },
                    if joined { Step::Done } else { Step::Todo },
                    &p,
                ));
                let title = match stage {
                    JoinStage::Joined(j) if j.already_joined => {
                        format!("Already in {inviter_name}")
                    }
                    JoinStage::Joined(_) => format!("Joined {inviter_name}"),
                    _ => "Joining…".to_string(),
                };
                let card = card
                    .child(div().text_lg().font_semibold().child(title))
                    .child(steps);
                // `Start without mesh` after a restart that failed (native only:
                // the browser restarts nothing).
                #[cfg(not(target_family = "wasm"))]
                let undo = Some({
                    let agent = agent.to_owned();
                    kit::button("join-restart-undo")
                        .label("Start without mesh")
                        .debug_selector(|| "join-restart-undo".into())
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.close_join_dialog(cx);
                            this.store
                                .update(cx, |s, cx| s.set_mesh_enabled(&agent, false, cx));
                        }))
                });
                #[cfg(target_family = "wasm")]
                let undo: Option<Div> = None;
                if let Some(reason) = restart_failure {
                    card.child(
                        div()
                            .text_sm()
                            .text_color(p.danger)
                            .child(format!("{agent_name} did not start again: {reason}")),
                    )
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(cancel_button(cx))
                            .children(undo)
                            .child(
                                kit::button("join-retry")
                                    .primary()
                                    .label("Try again")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |s, cx| s.retry_join(cx));
                                    })),
                            ),
                    )
                } else if joined {
                    card.child(
                        div().text_sm().text_color(p.muted).child(
                            "Its machines now appear on this page. Choose what happens next.",
                        ),
                    )
                    .child(
                        h_flex()
                            .justify_end()
                            .gap_2()
                            .child(findable_button(
                                "join-next-access-target",
                                kit::button("join-next-access")
                                    .debug_selector(|| "join-next-access".into())
                                    .label("Choose what they can use")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.join_next(false, cx)),
                                    ),
                            ))
                            .child(findable_button(
                                "join-next-sessions-target",
                                kit::button("join-next-sessions")
                                    .debug_selector(|| "join-next-sessions".into())
                                    .primary()
                                    .label("Show their sessions")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.join_next(true, cx)),
                                    ),
                            )),
                    )
                } else {
                    card
                }
            }
            JoinStage::Editing | JoinStage::Failed(_) => {
                let failure = match stage {
                    JoinStage::Failed(f) => Some(f),
                    _ => None,
                };
                let preview_view = match preview {
                    Preview::Idle => None,
                    Preview::Checking => Some(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .text_color(p.muted)
                            .child(kit::spinner("join-checking", 13., p.muted))
                            .child("Checking the invite…")
                            .into_any_element(),
                    ),
                    Preview::Blind => Some(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child("This looks like an invite. Details show once you join.")
                            .into_any_element(),
                    ),
                    Preview::Rejected(reason) => Some(
                        h_flex()
                            .gap_2()
                            .text_sm()
                            .text_color(p.warn)
                            .child(kit::icon(IconName::TriangleAlert, 14., p.warn))
                            .child(reason.clone())
                            .into_any_element(),
                    ),
                    Preview::Ready(info) => {
                        let (_, surface) = kit::subtle(&p);
                        let name = info
                            .mesh_name
                            .as_deref()
                            .filter(|n| !n.is_empty())
                            .unwrap_or("A QueryMT mesh")
                            .to_owned();
                        let left = expires_label(info.expires_at);
                        let note = if info.expired {
                            Some((
                                p.danger,
                                format!(
                                    "This invite expired. Ask {} for a new one.",
                                    short_peer(&info.inviter)
                                ),
                            ))
                        } else if info.already_joined {
                            Some((p.muted, "This machine is already in that mesh.".to_string()))
                        } else {
                            hostname.map(|h| {
                                (p.muted, format!("Members will see this machine as {h}."))
                            })
                        };
                        Some(
                            v_flex()
                                .debug_selector(|| "join-preview".into())
                                .gap_2()
                                .p_3()
                                .rounded(px(10.))
                                .bg(surface)
                                .child(
                                    h_flex()
                                        .gap_3()
                                        .child(kit::icon_tile(IconName::Network, true, &p))
                                        .child(
                                            v_flex()
                                                .flex_1()
                                                .min_w_0()
                                                .child(div().font_semibold().child(name))
                                                .child(div().text_xs().text_color(p.muted).child(
                                                    format!(
                                                        "Invited by {} · {}",
                                                        short_peer(&info.inviter),
                                                        if info.expired {
                                                            "expired".to_string()
                                                        } else {
                                                            left
                                                        }
                                                    ),
                                                )),
                                        ),
                                )
                                .children(note.map(|(color, text)| {
                                    div().text_xs().text_color(color).child(text)
                                }))
                                .into_any_element(),
                        )
                    }
                };
                let already = matches!(preview, Preview::Ready(i) if i.already_joined);
                let retry = failure.is_some_and(JoinFailure::retryable);
                let join_label = if failure.is_some() && retry {
                    "Try again"
                } else {
                    "Join"
                };
                card.child(
                    v_flex()
                        .child(div().text_lg().font_semibold().child("Join a mesh"))
                        .child(
                            div()
                                .text_sm()
                                .text_color(p.muted)
                                .child("Paste the invite link someone sent you."),
                        ),
                )
                .child(
                    v_flex()
                        .gap_1()
                        .child(div().text_sm().font_medium().child("Invite link"))
                        .child(Input::new(&self.mesh.join_input)),
                )
                .children(preview_view)
                .children(pending_link.map(|new| {
                    let (_, surface) = kit::subtle(&p);
                    let mono = kit::mono_family(cx);
                    let shown = |label: &'static str, text: String| {
                        v_flex().gap_0p5().child(div().text_xs().text_color(p.muted).child(label)).child(
                            div()
                                .text_xs()
                                .font_family(mono.clone())
                                .truncate()
                                .child(text),
                        )
                    };
                    v_flex()
                        .gap_2()
                        .p_3()
                        .rounded(px(10.))
                        .bg(surface)
                        .debug_selector(|| "join-pending-link".into())
                        .child(div().text_sm().font_medium().child("Another invite link arrived"))
                        .child(shown("In the field", text.to_owned()))
                        .child(shown("New", new.to_owned()))
                        .child(
                            h_flex()
                                .gap_2()
                                .child(kit::button("join-keep-link").label("Keep current").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |s, cx| s.keep_current_link(cx));
                                    }),
                                ))
                                .child(kit::button("join-use-new-link").label("Use the new link").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |s, cx| s.use_pending_link(cx));
                                    }),
                                )),
                        )
                }))
                .children(failure.map(|f| {
                    h_flex()
                        .gap_2()
                        .items_start()
                        .text_sm()
                        .text_color(p.danger)
                        .debug_selector(|| "join-failure".into())
                        .child(kit::icon(IconName::CircleAlert, 15., p.danger))
                        .child(div().flex_1().min_w_0().child(failure_text(f, &inviter_name)))
                }))
                .when(!mesh_on && !already, |el| {
                    el.child(div().text_xs().text_color(p.dim).child(if can_restart {
                        format!(
                            "Mesh is off on this machine. Joining turns it on and restarts {agent_name}."
                        )
                    } else {
                        format!("Mesh is off on {agent_name}. Turn it on where it runs, then join.")
                    }))
                })
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(cancel_button(cx))
                        .child(if already {
                            findable_button(
                                "join-show-mesh-target",
                                kit::button("join-show-mesh")
                                    .primary()
                                    .label("Show mesh")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.close_join_dialog(cx);
                                        this.go(Page::Mesh, cx);
                                    })),
                            )
                        } else {
                            findable_button(
                                "join-submit-target",
                                kit::button("join-submit")
                                    .debug_selector(|| "join-submit".into())
                                    .primary()
                                    .label(join_label)
                                    .disabled(!can_join)
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.store.update(cx, |s, cx| s.start_join(cx));
                                    })),
                            )
                        }),
                )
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
