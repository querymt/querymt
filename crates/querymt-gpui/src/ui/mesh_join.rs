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
                this.join_seen = text.clone();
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
        JoinFailure::Other(message) => message.clone(),
    }
}

impl QmtApp {
    /// Whether the Join dialog is open.
    pub(super) fn join_open(&self, cx: &App) -> bool {
        self.store.read(cx).join_flow().is_some()
    }

    /// Escape: close the dialog. Whether it was open.
    pub(super) fn close_join_dialog(&mut self, cx: &mut Context<Self>) -> bool {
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
        if !inviter.is_empty() {
            self.sharing.open_sheet(&inviter);
        }
        cx.notify();
    }

    pub(super) fn render_join_dialog(
        &mut self,
        radii: Corners<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let p = *palette(cx);
        let store = self.store.read(cx);
        let flow = store.join_flow()?;
        let (agent, text) = (flow.agent.clone(), flow.text.clone());
        let (preview, stage) = (flow.preview.clone(), flow.stage.clone());
        let inviter_name = flow.inviter_name();
        let restarted = flow.restarted;
        let can_join = flow.can_join();
        let agent_name = store
            .config(&agent)
            .map_or_else(|| "the agent".to_string(), |c| c.name.clone());
        let rt = store.runtime(&agent);
        let mesh_on = rt.is_some_and(|rt| rt.feature("mesh"));
        let hostname = rt
            .and_then(|rt| rt.mesh.as_ref())
            .and_then(|m| m.hostname.clone());
        #[cfg(not(target_family = "wasm"))]
        let restart_failure = store.mesh_restart().and_then(|(_, failure)| failure);
        #[cfg(target_family = "wasm")]
        let restart_failure: Option<String> = None;

        // The field follows the flow (a link that arrived from elsewhere).
        if self.join_seen != text {
            self.join_seen = text.clone();
            let value = SharedString::from(text.clone());
            self.join_input
                .update(cx, |s, cx| s.set_value(value, window, cx));
        }

        let busy = matches!(stage, JoinStage::Restarting | JoinStage::Connecting);
        let card = self.modal_card(&p).w(px(500.));
        let card = match stage.clone() {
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
                    if sessions == 1 { "" } else { "s" },
                    if sessions == 1 { "s" } else { "" },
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
                let title = match &stage {
                    JoinStage::Joined(j) if j.already_joined => {
                        format!("Already in {inviter_name}")
                    }
                    JoinStage::Joined(_) => format!("Joined {inviter_name}"),
                    _ => "Joining…".to_string(),
                };
                let card = card
                    .child(div().text_lg().font_semibold().child(title))
                    .child(steps);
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
                            .child(kit::button("join-cancel").label("Cancel").on_click(
                                cx.listener(|this, _, _, cx| {
                                    this.close_join_dialog(cx);
                                }),
                            ))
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
                                    .label("Choose what they can use")
                                    .on_click(
                                        cx.listener(|this, _, _, cx| this.join_next(false, cx)),
                                    ),
                            ))
                            .child(findable_button(
                                "join-next-sessions-target",
                                kit::button("join-next-sessions")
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
                let failure = match &stage {
                    JoinStage::Failed(f) => Some(f.clone()),
                    _ => None,
                };
                let preview_view = match &preview {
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
                            .clone()
                            .filter(|n| !n.is_empty())
                            .unwrap_or_else(|| "A QueryMT mesh".into());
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
                            hostname.as_ref().map(|h| {
                                (p.muted, format!("Members will see this machine as {h}."))
                            })
                        };
                        Some(
                            v_flex()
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
                let already = matches!(&preview, Preview::Ready(i) if i.already_joined);
                let retry = failure.as_ref().is_some_and(JoinFailure::retryable);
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
                        .child(Input::new(&self.join_input)),
                )
                .children(preview_view)
                .children(failure.as_ref().map(|f| {
                    h_flex()
                        .gap_2()
                        .items_start()
                        .text_sm()
                        .text_color(p.danger)
                        .child(kit::icon(IconName::CircleAlert, 15., p.danger))
                        .child(div().flex_1().min_w_0().child(failure_text(f, &inviter_name)))
                }))
                .when(!mesh_on && !already, |el| {
                    el.child(div().text_xs().text_color(p.dim).child(format!(
                        "Mesh is off on this machine. Joining turns it on and restarts {agent_name}."
                    )))
                })
                .child(
                    h_flex()
                        .justify_end()
                        .gap_2()
                        .child(kit::button("join-cancel").label("Cancel").on_click(
                            cx.listener(|this, _, _, cx| {
                                this.close_join_dialog(cx);
                            }),
                        ))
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
        let _ = busy;
        Some(self.centered(modal_scrim("scrim-join", radii, &p), card, cx))
    }
}
