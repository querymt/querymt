//! The cards of the Join dialog, one per stage of the flow: the restart
//! question, the steps of joining, and the link form with its preview.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Input, InputState};
use gpui_kit::component::{Disableable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Step, cancel_button, failure_text, step_row};
use crate::store::AgentsStore;
use crate::store::mesh_join::{JoinFailure, JoinStage, Preview};
use crate::theme::Palette;
use crate::ui::mesh::{expires_label, findable_button};
use crate::ui::{Page, QmtApp, kit};
use crate::util::short_peer;

/// What the store says about the open join flow and its agent, read once per
/// render so the cards hold no borrow of the store.
pub(super) struct JoinView {
    /// The agent the flow runs on (native only: to start it without mesh).
    #[cfg(not(target_family = "wasm"))]
    pub agent: String,
    pub agent_name: String,
    pub text: String,
    pub preview: Preview,
    pub stage: JoinStage,
    pub inviter_name: String,
    pub restarted: bool,
    pub pending_link: Option<String>,
    pub can_join: bool,
    pub mesh_on: bool,
    /// Only the bundled agent restarts with mesh from here (never in the
    /// browser, which starts no processes).
    pub can_restart: bool,
    pub hostname: Option<String>,
    /// This flow's own failed restart: another agent's is not this join's
    /// business.
    pub restart_failure: Option<String>,
}

impl JoinView {
    pub(super) fn read(store: &AgentsStore) -> Option<Self> {
        let flow = store.join_flow()?;
        let agent = flow.agent.as_str();
        let rt = store.runtime(agent);
        #[cfg(not(target_family = "wasm"))]
        let can_restart = store.mesh_switch_state(agent) == Some(false);
        #[cfg(target_family = "wasm")]
        let can_restart = false;
        #[cfg(not(target_family = "wasm"))]
        let restart_failure = store
            .mesh_restart()
            .filter(|(restart, _)| restart.agent == agent && flow.stage == JoinStage::Restarting)
            .and_then(|(_, failure)| failure)
            .map(str::to_owned);
        #[cfg(target_family = "wasm")]
        let restart_failure = None;
        Some(Self {
            #[cfg(not(target_family = "wasm"))]
            agent: flow.agent.clone(),
            agent_name: store
                .config(agent)
                .map_or("the agent", |c| c.name.as_str())
                .to_owned(),
            text: flow.text.clone(),
            preview: flow.preview.clone(),
            stage: flow.stage.clone(),
            inviter_name: flow.inviter_name(),
            restarted: flow.restarted,
            pending_link: flow.pending_link.clone(),
            can_join: flow.can_join(),
            mesh_on: rt.is_some_and(|rt| rt.feature("mesh")),
            can_restart,
            hostname: rt
                .and_then(|rt| rt.mesh_state.mesh.as_ref())
                .and_then(|m| m.hostname.clone()),
            restart_failure,
        })
    }
}

/// "Restart X to join?": mesh is off and the agent must restart first.
pub(super) fn confirm_restart_card(
    card: Div,
    v: &JoinView,
    sessions: usize,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> Div {
    let agent_name = &v.agent_name;
    card.child(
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
            .child(
                kit::button("join-restart-cancel")
                    .label("Cancel")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.cancel_join_restart(cx));
                    })),
            )
            .child(findable_button(
                "join-restart-ok-target",
                kit::button("join-restart-ok")
                    .primary()
                    .label("Restart and join")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.confirm_join_restart(cx));
                    })),
            )),
    )
}

/// The steps of joining (turning mesh on, connecting, joined) and what comes
/// after: a failed restart, or the next step once joined.
pub(super) fn progress_card(card: Div, v: &JoinView, p: &Palette, cx: &mut Context<QmtApp>) -> Div {
    let joined = matches!(v.stage, JoinStage::Joined(_));
    let title = match &v.stage {
        JoinStage::Joined(j) if j.already_joined => {
            format!("Already in {}", v.inviter_name)
        }
        JoinStage::Joined(_) => format!("Joined {}", v.inviter_name),
        _ => "Joining…".to_string(),
    };
    let card = card
        .child(div().text_lg().font_semibold().child(title))
        .child(progress_steps(v, p));
    if let Some(reason) = &v.restart_failure {
        restart_failed(card, v, reason, p, cx)
    } else if joined {
        joined_next(card, p, cx)
    } else {
        card
    }
}

