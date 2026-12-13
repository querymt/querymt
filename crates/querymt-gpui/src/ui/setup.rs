//! First-run setup (desktop `routes/setup` and `SetupChecklist`): a short
//! wizard over appearance, the agent, providers and the launch model, the
//! "Finish setup" checklist on Start, and the first-run redirect.
//!
//! The steps reuse the app's own pieces: Settings' appearance controls and
//! provider list, the Add/Edit agent dialog and the model picker's rows.

use std::time::Duration;

use gpui_kit::assets::IconName;
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::settings::SettingsTab;
use super::{Page, QmtApp, kit};
use crate::store::ConnState;
use crate::store::setup::{CheckAction, CheckId, CheckStatus, Readiness};
use crate::theme::{Palette, palette};

/// A first run decides once agents settle, or after this long at the latest.
const FIRST_RUN_SETTLE_CAP: Duration = Duration::from_secs(10);
const SETUP_W: f32 = 640.;
/// Height of the model list in the Model step, when the window has room.
const MODEL_LIST_H: f32 = 360.;
/// The model list shrinks to fit a short window down to this height; below
/// it the setup card scrolls instead.
const MODEL_LIST_MIN_H: f32 = 160.;

/// Setup steps, in wizard order (the order `Ord` follows).
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq, Ord, PartialOrd)]
pub(super) enum Step {
    #[default]
    Welcome,
    UsageData,
    Appearance,
    Agent,
    Providers,
    Model,
    Done,
}

impl Step {
    fn label(self) -> &'static str {
        match self {
            Self::Welcome => "Welcome",
            Self::UsageData => "Usage data",
            Self::Appearance => "Appearance",
            Self::Agent => "Agent",
            Self::Providers => "Providers",
            Self::Model => "Model",
            Self::Done => "Done",
        }
    }
}

#[derive(Default)]
pub(super) struct SetupState {
    /// Current step. Kept as the step, not its position: the step list can
    /// change while setup is open (the Agent step comes and goes with
    /// host-managed agents) and must not move the user to another step.
    step: Step,
    /// Furthest step reached; later ones cannot be jumped to.
    visited: Step,
    skipped: Vec<Step>,
    /// Scroll of the step card; every step starts at its top.
    card_scroll: ScrollHandle,
    /// The step the last frame showed. It differs from `step` when that
    /// step left the list; a change resets `card_scroll`.
    shown: Option<Step>,
    first_run_task: Option<Task<()>>,
    /// The usage data switch of its page is off. Off only when the user turned
    /// it off: the page starts with sharing on (opt-out). Held here until the
    /// user moves on; nothing is shared before that.
    pub(super) usage_data_off: bool,
}

/// Ready / skipped / missing, for the Done summary.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Summary {
    Ready,
    Skipped,
    Missing,
}

impl QmtApp {
    /// The wizard's steps; an agent that serves this app (the browser build
    /// on its own server) needs no Agent step.
    fn setup_steps(&self, cx: &App) -> Vec<Step> {
        let store = self.store.read(cx);
        let embedded =
            !store.configs().is_empty() && store.configs().iter().all(|c| c.host_managed);
        [
            Step::Welcome,
            Step::UsageData,
            Step::Appearance,
            Step::Agent,
            Step::Providers,
            Step::Model,
            Step::Done,
        ]
        .into_iter()
        .filter(|s| !(embedded && *s == Step::Agent))
        // The browser build has no updater, local agents or exporter.
        .filter(|s| !(cfg!(target_family = "wasm") && *s == Step::UsageData))
        .collect()
    }

    /// The current step; one that left the step list is stood in for by the
    /// next step that is still in it.
    #[cfg(test)]
    fn setup_step(&self, cx: &App) -> Step {
        listed_from(&self.setup_steps(cx), self.setup.step)
    }

    /// Open setup, at `at` when given (and reachable from the start).
    pub(super) fn open_setup(&mut self, at: Option<Step>, cx: &mut Context<Self>) {
        let step = at
            .filter(|s| self.setup_steps(cx).contains(s))
            .unwrap_or_default();
        self.setup.step = step;
        self.setup.visited = step;
        self.setup.skipped.clear();
        self.setup.card_scroll.set_offset(Point::default());
        self.close_palette(cx);
        // The model list starts on its default row, scrolled into view.
        self.model_picker
            .update(cx, |picker, _| picker.restart_highlight());
        self.go(Page::Setup, cx);
        if let Some(agent) = self.store.read(cx).primary_agent() {
            self.store.update(cx, |s, cx| s.refresh_extras(&agent, cx));
        }
    }

    fn setup_go_to(&mut self, step: Step, window: &mut Window, cx: &mut Context<Self>) {
        self.setup.step = step;
        self.setup.visited = self.setup.visited.max(step);
        // The card's scroll belongs to the step left behind.
        self.setup.card_scroll.set_offset(Point::default());
        self.model_picker
            .update(cx, |picker, cx| picker.clear_query(window, cx));
        cx.notify();
    }

    fn setup_next(&mut self, skip: bool, window: &mut Window, cx: &mut Context<Self>) {
        let steps = self.setup_steps(cx);
        let step = listed_from(&steps, self.setup.step);
        self.setup.skipped.retain(|s| *s != step);
        if skip {
            self.setup.skipped.push(step);
        }
        // Moving on from the page records its choice (Skip keeps what it
        // shows, the default).
        if step == Step::UsageData {
            self.commit_usage_choice(cx);
        }
        let next = steps.into_iter().find(|s| *s > step).unwrap_or(Step::Done);
        self.setup_go_to(next, window, cx);
    }

    /// Back to the listed step before the current one (the first stays).
    fn setup_back(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let steps = self.setup_steps(cx);
        let step = listed_from(&steps, self.setup.step);
        let prev = steps.into_iter().rev().find(|s| *s < step).unwrap_or(step);
        self.setup_go_to(prev, window, cx);
    }

    /// Leave setup for Start; `skipped` records that it was not finished.
    fn leave_setup(&mut self, skipped: bool, window: &mut Window, cx: &mut Context<Self>) {
        // A switch the user turned off on the page is honoured even when
        // setup is left from there; otherwise the default (on) applies.
        self.commit_usage_choice(cx);
        self.store
            .update(cx, |s, cx| s.finish_onboarding(skipped, cx));
        self.go(Page::Start, cx);
        if !skipped {
            self.start.prompt.update(cx, |s, cx| s.focus(window, cx));
        }
    }

