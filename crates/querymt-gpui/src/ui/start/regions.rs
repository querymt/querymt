//! The regions of the Start page: heading, setup and agent notices, the
//! composer with its toolbar and Options button, launch feedback, recent
//! sessions and the count pills. `render_start` composes them.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::{Enter, IndentInline, OutdentInline, Textarea};
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{START_OPTIONS, add_menu, drop_zone, mode_tone, paste_handler, toolbar_button};
use crate::store::delegates::Assignment;
use crate::store::launch::WorktreeMode;
use crate::store::prefs::LAUNCH_MODES;
use crate::store::types::provider::DEFAULT_PROFILE;
use crate::store::{ConnState, SessionSummary};
use crate::theme::{Palette, palette};
use crate::ui::kit::{self, ButtonExt as _};
use crate::ui::{Page, QmtApp, mcp_composer};
use crate::util::{short_time, workspace_name};

/// What the page shows, read once per render so the regions hold no borrow of
/// the store.
struct StartView {
    cwd: String,
    agent: Option<String>,
    /// Name of the machine the primary agent runs on, when it says.
    host: Option<String>,
    connected: usize,
    total: usize,
    connecting: Vec<String>,
    failed: Vec<(String, String)>,
    launch_busy: bool,
    launch_error: Option<String>,
    started: bool,
    mode: String,
    agent_choices: Vec<(String, String)>,
    /// The mesh peer the session will run on, when one is chosen.
    target_label: Option<String>,
    /// What is not the default (peer, worktree, profile), named next to the
    /// Options button.
    profile_summary: Option<String>,
    running: usize,
    open_count: usize,
    recent: Vec<SessionSummary>,
    can_start: bool,
    /// Why no session can start on the chosen target.
    target_denied: Option<String>,
}

impl StartView {
    fn read(app: &QmtApp, cx: &App) -> Self {
        let cwd = app.start.cwd.read(cx).value().to_string();
        let prompt_empty = app.start.prompt.read(cx).value().trim().is_empty();
        let store = app.store.read(cx);

        let connected = store.connected_ids();
        let agent = store.primary_agent();
        let host = agent
            .as_deref()
            .and_then(|a| store.runtime(a)?.mesh_state.mesh.as_ref()?.hostname.clone());
        let connecting: Vec<String> = store
            .configs()
            .iter()
            .filter(|c| store.state(&c.id) == ConnState::Connecting)
            .map(|c| c.name.clone())
            .collect();
        let failed: Vec<(String, String)> = store
            .configs()
            .iter()
            .filter_map(|c| match store.state(&c.id) {
                ConnState::Failed(reason) => Some((c.name.clone(), reason)),
                _ => None,
            })
            .collect();
        let agent_choices: Vec<(String, String)> = connected
            .iter()
            .filter_map(|id| store.config(id).map(|c| (id.clone(), c.name.clone())))
            .collect();
        let target_label = agent.as_deref().and_then(|a| {
            let node = store.launch_state().target.as_ref()?;
            store
                .launch_targets(a)
                .into_iter()
                .find(|t| t.node_id.as_ref() == Some(node))
                .map(|t| t.label)
        });
        let profile_summary = {
            let profile = agent.as_deref().and_then(|a| {
                if let Some(node) = &store.launch_state().target {
                    let id = store.launch_state().remote_profile.as_ref()?;
                    return Some(
                        store
                            .peer_profiles(a, node)
                            .and_then(|p| p.profiles.iter().find(|p| &p.id == id))
                            .map_or_else(|| id.clone(), |p| p.name.clone()),
                    );
                }
                let id = store.launch_profile(a);
                store
                    .profiles(a)
                    .iter()
                    .find(|p| p.id == id && id != DEFAULT_PROFILE)
                    .map(|p| p.name.clone())
            });
            let worktree = agent
                .as_deref()
                .map(|a| store.launch_worktree(a))
                .filter(|m| *m != WorktreeMode::Local)
                .map(|m| m.label().to_string());
            let routes = agent.as_deref().and_then(|a| store.launch_routes(a));
            let overrides = match routes.map_or(0, |r| r.chosen.len()) {
                0 => None,
                1 => Some("1 override".to_string()),
                n => Some(format!("{n} overrides")),
            };
            let parts: Vec<String> = [target_label.clone(), worktree, profile, overrides]
                .into_iter()
                .flatten()
                .collect();
            (!parts.is_empty()).then(|| parts.join(" · "))
        };

        let sessions = store.all_sessions();
        let running = sessions
            .iter()
            .filter(|s| s.users_own() && s.running())
            .count();
        let open_count = sessions.iter().filter(|s| s.users_own() && s.open).count();
        // Sorted by reference; only the four shown are cloned.
        let mut recent: Vec<&SessionSummary> =
            sessions.into_iter().filter(|s| s.root && s.open).collect();
        recent.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let recent: Vec<SessionSummary> = recent.into_iter().take(4).cloned().collect();

        let launch_busy = app.start.launch.busy;
        let has_input = !prompt_empty || !app.start.attachments.is_empty();
        let target_denied = agent
            .as_deref()
            .and_then(|a| store.launch_target_denied(a))
            .map(|err| err.to_string());
        let can_start = agent.is_some()
            && has_input
            && !launch_busy
            && !cwd.trim().is_empty()
            && target_denied.is_none();
        Self {
            agent,
            host,
            connected: connected.len(),
            total: store.configs().len(),
            connecting,
            failed,
            launch_busy,
            launch_error: app.start.launch.error.clone(),
            started: app.start.launch.last_started.is_some(),
            mode: store.prefs().mode().to_string(),
            agent_choices,
            target_label,
            profile_summary,
            running,
            open_count,
            recent,
            can_start,
            target_denied,
            cwd,
        }
    }
}