fn progress_steps(v: &JoinView, p: &Palette) -> Div {
    let joined = matches!(v.stage, JoinStage::Joined(_));
    let restarting = matches!(v.stage, JoinStage::Restarting);
    let inviter_name = &v.inviter_name;
    let mut steps = v_flex().gap_1().py_1();
    if v.restarted || restarting {
        steps = steps.child(step_row(
            "join-step-mesh",
            "Turning mesh on…".into(),
            if restarting {
                if v.restart_failure.is_some() {
                    Step::Todo
                } else {
                    Step::Active
                }
            } else {
                Step::Done
            },
            p,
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
        p,
    ));
    steps.child(step_row(
        "join-step-done",
        if joined {
            format!("Joined {inviter_name}")
        } else {
            "Joined".into()
        },
        if joined { Step::Done } else { Step::Todo },
        p,
    ))
}

/// The restart after a join failed: try again, or give up on mesh.
fn restart_failed(
    card: Div,
    v: &JoinView,
    reason: &str,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> Div {
    // `Start without mesh` after a restart that failed (native only: the
    // browser restarts nothing).
    #[cfg(not(target_family = "wasm"))]
    let undo = Some({
        let agent = v.agent.clone();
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
    card.child(
        div()
            .text_sm()
            .text_color(p.danger)
            .child(format!("{} did not start again: {reason}", v.agent_name)),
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
}

/// Joined: choose what happens next.
fn joined_next(card: Div, p: &Palette, cx: &mut Context<QmtApp>) -> Div {
    card.child(
        div()
            .text_sm()
            .text_color(p.muted)
            .child("Its machines now appear on this page. Choose what happens next."),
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
                    .on_click(cx.listener(|this, _, _, cx| this.join_next(false, cx))),
            ))
            .child(findable_button(
                "join-next-sessions-target",
                kit::button("join-next-sessions")
                    .debug_selector(|| "join-next-sessions".into())
                    .primary()
                    .label("Show their sessions")
                    .on_click(cx.listener(|this, _, _, cx| this.join_next(true, cx))),
            )),
    )
}

/// The form: the link field, what the agent says about the invite, a second
/// link that arrived, a failure, and the buttons.
pub(super) fn editing_card(
    card: Div,
    v: &JoinView,
    input: &Entity<InputState>,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> Div {
    let failure = match &v.stage {
        JoinStage::Failed(f) => Some(f),
        _ => None,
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
            .child(Input::new(input)),
    )
    .children(preview_view(v, p))
    .children(
        v.pending_link
            .as_deref()
            .map(|new| pending_link_box(&v.text, new, p, cx)),
    )
    .children(failure.map(|f| {
        h_flex()
            .gap_2()
            .items_start()
            .text_sm()
            .text_color(p.danger)
            .debug_selector(|| "join-failure".into())
            .child(kit::icon(IconName::CircleAlert, 15., p.danger))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .child(failure_text(f, &v.inviter_name)),
            )
    }))
    .when(!v.mesh_on && !already_joined(v), |el| {
        let agent_name = &v.agent_name;
        el.child(div().text_xs().text_color(p.dim).child(if v.can_restart {
            format!("Mesh is off on this machine. Joining turns it on and restarts {agent_name}.")
        } else {
            format!("Mesh is off on {agent_name}. Turn it on where it runs, then join.")
        }))
    })
    .child(editing_buttons(v, failure, cx))
}

fn already_joined(v: &JoinView) -> bool {
    matches!(&v.preview, Preview::Ready(i) if i.already_joined)
}

/// Cancel, and Join (Try again after a retryable failure) or Show mesh when
/// the machine is in that mesh already.
fn editing_buttons(
    v: &JoinView,
    failure: Option<&JoinFailure>,
    cx: &mut Context<QmtApp>,
) -> impl IntoElement {
    let join_label = if failure.is_some_and(JoinFailure::retryable) {
        "Try again"
    } else {
        "Join"
    };
    h_flex()
        .justify_end()
        .gap_2()
        .child(cancel_button(cx))
        .child(if already_joined(v) {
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
                    .disabled(!v.can_join)
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.start_join(cx));
                    })),
            )
        })
}

/// What the agent says about the invite in the field.
fn preview_view(v: &JoinView, p: &Palette) -> Option<AnyElement> {
    match &v.preview {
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
        Preview::Ready(info) => Some(ready_preview(v, info, p)),
    }
}

fn ready_preview(
    v: &JoinView,
    info: &crate::store::mesh_join::InvitePreview,
    p: &Palette,
) -> AnyElement {
    let (_, surface) = kit::subtle(p);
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
        v.hostname
            .as_ref()
            .map(|h| (p.muted, format!("Members will see this machine as {h}.")))
    };
    v_flex()
        .debug_selector(|| "join-preview".into())
        .gap_2()
        .p_3()
        .rounded(px(10.))
        .bg(surface)
        .child(
            h_flex()
                .gap_3()
                .child(kit::icon_tile(IconName::Network, true, p))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(div().font_semibold().child(name))
                        .child(div().text_xs().text_color(p.muted).child(format!(
                            "Invited by {} · {}",
                            short_peer(&info.inviter),
                            if info.expired {
                                "expired".to_string()
                            } else {
                                left
                            }
                        ))),
                ),
        )
        .children(note.map(|(color, text)| div().text_xs().text_color(color).child(text)))
        .into_any_element()
}

/// A second link arrived while this one was being edited: keep either.
fn pending_link_box(
    text: &str,
    new: &str,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> impl IntoElement {
    let (_, surface) = kit::subtle(p);
    let mono = kit::mono_family(cx);
    let shown = |label: &'static str, text: String| {
        v_flex()
            .gap_0p5()
            .child(div().text_xs().text_color(p.muted).child(label))
            .child(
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
        .child(
            div()
                .text_sm()
                .font_medium()
                .child("Another invite link arrived"),
        )
        .child(shown("In the field", text.to_owned()))
        .child(shown("New", new.to_owned()))
        .child(
            h_flex()
                .gap_2()
                .child(
                    kit::button("join-keep-link")
                        .label("Keep current")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.keep_current_link(cx));
                        })),
                )
                .child(
                    kit::button("join-use-new-link")
                        .label("Use the new link")
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.use_pending_link(cx));
                        })),
                ),
        )
}