    /// On a first run, once agents settle (or the cap passes): record setup
    /// as done when the app is already usable, otherwise open it from Start.
    pub(super) fn watch_first_run(&mut self, cx: &mut Context<Self>) {
        if !self.store.read(cx).first_run {
            return;
        }
        self.setup.first_run_task = Some(cx.spawn(async move |this, cx| {
            // Polls on the executor's timer (not the wall clock), so the cap
            // is honoured in tests too.
            const POLL: Duration = Duration::from_millis(200);
            for _ in 0..FIRST_RUN_SETTLE_CAP.as_millis() / POLL.as_millis() {
                let settled = this
                    .read_with(cx, |this, cx| this.store.read(cx).settled())
                    .unwrap_or(true);
                if settled {
                    break;
                }
                cx.background_executor().timer(POLL).await;
            }
            let _ = this.update(cx, |this, cx| {
                if !this.store.read(cx).first_run {
                    return;
                }
                let undecided = this.store.read(cx).telemetry_undecided();
                if this.store.read(cx).readiness().complete() {
                    if !undecided {
                        this.store
                            .update(cx, |s, cx| s.finish_onboarding(false, cx));
                    } else if this.page == Page::Start {
                        // Ready already, but the usage data choice is still
                        // to be made: ask on its own page.
                        this.open_setup(Some(Step::UsageData), cx);
                    }
                } else if this.page == Page::Start {
                    this.open_setup(None, cx);
                }
            });
        }));
    }

    /// Resolve an open readiness check from the Start checklist.
    fn run_check(&mut self, action: CheckAction, window: &mut Window, cx: &mut Context<Self>) {
        match action {
            CheckAction::RetryAgent(id) => self.store.update(cx, |s, cx| s.connect(&id, cx)),
            CheckAction::AddAgent => self.open_add_dialog(window, cx),
            CheckAction::OpenProviders => {
                self.settings.tab = SettingsTab::Providers;
                self.go(Page::Settings, cx);
            }
            CheckAction::RefreshProviders(id) => {
                self.store.update(cx, |s, cx| s.refresh_extras(&id, cx))
            }
            CheckAction::RefreshModels(id) => {
                self.store.update(cx, |s, cx| s.refresh_models(&id, cx))
            }
            CheckAction::ChooseModel => self.open_model_picker(window, cx),
        }
    }