impl QmtApp {
    pub(in crate::ui) fn render_start(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *palette(cx);
        let v = StartView::read(self, cx);
        // Setup left to finish; it covers a missing agent too.
        let checklist = self.setup_checklist(&p, cx);
        let no_agent =
            (v.agent.is_none() && checklist.is_none()).then(|| no_agent_notice(&v, &p, cx));
        let composer = self.start_composer(&v, &p, cx);

        div()
            .w_full()
            .min_h_full()
            .flex()
            .justify_center()
            .px_6()
            .child(
                v_flex()
                    .w_full()
                    .max_w(kit::rpx(880.))
                    .min_h_full()
                    .py_6()
                    .items_center()
                    .gap_6()
                    // Equal flexible regions keep the composer centered, independently
                    // of the heading and recent-session heights, as on desktop/web.
                    .child(
                        v_flex()
                            .w_full()
                            .flex_1()
                            .justify_end()
                            .items_center()
                            .gap_6()
                            .child(start_heading(&v, &p))
                            .children(checklist)
                            .children(no_agent)
                            .children(launch_banner(&v, &p, cx))
                            .children(self.refusal_banner(&v, &p, cx))
                            .children(started_note(&v, &p)),
                    )
                    .child(drop_zone("start-drop", composer, &p, cx).flex_none())
                    .child(
                        v_flex()
                            .w_full()
                            .flex_1()
                            .gap_6()
                            .children(recent_section(&v, &p, cx))
                            .child(count_pills(&v, &p, cx)),
                    ),
            )
    }

    /// The composer card: workspace, prompt, attachments and the toolbar
    /// (with the next session's MCP servers button).
    fn start_composer(&self, v: &StartView, p: &Palette, cx: &mut Context<Self>) -> Div {
        let attachments = crate::ui::preview::attachment_strip(self, p, cx).map(|s| s.pt_1p5());
        v_flex()
            .w_full()
            .p_3()
            .gap_2()
            .rounded(kit::rpx(14.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_sm()
            .child(self.start.workspace.clone())
            .child(
                div()
                    .px_1()
                    .text_xs()
                    .text_color(p.dim)
                    .child(workspace_hint(v)),
            )
            .child(self.start_prompt(cx))
            .children(attachments)
            .children(v.target_denied.clone().map(|why| {
                h_flex()
                    .debug_selector(|| "start-target-denied".into())
                    .items_start()
                    .gap_1p5()
                    .text_xs()
                    .text_color(p.warn)
                    .child(
                        // As high as a line, so it stays beside the first.
                        h_flex().h(kit::rpx(18.)).child(kit::icon(
                            IconName::CircleAlert,
                            13.,
                            p.warn,
                        )),
                    )
                    .child(div().flex_1().min_w_0().child(why))
            }))
            .when_some(self.start.attach_error.clone(), |el, err| {
                el.child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .text_color(p.danger)
                        .child(kit::icon(IconName::CircleAlert, 13., p.danger))
                        .child(err),
                )
            })
            .child(kit::divider(p))
            .child(self.start_toolbar(v, p, cx))
    }

    /// The prompt field. Tab / Shift+Tab cycle the launch mode instead of
    /// indenting.
    fn start_prompt(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let prompt = div()
            .min_h(kit::rpx(96.))
            .px_1()
            .capture_action(cx.listener(|this, a: &Enter, window, cx| {
                let send = this.store.read(cx).prefs().send_shortcut;
                if send.submits(a.shift, a.secondary) {
                    cx.stop_propagation();
                    this.start_session(window, cx);
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, _, cx| {
                cx.stop_propagation();
                this.cycle_launch_mode(false, cx);
            }))
            .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                cx.stop_propagation();
                this.cycle_launch_mode(true, cx);
            }))
            .child(kit::textarea(
                Textarea::new(&self.start.prompt)
                    .appearance(false)
                    .on_paste(paste_handler(cx)),
                cx,
            ));
        // A film scene clicks the prompt by this id (`find` needs an observed
        // element; see the demo-video skill's making-filmable notes).
        #[cfg(test)]
        let prompt = {
            use gpui_kit::test::TestSupportExt as _;
            div()
                .id("start-prompt")
                .debug_selector(|| "start-prompt".into())
                .test_support()
                .child(prompt)
        };
        prompt
    }

    /// Attach, model, Options and the Start button.
    fn start_toolbar(
        &self,
        v: &StartView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let plus = add_menu("attach", toolbar_button("attach", p), p, cx);
        let model_button = self.model_picker_button(p, cx);
        let mcp_button = mcp_composer::servers_button(self, "start-mcp", false, p, cx);
        let launch_busy = v.launch_busy;
        let start = kit::button("start")
            .primary()
            .w(kit::rpx(120.))
            .when(!launch_busy, |button| button.icon(IconName::SendHorizontal))
            .label(if launch_busy { "Starting…" } else { "Start" })
            .map(|button| kit::loading_button(button, "start-spinner", launch_busy, 16.))
            .inactive(!v.can_start)
            .on_click(cx.listener(|this, _, window, cx| this.start_session(window, cx)));
        // A kit button is not found by `find`: a film scene targets this wrapper.
        #[cfg(test)]
        let start = {
            use gpui_kit::test::TestSupportExt as _;
            div()
                .id("start-launch")
                .debug_selector(|| "start-launch".into())
                .test_support()
                .child(start)
        };
        h_flex()
            .flex_wrap()
            .gap_2()
            .child(plus)
            .child(model_button)
            .child(self.start_options(v, p, cx))
            .children(mcp_button)
            .child(div().flex_1())
            .child(div().flex_none().ml_auto().child(start))
    }