    /// "Finish setup" on Start (desktop `SetupChecklist`): each open check
    /// with its reason and the action that resolves it.
    pub(super) fn setup_checklist(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let store = self.store.read(cx);
        if !store.settled() {
            return None;
        }
        let readiness = store.readiness();
        if readiness.complete() {
            return None;
        }
        let rows: Vec<AnyElement> =
            readiness
                .open()
                .cloned()
                .enumerate()
                .map(|(ix, check)| {
                    let tone = match check.status {
                        CheckStatus::Warning => p.warn,
                        CheckStatus::Blocked => p.danger,
                        _ => p.dim,
                    };
                    let action = check
                        .action
                        .clone()
                        .filter(|_| check.status != CheckStatus::Pending);
                    h_flex()
                        .gap_3()
                        .px_4()
                        .py(px(10.))
                        .when(ix > 0, |el| el.border_t_1().border_color(kit::subtle(p).0))
                        .child(kit::dot(tone))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_sm().font_semibold().child(check.title))
                                .children(check.reason.clone().map(|reason| {
                                    div().text_xs().text_color(p.muted).child(reason)
                                })),
                        )
                        .children(action.map(|action| {
                            kit::flat_btn(kit::keyed("setup-check", check.title), true, true, p)
                                .child(action_label(&action))
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.run_check(action.clone(), window, cx)
                                }))
                        }))
                        .into_any_element()
                })
                .collect();
        Some(
            v_flex()
                .w_full()
                .gap_2()
                .child(
                    h_flex()
                        .px_1()
                        .justify_between()
                        .child(
                            div()
                                .text_xs()
                                .font_semibold()
                                .text_color(p.muted)
                                .child("Finish setup"),
                        )
                        .child(
                            kit::flat_btn("run-setup-start", true, true, p)
                                .child("Run setup")
                                .on_click(cx.listener(|this, _, _, cx| this.open_setup(None, cx))),
                        ),
                )
                .child(kit::card(p).children(rows)),
        )
    }

    // ---- page ---------------------------------------------------------------

    pub(super) fn render_setup(&mut self, cx: &mut Context<Self>) -> Div {
        let p = *palette(cx);
        let steps = self.setup_steps(cx);
        let step = listed_from(&steps, self.setup.step);
        // Another step on screen (also when the Agent step left or came
        // back): its card starts at its top. `self.setup.step` is kept.
        if self.setup.shown.replace(step) != Some(step) {
            self.setup.card_scroll.set_offset(Point::default());
        }
        let readiness = self.store.read(cx).readiness();

        let progress = h_flex().justify_center().flex_wrap().gap(px(3.)).children(
            steps.iter().copied().enumerate().map(|(ix, s)| {
                let (done, current, reachable) = (s < step, s == step, s <= self.setup.visited);
                let hover = kit::flat_fill(&p).1;
                h_flex()
                    .id(("setup-step", ix))
                    .gap(px(6.))
                    .px(px(9.))
                    .py(px(5.))
                    .rounded(px(8.))
                    .text_size(kit::rpx(12.5))
                    .text_color(if current {
                        p.text
                    } else if done {
                        p.muted
                    } else {
                        p.dim
                    })
                    .when(current, |el| el.bg(hover).font_semibold())
                    .when(reachable && !current, |el| {
                        el.cursor_pointer().hover(move |s| s.bg(hover)).on_click(
                            cx.listener(move |this, _, window, cx| this.setup_go_to(s, window, cx)),
                        )
                    })
                    .child(
                        div()
                            .w(px(16.))
                            .flex()
                            .justify_center()
                            .text_size(kit::rpx(11.5))
                            .child(if done {
                                kit::icon(IconName::Check, 13., p.accent).into_any_element()
                            } else {
                                (ix + 1).to_string().into_any_element()
                            }),
                    )
                    .child(s.label())
            }),
        );

        // The card's children (see the layout note below).
        let body: Vec<AnyElement> = match step {
            Step::Welcome => whole(hero(
                kit::boot_mark(120., &p).into_any_element(),
                "Welcome to QueryMT",
                "Let's get you ready to start your first session. We'll set the look of the \
                 app, check the agent, connect a model provider and pick a model. It takes \
                 about a minute, and you can skip any step.",
                &p,
            )),
            Step::Appearance => whole(
                v_flex()
                    .gap_4()
                    .child(header(
                        "Appearance",
                        "Pick a theme and accent color. Changes apply right away, and you can \
                         change them later in Settings, Appearance.",
                        &p,
                    ))
                    .child(self.appearance_controls(&p, cx)),
            ),
            Step::UsageData => whole(
                v_flex()
                    .gap_4()
                    .child(header(
                        "Usage data",
                        "Choose whether QueryMT may share usage data. It is on by default and \
                         nothing is shared until you continue.",
                        &p,
                    ))
                    .child(self.usage_data_controls(true, &p, cx)),
            ),
            Step::Agent => whole(self.setup_agent(&readiness, &p, cx)),
            Step::Providers => whole(self.setup_providers(&readiness, &p, cx)),
            Step::Model => self.setup_model(&readiness, &p, cx),
            Step::Done => whole(self.setup_done(&readiness, &p, cx)),
        };

        let can_continue = setup_can_continue(step, &readiness);
        let back = |cx: &Context<Self>| {
            kit::flat_btn("setup-back", true, true, &p)
                .child("Back")
                .on_click(cx.listener(|this, _, window, cx| this.setup_back(window, cx)))
        };
        let footer =
            match step {
                Step::Welcome => h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        kit::flat_btn("setup-skip-all", true, true, &p)
                            .child("Skip setup")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.leave_setup(true, window, cx)
                            })),
                    )
                    .child(
                        kit::accent_btn("setup-start", true, true, &p)
                            .child("Get started")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.setup_next(false, window, cx)
                            })),
                    ),
                Step::Done => h_flex()
                    .justify_end()
                    .gap_2()
                    .child(back(cx))
                    .child(div().flex_1())
                    .child(
                        kit::accent_btn("setup-finish", true, true, &p)
                            .child("Start using QueryMT")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.leave_setup(false, window, cx)
                            })),
                    ),
                _ => {
                    let quiet = p.dim;
                    let text = p.text;
                    h_flex()
                        .gap_2()
                        .child(back(cx))
                        .child(div().flex_1())
                        .child(
                            div()
                                .id("setup-skip-all")
                                .px_1p5()
                                .cursor_pointer()
                                .text_size(kit::rpx(12.5))
                                .text_color(quiet)
                                .hover(move |s| s.text_color(text))
                                .child("Skip setup")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.leave_setup(true, window, cx)
                                })),
                        )
                        .child(
                            kit::flat_btn("setup-skip", true, true, &p)
                                .child("Skip")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.setup_next(true, window, cx)
                                })),
                        )
                        .child(
                            kit::accent_btn("setup-continue", can_continue, true, &p)
                                .child("Continue")
                                .when(can_continue, |el| {
                                    el.on_click(cx.listener(|this, _, window, cx| {
                                        this.setup_next(false, window, cx)
                                    }))
                                }),
                        )
                }
            };

        // Progress, card and actions sit together in the middle of the window.
        // A card taller than the window (a long provider list) scrolls on its
        // own; progress and actions stay in view, so the step can be left.
        // GPUI measures a scroller's content by its direct children, so
        // those must not shrink below their content: most steps are one
        // whole child. The Model step's list scrolls itself; its parts are
        // the card's children, and the list gives up height to a short
        // window (down to its minimum, past which the card scrolls).
        let card = v_flex()
            .id("setup-card")
            .debug_selector(|| "setup-card".into())
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.setup.card_scroll)
            .px_6()
            .pt_5()
            .pb(px(22.))
            .rounded(px(14.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .gap_3()
            .children(body);
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px_4()
            .py_10()
            .child(
                v_flex()
                    .w(px(SETUP_W))
                    .max_w_full()
                    .max_h_full()
                    .min_h_0()
                    .gap_4()
                    .child(progress.flex_none())
                    .child(self.smooth_scroll.region("setup-card", card))
                    .child(footer.flex_none().debug_selector(|| "setup-footer".into())),
            )
    }

    fn setup_agent(&self, readiness: &Readiness, p: &Palette, cx: &mut Context<Self>) -> Div {
        let store = self.store.read(cx);
        let agent = readiness.check(CheckId::Agent).clone();
        // Startup log from readiness, never from timers (desktop boot log).
        let log = [
            ("Starting agent", readiness.check(CheckId::Agent)),
            ("Checking providers", readiness.check(CheckId::Providers)),
            ("Loading models", readiness.check(CheckId::Models)),
        ]
        .into_iter()
        .filter(|(_, c)| c.id == CheckId::Agent || c.status != CheckStatus::NotApplicable)
        .enumerate()
        .map(|(ix, (label, check))| {
            let (mark, color, text): (AnyElement, Hsla, String) = match check.status {
                CheckStatus::Ok | CheckStatus::NotApplicable => (
                    kit::icon(IconName::Check, 13., p.accent).into_any_element(),
                    p.dim,
                    label.into(),
                ),
                CheckStatus::Pending => (
                    kit::spinner(("setup-log", ix), 12., p.muted).into_any_element(),
                    p.text,
                    format!("{label}…"),
                ),
                _ => (
                    kit::icon(IconName::X, 13., p.danger).into_any_element(),
                    p.muted,
                    label.into(),
                ),
            };
            h_flex()
                .gap_2()
                .text_color(color)
                .child(div().w(px(14.)).flex().justify_center().child(mark))
                .child(text)
        });
        let hero = v_flex()
            .items_center()
            .gap_2()
            .child(kit::boot_mark(104., p))
            .child(div().text_xl().font_semibold().child("Agent"))
            .child(
                v_flex()
                    .items_center()
                    .gap_0p5()
                    .font_family(kit::mono_family(cx))
                    .text_size(kit::rpx(11.8))
                    .children(log),
            );

        let detail: Option<AnyElement> = match (&agent.status, &agent.action) {
            (CheckStatus::Ok, _) => readiness.agent.as_deref().and_then(|id| {
                let config = store.config(id)?;
                let rt = store.runtime(id);
                let mut facts = vec![
                    ("Agent", config.name.clone()),
                    ("Connection", config.endpoint_label()),
                ];
                if let Some(version) = rt.and_then(|r| r.connection.agent_version.clone()) {
                    facts.push(("Version", version));
                }
                Some(facts_list(facts, p).into_any_element())
            }),
            (_, Some(CheckAction::AddAgent)) => Some(
                v_flex()
                    .gap_3()
                    .child(note(
                        "No agent is configured yet. Add one to continue: a local command the \
                         app starts for you, or the address of an ACP WebSocket server that is \
                         already running.",
                        p,
                    ))
                    .child(
                        h_flex().child(
                            kit::accent_btn("setup-add-agent", true, true, p)
                                .child(kit::icon(IconName::Plus, 14., p.on_accent))
                                .child("Add agent")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.open_add_dialog(window, cx)
                                })),
                        ),
                    )
                    .into_any_element(),
            ),
            (CheckStatus::Blocked, Some(CheckAction::RetryAgent(id))) => {
                let connecting = store.state(id) == ConnState::Connecting;
                let config = store.config(id).cloned();
                let id = id.clone();
                Some(
                    error_strip(agent.reason.clone().unwrap_or_default(), p)
                        .child(
                            kit::flat_btn("setup-retry-agent", !connecting, true, p)
                                .when(connecting, |el| {
                                    el.child(kit::spinner("setup-retry-spin", 13., p.muted))
                                })
                                .child("Retry")
                                .when(!connecting, |el| {
                                    el.on_click(cx.listener(move |this, _, _, cx| {
                                        this.store.update(cx, |s, cx| s.connect(&id, cx))
                                    }))
                                }),
                        )
                        .children(config.map(|config| {
                            kit::flat_btn("setup-edit-agent", true, true, p)
                                .child("Edit agent")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.open_edit_dialog(&config, window, cx)
                                }))
                        }))
                        .into_any_element(),
                )
            }
            _ => None,
        };
        v_flex().gap_4().child(hero).children(detail)
    }

    fn setup_providers(&self, readiness: &Readiness, p: &Palette, cx: &mut Context<Self>) -> Div {
        let providers = readiness.check(CheckId::Providers);
        let agent_ok = readiness.check(CheckId::Agent).status == CheckStatus::Ok;
        let content: AnyElement = match providers.status {
            CheckStatus::NotApplicable => note(
                if agent_ok {
                    "This agent does not manage provider sign-in. Its models are configured \
                     on the agent."
                } else {
                    "Start the agent first to see its providers."
                },
                p,
            )
            .into_any_element(),
            CheckStatus::Pending if !self.has_providers(readiness, cx) => {
                note("Checking providers…", p).into_any_element()
            }
            status => v_flex()
                .gap_3()
                .when(status == CheckStatus::Ok, |el| {
                    el.child(
                        h_flex()
                            .gap_2()
                            .px_3()
                            .py_2()
                            .rounded(px(10.))
                            .bg(p.success.opacity(0.1))
                            .text_sm()
                            .child(kit::icon(IconName::CircleCheck, 15., p.success))
                            .child("A provider is connected. You can add more or continue."),
                    )
                })
                .child(self.settings_providers(true, p, cx))
                .into_any_element(),
        };
        v_flex()
            .gap_4()
            .child(header(
                "Connect a provider",
                "Sign in or add an API key for at least one model provider.",
                p,
            ))
            .child(content)
    }

    fn has_providers(&self, readiness: &Readiness, cx: &App) -> bool {
        let store = self.store.read(cx);
        readiness
            .agent
            .as_deref()
            .and_then(|a| store.runtime(a))
            .is_some_and(|rt| !rt.auth_state.providers.is_empty())
    }

    /// The Model step's parts, each a child of the setup card.
    fn setup_model(
        &self,
        readiness: &Readiness,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let head = header(
            "Choose a model",
            "New sessions start with this model. QueryMT remembers it as the last used \
             model for this agent.",
            p,
        )
        .debug_selector(|| "setup-model-head".into());
        let models = readiness.check(CheckId::Models);
        // No agent, or no models yet: a note (and, with an agent, the ways
        // to get models) instead of the list.
        let Some(agent) = readiness
            .agent
            .clone()
            .filter(|_| models.status == CheckStatus::Ok)
        else {
            let message = match readiness.agent {
                None => "Start the agent first to see its models.",
                Some(_) => models.reason.as_deref().unwrap_or("Loading models…"),
            };
            let actions = readiness.agent.clone().map(|agent| {
                self.setup_model_actions(agent, models.status == CheckStatus::Pending, p, cx)
            });
            return whole(
                v_flex()
                    .gap_4()
                    .child(head)
                    .child(note(message, p))
                    .children(actions),
            );
        };
        let rows = self.model_picker.update(cx, |picker, cx| picker.rows(cx));
        vec![
            head.flex_none().into_any_element(),
            self.model_picker
                .update(cx, |picker, cx| picker.search(&agent, p, cx))
                .flex_none()
                .into_any_element(),
            {
                let list = v_flex()
                    .id("setup-model-list")
                    .flex_1()
                    .min_h_0()
                    .overflow_y_scroll()
                    .track_scroll(&self.model_picker.read(cx).scroll_handle())
                    .children(rows)
                    .map(|el| self.smooth_scroll.region("setup-model-list", el));
                // On the setup card's fill.
                let surface = p.surface;
                // Its full height when the window has room, less on a short
                // window: one scroller (the list), not one inside the card's.
                v_flex()
                    .debug_selector(|| "setup-model-list-frame".into())
                    .flex_shrink(1.)
                    .h(px(MODEL_LIST_H))
                    .min_h(px(MODEL_LIST_MIN_H))
                    .child(self.model_picker.update(cx, |picker, cx| {
                        picker.pinned_list(list, surface, px(0.), cx)
                    }))
                    .into_any_element()
            },
        ]
    }

    /// Refresh the models of `agent` (unless `refreshing`), or go back to the
    /// Providers step.
    fn setup_model_actions(
        &self,
        agent: String,
        refreshing: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        h_flex()
            .gap_2()
            .child(
                kit::flat_btn("setup-refresh-models", !refreshing, true, p)
                    .child(if refreshing {
                        kit::spinner("setup-models-spin", 13., p.muted).into_any_element()
                    } else {
                        kit::icon(IconName::RefreshCw, 14., p.text).into_any_element()
                    })
                    .child("Refresh models")
                    .when(!refreshing, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.refresh_models(&agent, cx))
                        }))
                    }),
            )
            .child(
                kit::flat_btn("setup-to-providers", true, true, p)
                    .child("Back to providers")
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.setup_go_to(Step::Providers, window, cx)
                    })),
            )
    }

    /// The Done step's state of check `id`.
    fn setup_summary(&self, readiness: &Readiness, id: CheckId) -> Summary {
        // The Model row also covers the model list: without models there
        // is nothing to pick.
        let done = match id {
            CheckId::Model => {
                readiness.check(CheckId::Models).done() && readiness.check(CheckId::Model).done()
            }
            id => readiness.check(id).done(),
        };
        let steps: &[Step] = match id {
            CheckId::Agent => &[Step::Agent],
            CheckId::Providers => &[Step::Providers],
            _ => &[Step::Model, Step::Providers],
        };
        if done {
            Summary::Ready
        } else if steps.iter().any(|s| self.setup.skipped.contains(s)) {
            Summary::Skipped
        } else {
            Summary::Missing
        }
    }

    fn setup_done(&self, readiness: &Readiness, p: &Palette, cx: &App) -> Div {
        let complete = readiness.complete();
        let sharing = (!cfg!(target_family = "wasm")).then(|| {
            let store = self.store.read(cx);
            if store.telemetry_enabled() {
                "Shared"
            } else {
                "Not shared"
            }
        });
        let rows = [
            (CheckId::Agent, "Agent"),
            (CheckId::Providers, "Providers"),
            (CheckId::Model, "Model"),
        ]
        .into_iter()
        .enumerate()
        .map(|(ix, (id, label))| {
            let state = self.setup_summary(readiness, id);
            h_flex()
                .justify_between()
                .gap_4()
                .py(px(9.))
                .text_sm()
                .when(ix > 0, |el| el.border_t_1().border_color(kit::subtle(p).0))
                .child(div().font_medium().child(label))
                .child(match state {
                    Summary::Ready => h_flex()
                        .gap_1p5()
                        .child(kit::icon(IconName::Check, 14., p.accent))
                        .child("Ready"),
                    Summary::Skipped => h_flex().text_color(p.muted).child("Skipped, not set up"),
                    Summary::Missing => h_flex().text_color(p.muted).child("Not set up"),
                })
        });
        v_flex()
            .gap_4()
            .child(hero(
                kit::boot_mark(88., p).into_any_element(),
                if complete {
                    "You're all set"
                } else {
                    "Almost there"
                },
                if complete {
                    "QueryMT is ready for your first session."
                } else {
                    "You can finish the remaining items later from the start screen."
                },
                p,
            ))
            .child(v_flex().children(rows))
            .children(sharing.map(|state| {
                h_flex()
                    .justify_between()
                    .gap_4()
                    .py(px(9.))
                    .text_sm()
                    .border_t_1()
                    .border_color(kit::subtle(p).0)
                    .child(div().font_medium().child("Usage data"))
                    .child(div().text_color(p.muted).child(state))
            }))
    }
}