    /// The Options button, naming what is not the default, and its panel.
    fn start_options(
        &self,
        v: &StartView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let options_button = toolbar_button("options-button", p)
            .child(kit::icon(IconName::Settings2, 14., p.muted))
            .child("Options")
            .children(v.profile_summary.clone().map(|name| {
                div()
                    .max_w(kit::rpx(220.))
                    .truncate()
                    .text_xs()
                    .text_color(p.dim)
                    .child(name)
            }))
            .child(kit::icon(IconName::ChevronDown, 13., p.dim))
            .on_click(cx.listener(|this, ev: &ClickEvent, window, cx| {
                if this.dismissed.closed_by(START_OPTIONS, ev) {
                    return;
                }
                this.close_option_menu(window, cx);
                this.start.options_open = !this.start.options_open;
                if !this.start.options_open {
                    this.restore_focus(window, cx);
                }
                // A peer chosen before a reconnect, or one that refused:
                // list its profiles again.
                let agent = this.store.read(cx).primary_agent();
                let agent = agent.filter(|_| this.start.options_open);
                if let Some(agent) = &agent {
                    this.store
                        .update(cx, |s, cx| s.refresh_launch_delegates(agent, cx));
                }
                let store = this.store.read(cx);
                if let Some(agent) = agent
                    && let Some(node) = store.launch_state().target.clone()
                    && store.peer_profiles(&agent, &node).is_none_or(|p| p.denied)
                {
                    this.store
                        .update(cx, |s, cx| s.load_peer_profiles(&agent, &node, cx));
                }
                cx.notify();
            }));
        div()
            .relative()
            .child(kit::badged_tone(
                options_button,
                &v.mode,
                mode_tone(LAUNCH_MODES.iter().map(|m| m.0), &v.mode, p),
                p,
                cx,
            ))
            .when(self.start.options_open, |el| {
                let panel =
                    self.render_options_panel(&v.mode, &v.agent_choices, v.agent.as_deref(), p, cx);
                el.child(
                    div()
                        .absolute()
                        .top(kit::rpx(40.))
                        .left_0()
                        // Moved when it would end outside the window.
                        .child(kit::hung(panel, Anchor::TopLeft).inside()),
                )
            })
    }

    /// Nothing was sent, since the agent refused what was chosen for
    /// delegates: why, and what helps. Shown while that is still chosen.
    fn refusal_banner(
        &self,
        v: &StartView,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let agent = v.agent.as_deref()?;
        let refused = self.start.refused.as_ref().filter(|r| r.agent == agent)?;
        let now = self.store.read(cx).launch_routes(agent)?;
        let same = |a: &Assignment, b: &Assignment| {
            (&a.agent_id, &a.route, &a.reasoning) == (&b.agent_id, &b.route, &b.reasoning)
        };
        let delegates = &refused.refusal.delegates;
        let still = |d: &Assignment| !d.chosen() || now.chosen.iter().any(|c| same(c, d));
        if now.profile != refused.profile || !(delegates.is_empty() || delegates.iter().any(still))
        {
            return None;
        }
        let reason = &refused.refusal.reason;
        Some(
            h_flex()
                .debug_selector(|| "launch-refused".into())
                .w_full()
                .flex_wrap()
                .items_center()
                .gap_2()
                .px_3()
                .py_2()
                .rounded(kit::rpx(10.))
                .bg(p.danger.opacity(0.1))
                .text_sm()
                .child(
                    h_flex()
                        .flex_1()
                        .min_w(kit::rpx(280.))
                        .gap_2()
                        .child(kit::icon(IconName::CircleAlert, 15., p.danger))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .child(format!("Nothing was sent. {reason} Your text is below.")),
                        ),
                )
                .when(!delegates.is_empty(), |el| {
                    el.child(
                        h_flex()
                            .flex_wrap()
                            .gap_2()
                            .child(
                                kit::flat_btn("refused-pick", true, true, p)
                                    .debug_selector(|| "refused-pick".into())
                                    .child("Choose another model")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.repick_refused(window, cx)
                                    })),
                            )
                            .child(
                                kit::flat_btn("refused-default", true, true, p)
                                    .debug_selector(|| "refused-default".into())
                                    .child("Use profile default")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.reset_refused(window, cx)
                                    })),
                            ),
                    )
                }),
        )
    }
}

/// Where the path is meant: the peer, the agent's machine, or any machine.
fn workspace_hint(v: &StartView) -> String {
    match (&v.target_label, &v.host) {
        (Some(peer), _) => {
            format!("Use an absolute path on {peer}, where the session will run.")
        }
        (None, Some(host)) => {
            format!("Use an absolute path on {host}, where the agent runs.")
        }
        (None, None) => "Use an absolute path on the machine where the agent runs.".to_string(),
    }
}

fn start_heading(v: &StartView, p: &Palette) -> impl IntoElement {
    v_flex()
        .items_center()
        .gap_2()
        .child(div().mb_1().child(kit::boot_mark(88., p)))
        .child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(p.muted)
                .child("NEW SESSION"),
        )
        .child(
            div()
                .text_3xl()
                .font_bold()
                .child("What should QueryMT do?"),
        )
        .child(
            h_flex()
                .gap_1p5()
                .text_color(p.muted)
                .child(kit::icon(IconName::FolderOpen, 15., p.muted))
                .child("Working in")
                .child(div().font_semibold().text_color(p.text).child(
                    if v.cwd.trim().is_empty() {
                        "Choose workspace".to_string()
                    } else {
                        workspace_name(&v.cwd)
                    },
                )),
        )
}

/// No agent yet (while agents are still connecting, or none works).
fn no_agent_notice(v: &StartView, p: &Palette, cx: &mut Context<QmtApp>) -> Div {
    let (title, detail) = if !v.connecting.is_empty() {
        (
            format!("Connecting to {}…", v.connecting.join(", ")),
            "Sessions can start as soon as an agent is ready.".to_string(),
        )
    } else if let Some((name, reason)) = v.failed.first() {
        (format!("{name} is not reachable"), reason.clone())
    } else if v.total == 0 {
        (
            "No agents configured".to_string(),
            "Add a local qmtcode or connect to a remote ACP WebSocket server.".to_string(),
        )
    } else {
        (
            "No agent connected".to_string(),
            "Start or connect one of your agents to begin.".to_string(),
        )
    };
    let healthy = v.failed.is_empty();
    h_flex()
        .w_full()
        .gap_3()
        .p_4()
        .rounded(kit::rpx(14.))
        .bg(p.surface)
        .border_1()
        .border_color(if healthy {
            p.border
        } else {
            p.warn.opacity(0.5)
        })
        .child(kit::icon(
            if healthy {
                IconName::Bot
            } else {
                IconName::TriangleAlert
            },
            18.,
            if healthy { p.accent } else { p.warn },
        ))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(div().text_sm().font_semibold().child(title))
                .child(div().text_sm().text_color(p.muted).truncate().child(detail)),
        )
        .child(
            kit::button("open-agents")
                .primary()
                .small()
                .label(if v.total == 0 {
                    "Add agent"
                } else {
                    "Open Agents"
                })
                .on_click(cx.listener(|this, _, _, cx| this.go(Page::Agents, cx))),
        )
}

/// The launch failed: the error, with a way to dismiss it.
fn launch_banner(v: &StartView, p: &Palette, cx: &mut Context<QmtApp>) -> Option<impl IntoElement> {
    v.launch_error.clone().map(|err| {
        h_flex()
            .w_full()
            .gap_2()
            .px_3()
            .py_2()
            .rounded(kit::rpx(10.))
            .bg(p.danger.opacity(0.1))
            .border_1()
            .border_color(p.danger.opacity(0.3))
            .text_sm()
            .child(kit::icon(IconName::CircleAlert, 15., p.danger))
            .child(div().flex_1().min_w_0().child(err))
            .child(
                kit::icon_button("dismiss-error", IconName::X, "Dismiss").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.start.launch.error = None;
                        cx.notify();
                    },
                )),
            )
    })
}