/// `at` when `steps` lists it, else the next listed step after it.
fn listed_from(steps: &[Step], at: Step) -> Step {
    steps
        .iter()
        .copied()
        .find(|s| *s >= at)
        .unwrap_or(Step::Done)
}

/// A step body as one setup card child that keeps its content height (the
/// card scrolls it when the window is short).
fn whole(body: Div) -> Vec<AnyElement> {
    vec![body.flex_none().into_any_element()]
}

/// Whether `step` is done enough for Continue (Skip is always there).
fn setup_can_continue(step: Step, readiness: &Readiness) -> bool {
    match step {
        Step::Agent => readiness.check(CheckId::Agent).status == CheckStatus::Ok,
        Step::Providers => readiness.check(CheckId::Providers).done(),
        Step::Model => readiness.check(CheckId::Model).status == CheckStatus::Ok,
        _ => true,
    }
}

fn action_label(action: &CheckAction) -> &'static str {
    match action {
        CheckAction::RetryAgent(_) | CheckAction::RefreshProviders(_) => "Retry",
        CheckAction::AddAgent => "Add agent",
        CheckAction::OpenProviders => "Connect provider",
        CheckAction::RefreshModels(_) => "Refresh models",
        CheckAction::ChooseModel => "Choose model",
    }
}