fn started_note(v: &StartView, p: &Palette) -> Option<impl IntoElement> {
    v.started.then(|| {
        h_flex()
            .gap_2()
            .text_sm()
            .text_color(p.muted)
            .child(kit::dot(p.success))
            .child("Session started. It runs on the agent and shows up under Open sessions.")
    })
}

/// Continue where you left off: the most recently updated open sessions.
fn recent_section(
    v: &StartView,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> Option<impl IntoElement> {
    (!v.recent.is_empty()).then(|| {
        v_flex()
            .w_full()
            .gap_0p5()
            .child(
                div()
                    .px_2()
                    .pb_1()
                    .text_xs()
                    .font_semibold()
                    .text_color(p.muted)
                    .child("Continue where you left off"),
            )
            .children(v.recent.iter().map(|s| recent_row(s, p, cx)))
    })
}

fn recent_row(s: &SessionSummary, p: &Palette, cx: &Context<QmtApp>) -> impl IntoElement {
    let hover = p.card;
    let open_bg = p.card_hover;
    let s2 = s.clone();
    h_flex()
        .id(kit::keyed("recent", s.id.clone()))
        .cursor_pointer()
        .on_click(cx.listener(move |this, _, _, cx| this.open_summary(&s2, cx)))
        .gap_3()
        .px_2()
        .py_1p5()
        .rounded(kit::rpx(10.))
        .hover(move |el| el.bg(hover))
        .child(kit::identicon(&s.id, 18.))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .font_medium()
                .truncate()
                .child(s.display_title()),
        )
        .when(s.running(), |el| {
            el.child(kit::spinner(
                kit::keyed("recent-spin", s.id.clone()),
                14.,
                p.success,
            ))
        })
        .child(
            div()
                .flex_none()
                .max_w(kit::rpx(160.))
                .truncate()
                .text_xs()
                .text_color(p.dim)
                .child(workspace_name(&s.cwd)),
        )
        .child(
            div()
                .flex_none()
                .w(kit::rpx(36.))
                .text_right()
                .text_xs()
                .text_color(p.dim)
                .child(short_time(&s.updated_at)),
        )
        .child(
            div()
                .id(kit::keyed("recent-open", s.id.clone()))
                .flex_none()
                .cursor_pointer()
                .px_2p5()
                .py_0p5()
                .rounded_full()
                .bg(p.card)
                .hover(move |el| el.bg(open_bg))
                .text_xs()
                .font_medium()
                .child("Open")
                .on_click({
                    let s = s.clone();
                    cx.listener(move |this, _, _, cx| this.open_summary(&s, cx))
                }),
        )
}

/// Running sessions, connected agents and open sessions, the last two
/// linking to their pages.
fn count_pills(v: &StartView, p: &Palette, cx: &mut Context<QmtApp>) -> impl IntoElement {
    let (running, total, open_count) = (v.running, v.total, v.open_count);
    h_flex()
        .gap_3()
        .justify_center()
        .flex_wrap()
        .child(kit::count_pill(
            running.to_string(),
            if running == 1 {
                "session running"
            } else {
                "sessions running"
            },
            p,
        ))
        .child(
            div()
                .id("pill-agents")
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.go(Page::Agents, cx)))
                .child(kit::count_pill(
                    format!("{}/{}", v.connected, total),
                    if total == 1 {
                        "agent connected"
                    } else {
                        "agents connected"
                    },
                    p,
                )),
        )
        .child(
            div()
                .id("pill-sessions")
                .cursor_pointer()
                .on_click(cx.listener(|this, _, _, cx| this.go(Page::Sessions, cx)))
                .child(kit::count_pill(
                    open_count.to_string(),
                    if open_count == 1 {
                        "open session"
                    } else {
                        "open sessions"
                    },
                    p,
                )),
        )
}