fn header(title: &'static str, description: &'static str, p: &Palette) -> Div {
    v_flex()
        .gap_1()
        .child(div().text_lg().font_semibold().child(title))
        .child(div().text_sm().text_color(p.muted).child(description))
}

fn hero(mark: AnyElement, title: &'static str, description: &'static str, p: &Palette) -> Div {
    v_flex()
        .items_center()
        .gap_2()
        .child(mark)
        .child(div().text_xl().font_semibold().child(title))
        .child(
            div()
                .max_w(px(480.))
                .text_center()
                .text_sm()
                .text_color(p.muted)
                .child(description),
        )
}

fn note(text: &str, p: &Palette) -> Div {
    div()
        .text_sm()
        .text_color(p.muted)
        .child(SharedString::from(text.to_owned()))
}

fn error_strip(message: String, p: &Palette) -> Div {
    h_flex()
        .gap_2()
        .px_3()
        .py_2()
        .rounded(px(10.))
        .bg(p.danger.opacity(0.1))
        .text_sm()
        .child(kit::icon(IconName::TriangleAlert, 15., p.danger))
        .child(div().flex_1().min_w_0().child(message))
}

fn facts_list(facts: Vec<(&'static str, String)>, p: &Palette) -> Div {
    v_flex().children(facts.into_iter().enumerate().map(|(ix, (label, value))| {
        h_flex()
            .justify_between()
            .gap_4()
            .py(px(9.))
            .text_sm()
            .when(ix > 0, |el| el.border_t_1().border_color(kit::subtle(p).0))
            .child(div().font_medium().child(label))
            .child(div().min_w_0().truncate().text_color(p.muted).child(value))
    }))
}

#[cfg(test)]
mod tests {
    use super::{Page, QmtApp, Step};
    use gpui_kit::{AppContext as _, VisualTestContext, point, px};

    #[gpui_kit::test]
    fn first_run_opens_setup_and_skip_records_it(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;

        let mut store = crate::store::automations::schedule_ui_fixture();
        store.first_run = true;
        let (handle, app) = open(cx, 800., store);
        // The fixture's agent is connected but never loads models, so it
        // never settles: the cap decides, and setup is not complete.
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(app.read(cx).page, Page::Start));
        cx.executor()
            .advance_clock(super::FIRST_RUN_SETTLE_CAP + std::time::Duration::from_secs(1));
        cx.run_until_parked();
        cx.update(|cx| assert_eq!(app.read(cx).page, Page::Setup));
        cx.update_window(handle, |_, window, cx| {
            window.render_frame(cx);
            app.update(cx, |app, cx| {
                assert_eq!(app.setup_step(cx), Step::Welcome);
                app.setup_next(false, window, cx);
                assert_eq!(app.setup_step(cx), Step::UsageData);
                app.setup_next(false, window, cx);
                assert_eq!(app.setup_step(cx), Step::Appearance);
                app.setup_next(true, window, cx);
                assert!(app.setup.skipped.contains(&Step::Appearance));
            });
            window.render_frame(cx);
            app.update(cx, |app, cx| app.leave_setup(true, window, cx));
        })
        .unwrap();
        cx.update(|cx| {
            let app = app.read(cx);
            assert_eq!(app.page, Page::Start);
            let store = app.store.read(cx);
            assert!(!store.first_run && store.prefs().onboarding.done());
        });
    }

    /// The setup's Appearance step has the same two theme selects and the
    /// Theme swatch as Settings (spec: The theme selects mark the theme in use).
    #[gpui_kit::test]
    fn appearance_step_has_the_theme_selects_and_swatch(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;

        let (handle, app) = open(cx, 800., crate::store::automations::schedule_ui_fixture());
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.open_setup(Some(Step::Appearance), cx);
                assert_eq!(app.setup_step(cx), Step::Appearance);
            });
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| assert_eq!(app.read(cx).page, Page::Setup));
        for selector in [
            "theme-select-dark",
            "theme-select-light",
            "accent-theme",
            "accent-blue",
        ] {
            assert!(
                VisualTestContext::from_window(handle, cx)
                    .debug_bounds(selector)
                    .is_some(),
                "{selector} is on the setup page"
            );
        }
    }

    /// A provider list taller than the window scrolls inside the setup card;
    /// the step's actions stay in the window, so setup can go on.
    #[gpui_kit::test]
    fn long_provider_list_keeps_the_actions_in_the_window(cx: &mut gpui_kit::TestAppContext) {
        const WINDOW_H: f32 = 600.;
        let providers = (0..30).map(|i| provider(i, false)).collect();
        let (handle, app) = open(cx, WINDOW_H, auth_store(providers, false));
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(Some(Step::Providers), cx)));
        render(cx, handle);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let card = vcx.debug_bounds("setup-card").expect("setup card");
        let footer = vcx.debug_bounds("setup-footer").expect("setup actions");
        assert!(
            footer.bottom() <= px(WINDOW_H),
            "actions at {footer:?} are inside the {WINDOW_H}px window"
        );
        assert!(
            card.bottom() <= footer.top(),
            "card {card:?} ends above the actions {footer:?}"
        );
        assert!(
            card.top() >= px(0.),
            "card {card:?} starts inside the window"
        );
    }

    /// On a short window the model list gives up height (one scroller, not
    /// one inside the card's), and the step's heading and actions stay shown.
    #[gpui_kit::test]
    fn model_list_shrinks_to_a_short_window(cx: &mut gpui_kit::TestAppContext) {
        const WINDOW_H: f32 = 600.;
        let (handle, app) = open(cx, WINDOW_H, auth_store(vec![provider(0, true)], true));
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(Some(Step::Model), cx)));
        render(cx, handle);
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let card = vcx.debug_bounds("setup-card").expect("setup card");
        let head = vcx.debug_bounds("setup-model-head").expect("model heading");
        let list = vcx
            .debug_bounds("setup-model-list-frame")
            .expect("model list");
        let footer = vcx.debug_bounds("setup-footer").expect("setup actions");
        assert!(
            list.size.height < px(super::MODEL_LIST_H)
                && list.size.height >= px(super::MODEL_LIST_MIN_H),
            "list {list:?} shrank, within its minimum"
        );
        assert!(
            head.top() >= card.top() && list.bottom() <= card.bottom(),
            "heading {head:?} and list {list:?} fit the card {card:?} unscrolled"
        );
        assert!(
            footer.bottom() <= px(WINDOW_H),
            "actions {footer:?} are shown"
        );
    }

    /// A step opens at the top of the card, whatever the previous step was
    /// scrolled to.
    #[gpui_kit::test]
    fn each_step_starts_at_the_top_of_the_card(cx: &mut gpui_kit::TestAppContext) {
        // Short enough that both the provider list and the Model step
        // (at its list's minimum) overflow the card.
        const WINDOW_H: f32 = 450.;
        let providers = (0..30).map(|i| provider(i, i == 0)).collect();
        let (handle, app) = open(cx, WINDOW_H, auth_store(providers, true));
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(Some(Step::Providers), cx)));
        render(cx, handle);
        let scroll = app.read_with(cx, |app, _| app.setup.card_scroll.clone());
        scroll.set_offset(point(px(0.), -scroll.max_offset().y));
        render(cx, handle);
        assert!(scroll.offset().y < px(0.), "the provider list scrolled");

        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_next(false, window, cx));
        })
        .unwrap();
        render(cx, handle);
        cx.update(|cx| assert_eq!(app.read(cx).setup_step(cx), Step::Model));
        let mut vcx = VisualTestContext::from_window(handle, cx);
        let card = vcx.debug_bounds("setup-card").expect("setup card");
        let head = vcx.debug_bounds("setup-model-head").expect("model heading");
        let list = vcx.debug_bounds("setup-model-list-frame");
        assert_eq!(scroll.offset().y, px(0.), "Model starts at the top");
        assert!(
            scroll.max_offset().y > px(0.),
            "Model overflows here too: card {card:?}, head {head:?}, list {list:?}"
        );
        assert!(head.top() >= card.top(), "heading {head:?} is in view");
    }

    /// Continue waits for a usable provider, then for a chosen model; picking
    /// a model in the step makes it the launch model.
    #[gpui_kit::test]
    fn continue_waits_for_a_provider_then_a_model(cx: &mut gpui_kit::TestAppContext) {
        let mut expired = provider(0, false);
        expired.oauth_status = Some("expired".into());
        let (_, app) = open(
            cx,
            800.,
            auth_store(vec![expired, provider(1, false)], true),
        );
        let can = |cx: &mut gpui_kit::TestAppContext, step| {
            app.read_with(cx, |app, cx| {
                super::setup_can_continue(step, &app.store.read(cx).readiness())
            })
        };
        assert!(
            !can(cx, Step::Providers),
            "an expired sign-in is not usable"
        );
        cx.update(|cx| {
            app.read(cx).store.clone().update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").auth_state.providers[1].has_stored_api_key =
                    true;
            })
        });
        assert!(
            can(cx, Step::Providers),
            "an API key makes a provider usable"
        );

        assert!(!can(cx, Step::Model), "no model chosen yet");
        cx.update(|cx| app.update(cx, |app, cx| app.on_model_picked("openai/gpt-5", cx)));
        assert!(can(cx, Step::Model), "the picked model is chosen");
        app.read_with(cx, |app, cx| {
            let launch = app
                .store
                .read(cx)
                .prefs()
                .launch_models
                .get("test-agent")
                .cloned();
            assert_eq!(launch.as_deref(), Some("openai/gpt-5"));
        });
    }

    /// Done tells a ready check from a skipped and a missing one; the Model
    /// row counts a skipped Providers step (no provider, no models).
    #[gpui_kit::test]
    fn done_summary_tells_ready_skipped_and_missing(cx: &mut gpui_kit::TestAppContext) {
        use super::Summary::*;
        use crate::store::setup::CheckId;

        let (handle, app) = open(cx, 800., auth_store(vec![provider(0, false)], false));
        let summary = |cx: &mut gpui_kit::TestAppContext| {
            app.read_with(cx, |app, cx| {
                let readiness = app.store.read(cx).readiness();
                [CheckId::Agent, CheckId::Providers, CheckId::Model]
                    .map(|id| app.setup_summary(&readiness, id))
            })
        };
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(Some(Step::Providers), cx)));
        assert_eq!(summary(cx), [Ready, Missing, Missing]);
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_next(true, window, cx));
        })
        .unwrap();
        assert_eq!(summary(cx), [Ready, Skipped, Skipped]);
    }

    /// The Agent step leaving the list (every agent turned host-managed)
    /// does not move the user to another step; on it, the next one stands in.
    #[gpui_kit::test]
    fn agent_step_leaving_keeps_the_current_step(cx: &mut gpui_kit::TestAppContext) {
        let step = |cx: &mut gpui_kit::TestAppContext, app: &gpui_kit::Entity<QmtApp>| {
            app.read_with(cx, |app, cx| app.setup_step(cx))
        };

        let (handle, app) = open(cx, 800., auth_store(vec![provider(0, true)], true));
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(Some(Step::Providers), cx)));
        host_managed(cx, &app);
        assert!(!app.read_with(cx, |app, cx| app.setup_steps(cx).contains(&Step::Agent)));
        assert_eq!(step(cx, &app), Step::Providers);
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_next(false, window, cx));
        })
        .unwrap();
        assert_eq!(
            step(cx, &app),
            Step::Model,
            "Continue goes to the next step"
        );
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_back(window, cx));
        })
        .unwrap();
        assert_eq!(
            step(cx, &app),
            Step::Providers,
            "Back goes to the step before"
        );
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_back(window, cx));
        })
        .unwrap();
        assert_eq!(
            step(cx, &app),
            Step::Appearance,
            "Back passes over the unlisted Agent step"
        );

        let (_, app) = open(cx, 800., auth_store(vec![provider(0, true)], true));
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(Some(Step::Agent), cx)));
        host_managed(cx, &app);
        assert_eq!(
            step(cx, &app),
            Step::Providers,
            "the next step stands in for Agent"
        );
    }

    /// Back on the first step stays there.
    #[gpui_kit::test]
    fn back_on_the_first_step_stays(cx: &mut gpui_kit::TestAppContext) {
        let (handle, app) = open(cx, 800., auth_store(vec![provider(0, true)], true));
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(None, cx)));
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_back(window, cx));
        })
        .unwrap();
        cx.update(|cx| assert_eq!(app.read(cx).setup_step(cx), Step::Welcome));
    }

    // ---- rig ------------------------------------------------------------------

    /// Turn every agent host-managed, which drops the Agent step.
    fn host_managed(cx: &mut gpui_kit::TestAppContext, app: &gpui_kit::Entity<QmtApp>) {
        cx.update(|cx| {
            app.read(cx).store.clone().update(cx, |s, _| {
                s.configs_mut()
                    .iter_mut()
                    .for_each(|c| c.host_managed = true)
            })
        })
    }

    /// A connected agent that manages sign-in, with `providers`, and the
    /// fixture model catalog when `models` (none otherwise).
    fn auth_store(
        providers: Vec<crate::store::ProviderAuth>,
        models: bool,
    ) -> crate::store::AgentsStore {
        let mut store = if models {
            crate::store::launch::models_fixture(0)
        } else {
            crate::store::automations::schedule_ui_fixture()
        };
        let rt = store.runtime_mut_for_test("test-agent");
        rt.connection.capabilities = Some(serde_json::json!({ "features": { "auth": true } }));
        rt.auth_state.providers_loaded = true;
        rt.models_state.models_loaded = true;
        rt.auth_state.providers = providers;
        store
    }

    fn provider(i: usize, usable: bool) -> crate::store::ProviderAuth {
        crate::store::ProviderAuth {
            provider: format!("provider-{i}"),
            display_name: format!("Provider {i}"),
            oauth_status: usable.then(|| "connected".into()),
            ..Default::default()
        }
    }

    /// The app on `store` in a 1280 × `height` window.
    fn open(
        cx: &mut gpui_kit::TestAppContext,
        height: f32,
        store: crate::store::AgentsStore,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<QmtApp>) {
        use gpui_kit::{WindowBounds, WindowOptions, bounds, size};

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            let store = cx.new(|_| store);
            let options = WindowOptions {
                window_bounds: Some(WindowBounds::Windowed(bounds(
                    point(px(0.), px(0.)),
                    size(px(1280.), px(height)),
                ))),
                ..Default::default()
            };
            gpui_kit::open_window(options, cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        })
    }

    fn render(cx: &mut gpui_kit::TestAppContext, handle: gpui_kit::AnyWindowHandle) {
        use gpui_kit::test::TestWindowExt as _;
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    // ---- the usage data page ----

    /// A first run, open on the usage data page.
    fn usage_page(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<QmtApp>) {
        let mut store = crate::store::automations::schedule_ui_fixture();
        store.first_run = true;
        let (handle, app) = open(cx, 900., store);
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(Some(Step::UsageData), cx)));
        render(cx, handle);
        (handle, app)
    }

    fn choice(cx: &mut gpui_kit::TestAppContext, app: &gpui_kit::Entity<QmtApp>) -> Option<bool> {
        cx.update(|cx| app.read(cx).store.read(cx).prefs().telemetry)
    }

    #[gpui_kit::test]
    fn the_usage_data_page_comes_right_after_welcome(cx: &mut gpui_kit::TestAppContext) {
        let (_, app) = usage_page(cx);
        cx.update(|cx| {
            let steps = app.read(cx).setup_steps(cx);
            assert_eq!(steps[..2], [Step::Welcome, Step::UsageData]);
            assert_eq!(Step::UsageData.label(), "Usage data");
        });
    }

    #[gpui_kit::test]
    fn the_page_shows_the_switch_on_and_shares_nothing_until_continue(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let (handle, app) = usage_page(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("usage-data-switch").is_some());
        // Preset on, but not recorded: nothing is shared yet.
        assert_eq!(choice(cx, &app), None);
        cx.update(|cx| {
            let app = app.read(cx);
            assert!(!app.setup.usage_data_off);
            assert!(!app.store.read(cx).telemetry_enabled());
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_next(false, window, cx));
        })
        .unwrap();
        assert_eq!(choice(cx, &app), Some(true));
    }

    #[gpui_kit::test]
    fn turning_it_off_on_the_page_is_recorded_on_continue(cx: &mut gpui_kit::TestAppContext) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let (handle, app) = usage_page(cx);
        cx.update(|cx| app.update(cx, |app, cx| app.set_usage_data(false, true, cx)));
        assert_eq!(choice(cx, &app), None, "held until the user moves on");
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_next(false, window, cx));
        })
        .unwrap();
        assert_eq!(choice(cx, &app), Some(false));
    }

    #[gpui_kit::test]
    fn skipping_the_page_keeps_the_default(cx: &mut gpui_kit::TestAppContext) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let (handle, app) = usage_page(cx);
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.setup_next(true, window, cx));
        })
        .unwrap();
        assert_eq!(choice(cx, &app), Some(true));
    }

    #[gpui_kit::test]
    fn leaving_setup_from_the_page_honours_a_switch_turned_off(cx: &mut gpui_kit::TestAppContext) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let (handle, app) = usage_page(cx);
        cx.update(|cx| app.update(cx, |app, cx| app.set_usage_data(false, true, cx)));
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.leave_setup(true, window, cx));
        })
        .unwrap();
        assert_eq!(choice(cx, &app), Some(false));
    }

    #[gpui_kit::test]
    fn skipping_setup_before_the_page_takes_the_default(cx: &mut gpui_kit::TestAppContext) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let mut store = crate::store::automations::schedule_ui_fixture();
        store.first_run = true;
        let (handle, app) = open(cx, 900., store);
        cx.update(|cx| app.update(cx, |app, cx| app.open_setup(None, cx)));
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.leave_setup(true, window, cx));
        })
        .unwrap();
        assert_eq!(choice(cx, &app), Some(true));
    }

    #[gpui_kit::test]
    fn the_choice_changed_later_applies_at_once(cx: &mut gpui_kit::TestAppContext) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let (_, app) = usage_page(cx);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                app.set_usage_data(true, true, cx);
                app.commit_usage_choice(cx);
            })
        });
        assert_eq!(choice(cx, &app), Some(true));
        // Back on the page after the choice was made: flipping records it.
        cx.update(|cx| app.update(cx, |app, cx| app.set_usage_data(false, true, cx)));
        assert_eq!(choice(cx, &app), Some(false));
    }

    #[gpui_kit::test]
    fn settings_hides_the_details_behind_the_info_icon(cx: &mut gpui_kit::TestAppContext) {
        let mut store = crate::store::automations::schedule_ui_fixture();
        store.prefs_mut().telemetry = Some(true);
        let (handle, app) = open(cx, 2400., store);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings.tab = super::super::settings::SettingsTab::General;
            })
        });
        render(cx, handle);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("usage-data-info").is_some());
        assert!(vcx.debug_bounds("usage-data-details").is_none());
        let info = vcx.debug_bounds("usage-data-info").unwrap();
        vcx.simulate_click(info.center(), gpui_kit::Modifiers::none());
        assert!(vcx.debug_bounds("usage-data-details").is_some());
        let info = vcx.debug_bounds("usage-data-info").unwrap();
        vcx.simulate_click(info.center(), gpui_kit::Modifiers::none());
        assert!(vcx.debug_bounds("usage-data-details").is_none());
    }

    #[gpui_kit::test]
    fn the_setup_page_shows_the_details(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _app) = usage_page(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("usage-data-details").is_some());
    }

    #[gpui_kit::test]
    fn settings_has_the_switch_and_offers_a_restart_for_agents_on_the_old_value(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        if crate::usage_data::env_forbids() {
            return;
        }
        let mut store = crate::store::automations::schedule_ui_fixture();
        store.prefs_mut().telemetry = Some(false);
        store.use_local_agent_for_test(false);
        let (handle, app) = open(cx, 2400., store);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings.tab = super::super::settings::SettingsTab::General;
            })
        });
        render(cx, handle);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("usage-data-switch").is_some());
        assert!(vcx.debug_bounds("usage-data-restart-row").is_none());
        drop(vcx);
        // Turned on in Settings: it records at once, and the agent started
        // under the old value is offered a restart.
        cx.update(|cx| app.update(cx, |app, cx| app.set_usage_data(true, false, cx)));
        assert_eq!(choice(cx, &app), Some(true));
        render(cx, handle);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("usage-data-restart").is_some());
    }
}
