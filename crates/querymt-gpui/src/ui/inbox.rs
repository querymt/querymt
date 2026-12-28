//! Inbox: permission and input (elicitation) requests. Cards render here and
//! inline in the session view, following the desktop `InboxRequestCard`:
//! radio / checkbox option rows with descriptions, "Custom answer…", resolved
//! cards that keep the submitted answer, offline and rejected-answer states.

use gpui_kit::assets::IconName;
use gpui_kit::component::clipboard::Clipboard;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::scroll::{Scrollbar, ScrollbarAxis, ScrollbarMode};
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;
use serde_json::{Value, json};

use std::collections::HashMap;

use super::mesh::panel;
use super::{Page, QmtApp, kit, segment_bar};
use crate::session::open::{SessionKey, SessionRef};
use crate::store::requests::{
    ACTION_BACK, ACTION_NEXT, FieldDraft, FieldKind, FieldOption, FormField, PendingRequest,
    RequestKind, RequestStatus, StepState,
};
use crate::store::{AgentsStore, SessionSummary};
use crate::theme::{Palette, palette};
use crate::util::{now_ms, workspace_name};

fn ago(ms: f64) -> String {
    let secs = ((now_ms() - ms) / 1000.).max(0.) as u64;
    match secs {
        0..60 => "just now".into(),
        60..3600 => format!("{}m ago", secs / 60),
        _ => format!("{}h ago", secs / 3600),
    }
}

/// Desktop surface tokens the palette has no slot for.
#[derive(Clone, Copy)]
struct Tones {
    pill: Hsla,
    pill_hover: Hsla,
    row_hover: Hsla,
    selected: Hsla,
    subtle: Hsla,
    danger_bg: Hsla,
    danger_border: Hsla,
}

/// Fill and border of a permission request's command summary. Over a material
/// (`!overlay_shadow`) it is one faint `chip` fill with no border, so it does
/// not darken the card again; otherwise `bg` with its `border`.
fn summary_fill(p: &Palette) -> (Hsla, Option<Hsla>) {
    if p.overlay_shadow() {
        (p.bg, Some(p.border))
    } else {
        (p.chip, None)
    }
}

fn permission_detail(req: &PendingRequest, store: &AgentsStore, cx: &App) -> String {
    if let RequestKind::Permission {
        tool_call_id: Some(id),
        accept: None,
        ..
    } = &req.kind
        && let Some(session) = &req.session_id
        && let Some(Some(name)) =
            store.with_session(&SessionKey::new(&req.agent_id, session), cx, |view| {
                view.tool(id)?.title.strip_prefix("Run ").map(str::to_owned)
            })
        && !name.is_empty()
        && req.title.strip_prefix("Run ") != Some(name.as_str())
    {
        // A hook can replace the request title with a reason; the matching
        // transcript entry still carries the name from the tool-call start.
        return format!("{} Tool: {name}.", req.detail);
    }
    req.detail.clone()
}

/// What one request card shows, resolved from the store once.
struct CardView {
    key: String,
    req: PendingRequest,
    /// The question on screen of a stepped card that is open for answers.
    step: Option<usize>,
    /// The header's line under the title: the request's message, or on a
    /// stepped card the question on screen, as a single question reads.
    detail: String,
    page: bool,
    collapsed: bool,
    collapsed_default: bool,
    pending: bool,
    offline: bool,
    locked: bool,
    flat: bool,
    show_agent: bool,
    agent_name: String,
    summary: Option<SessionSummary>,
    accepted: Option<crate::session::accept::DelegationRef>,
    p: Palette,
    t: Tones,
}

fn tones(p: &Palette) -> Tones {
    // White overlays are the built-in dark theme's; others tint with their text.
    let ink = if p.dark && p.builtin() {
        white()
    } else {
        p.text
    };
    let neutral = if p.dark && p.builtin() {
        white()
    } else if p.dark {
        p.text
    } else {
        p.muted
    };
    Tones {
        pill: neutral.opacity(if p.dark { 0.045 } else { 0.07 }),
        pill_hover: neutral.opacity(if p.dark { 0.09 } else { 0.13 }),
        row_hover: ink.opacity(0.055),
        selected: p.accent.opacity(if p.dark { 0.10 } else { 0.13 }),
        subtle: ink.opacity(if p.dark { 0.075 } else { 0.09 }),
        danger_bg: p.danger.opacity(if p.dark { 0.08 } else { 0.10 }),
        danger_border: p.danger.opacity(0.24),
    }
}

/// Files of an acceptance listed before "N more files".
const ACCEPT_FILES: usize = 8;

/// Corner radius of a request card.
const CARD_RADIUS: f32 = 12.;

/// Height of a stepped question card's progress bar, a strip along the
/// card's top edge, the card's full width.
const STEP_BAR: f32 = 9.;

/// What an acceptance asks to merge: the delegation's objective and
/// delegate (when the session knows them), the result commit, and the files
/// the agent's review says it changes.
fn accept_body(
    ask: &crate::session::accept::AcceptAsk,
    delegation: Option<&crate::session::accept::DelegationRef>,
    p: &Palette,
    t: &Tones,
    flat: bool,
    cx: &App,
) -> AnyElement {
    let mono = kit::mono_family(cx);
    let code = kit::mono_px(cx, 12.);
    let commit = ask
        .result_commit
        .as_deref()
        .unwrap_or(&ask.args.result_commit);
    let objective = delegation.and_then(|d| d.objective.clone());
    let agent = delegation.and_then(|d| d.agent.clone());
    // As the transcript's card lists them: the folder dim, the name bright,
    // the change as a letter.
    let files = ask.changed.iter().take(ACCEPT_FILES).map(|c| {
        let (dir, name) = kit::split_path(&c.path);
        let (mark, tone) = kit::change_mark(&c.kind, p);
        h_flex()
            .gap_2()
            .child(
                h_flex()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .when(!dir.is_empty(), |el| {
                        el.child(
                            div()
                                .min_w_0()
                                .truncate()
                                .text_color(p.dim)
                                .child(dir.to_owned()),
                        )
                    })
                    .child(div().flex_none().child(name.to_owned())),
            )
            .child(
                div()
                    .flex_none()
                    .w(code)
                    .font_semibold()
                    .text_color(tone)
                    .child(mark),
            )
    });
    let hidden = ask.changed.len().saturating_sub(ACCEPT_FILES);
    v_flex()
        .debug_selector(|| "accept-request".into())
        .mt_3()
        .gap_2()
        .child(
            h_flex()
                .gap_2()
                .items_start()
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_sm()
                        .text_color(if objective.is_some() { p.text } else { p.muted })
                        .child(
                            objective.unwrap_or_else(|| {
                                format!("Delegation {}", ask.args.delegation_id)
                            }),
                        ),
                )
                .children(agent.map(|agent| badge(agent, flat, p, t))),
        )
        .child(
            h_flex()
                .gap_2()
                .text_xs()
                .text_color(p.dim)
                .child("result")
                .child(
                    div()
                        .font_family(mono.clone())
                        .text_size(code)
                        .text_color(p.muted)
                        .child(crate::session::worktree_reply::short_sha(commit)),
                ),
        )
        .when(!ask.changed.is_empty(), |el| {
            el.child(
                v_flex()
                    .debug_selector(|| "accept-request-files".into())
                    .gap_0p5()
                    .font_family(mono.clone())
                    .text_size(code)
                    .text_color(p.text)
                    .children(files)
                    .when(hidden > 0, |el| {
                        el.child(div().text_color(p.dim).child(format!(
                            "… {hidden} more {}",
                            if hidden == 1 { "file" } else { "files" }
                        )))
                    }),
            )
        })
        .when(ask.reviewed && ask.changed.is_empty(), |el| {
            el.child(
                div()
                    .text_xs()
                    .text_color(p.dim)
                    .child("The result changes no files."),
            )
        })
        .into_any_element()
}

/// Desktop `.badge` (`flat`: the Inbox page's faint-fill variant).
fn badge(text: impl Into<SharedString>, flat: bool, p: &Palette, t: &Tones) -> Div {
    h_flex()
        .flex_none()
        .px(kit::rpx(10.4))
        .py(kit::rpx(3.2))
        .rounded_full()
        .border_1()
        .text_xs()
        .map(|el| {
            if flat {
                el.border_color(transparent_black())
                    .bg(t.pill_hover)
                    .text_color(p.dim)
            } else {
                el.border_color(p.border)
                    .bg(p.status_muted.opacity(if p.dark { 0.045 } else { 0.08 }))
                    .text_color(p.muted)
            }
        })
        .child(text.into())
}

/// Desktop `.action-btn` (`primary`: accent fill; `flat`: Inbox page fill).
fn card_btn(
    id: impl Into<ElementId>,
    label: impl Into<SharedString>,
    primary: bool,
    flat: bool,
    enabled: bool,
    p: &Palette,
    t: &Tones,
) -> Stateful<Div> {
    let (bg, border, fg, hover_bg, hover_border) = if primary {
        (p.accent, p.accent, white(), p.accent_hover, p.accent_hover)
    } else if flat {
        (
            t.pill,
            transparent_black(),
            p.text,
            t.pill_hover,
            transparent_black(),
        )
    } else {
        (p.card, p.border, p.text, p.card_hover, p.border_strong)
    };
    h_flex()
        .id(id)
        .flex_none()
        .justify_center()
        .h(kit::rpx(36.))
        .px(kit::rpx(15.2))
        .rounded(kit::rpx(8.))
        .border_1()
        .border_color(border)
        .bg(bg)
        .text_color(fg)
        .text_size(kit::rpx(13.1))
        .font_weight(FontWeight(550.))
        .child(label.into())
        .map(|el| {
            if enabled {
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover_bg).border_color(hover_border))
            } else {
                el.opacity(0.55)
            }
        })
}

/// One choice row: radio (`multi == false`) or checkbox, label and description
/// (desktop `.elicitation-option-row`).
#[expect(
    clippy::too_many_arguments,
    reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
)]
fn option_row(
    id: ElementId,
    multi: bool,
    checked: bool,
    label: impl Into<SharedString>,
    description: Option<SharedString>,
    custom: bool,
    locked: bool,
    flat: bool,
    p: &Palette,
    t: &Tones,
) -> Stateful<Div> {
    let indicator = div()
        .flex_none()
        .mt(kit::rpx(2.))
        .size(kit::rpx(16.))
        .flex()
        .items_center()
        .justify_center()
        .border_1()
        .map(|el| {
            if multi {
                el.rounded(kit::rpx(5.6))
                    .border_color(if checked { p.accent } else { p.border_strong })
                    .bg(if checked { p.accent } else { p.card })
                    .when(checked, |el| {
                        el.child(kit::icon(IconName::Check, 12., white()))
                    })
            } else {
                el.rounded_full()
                    .border_color(if checked { p.accent } else { p.border_strong })
                    .bg(p.card)
                    .when(checked, |el| {
                        el.child(div().size(kit::rpx(8.)).rounded_full().bg(p.accent))
                    })
            }
        });
    // A selected option is marked by its fill alone, without a border.
    let checked_bg = if flat { t.pill_hover } else { t.selected };
    let hover_bg = if flat { t.pill_hover } else { t.row_hover };
    h_flex()
        .id(id)
        .w_full()
        .min_w_0()
        .items_start()
        .gap(kit::rpx(9.6))
        .px(kit::rpx(9.6))
        .py(kit::rpx(6.))
        .rounded(kit::rpx(8.))
        .border_1()
        .border_color(transparent_black())
        .when(checked, |el| el.bg(checked_bg))
        .map(|el| {
            if locked {
                el.opacity(0.55)
            } else if checked {
                el.cursor_pointer()
            } else {
                el.cursor_pointer().hover(move |s| s.bg(hover_bg))
            }
        })
        .child(indicator)
        .child(
            v_flex()
                .min_w_0()
                .gap(kit::rpx(2.))
                .child(
                    div()
                        .text_size(kit::rpx(14.))
                        .font_weight(if custom {
                            FontWeight(450.)
                        } else {
                            FontWeight::MEDIUM
                        })
                        .text_color(p.text)
                        .child(label.into()),
                )
                .when_some(description, |el, d| {
                    el.child(div().text_xs().text_color(p.dim).child(d))
                }),
        )
}

/// The `— OR —` divider above "Custom answer…".
fn or_divider(t: &Tones, p: &Palette) -> Div {
    h_flex()
        .w_full()
        .gap(kit::rpx(10.4))
        .px(kit::rpx(9.6))
        .child(div().flex_1().h(px(1.)).bg(t.subtle))
        .child(
            div()
                .text_size(kit::rpx(11.2))
                .font_medium()
                .text_color(p.dim)
                .child("OR"),
        )
        .child(div().flex_1().h(px(1.)).bg(t.subtle))
}

/// The text an input shows for a draft value.
fn value_text(v: &Value) -> String {
    match v {
        Value::Null => String::new(),
        Value::String(s) => s.clone(),
        Value::Array(items) => items
            .iter()
            .map(|i| {
                i.as_str()
                    .map(str::to_owned)
                    .unwrap_or_else(|| i.to_string())
            })
            .collect::<Vec<_>>()
            .join(", "),
        other => other.to_string(),
    }
}

/// Which requests a surface lists.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum RequestFilter {
    /// Every request, newest first (the Inbox page).
    All,
    /// The pending requests of one session (a session pane).
    Session(SessionKey),
}

/// What the cards ask of the surface that shows them.
#[derive(Clone, Debug)]
pub(super) enum RequestCardsEvent {
    /// "Open session" on an Inbox card.
    OpenSession(SessionRef),
}

/// The state of the request cards of one surface: the form inputs the user
/// types into and which cards are folded. The Inbox page and every session
/// pane own one, so they never share a half-typed answer's input.
pub(super) struct RequestCards {
    store: Entity<AgentsStore>,
    form_inputs: HashMap<(String, usize, bool), (Entity<InputState>, Subscription)>,
    argument_scrolls: HashMap<String, ScrollHandle>,
    /// Cards the user expanded / collapsed (others use the default).
    collapsed: HashMap<String, bool>,
    /// The question on screen of each stepped card, with the `received_ms`
    /// of the request it belongs to: a re-delivery keeps both, a new
    /// request under the same key starts again at the first question.
    steps: HashMap<String, (f64, usize)>,
    _store: Subscription,
}

impl EventEmitter<RequestCardsEvent> for RequestCards {}

impl RequestCards {
    pub(super) fn new(store: Entity<AgentsStore>, cx: &mut Context<Self>) -> Self {
        let observed = cx.observe(&store, |this, store, cx| {
            // Drop inputs of requests that left the inbox.
            let s = store.read(cx);
            this.form_inputs
                .retain(|(k, _, _), _| s.requests().iter().any(|r| &r.key == k));
            this.argument_scrolls
                .retain(|k, _| s.requests().iter().any(|r| &r.key == k));
            this.collapsed
                .retain(|k, _| s.requests().iter().any(|r| &r.key == k));
            this.steps
                .retain(|k, _| s.requests().iter().any(|r| &r.key == k));
            cx.notify();
        });
        Self {
            store,
            form_inputs: HashMap::new(),
            argument_scrolls: HashMap::new(),
            collapsed: HashMap::new(),
            steps: HashMap::new(),
            _store: observed,
        }
    }

    /// The question on screen of `req` (the first one unless the user moved).
    pub(super) fn step(&self, req: &PendingRequest) -> usize {
        let last = req.fields().len().saturating_sub(1);
        match self.steps.get(&req.key) {
            Some(&(received, step)) if received == req.received_ms => step.min(last),
            _ => 0,
        }
    }

    /// Show question `step` of the card of `key`.
    fn go_to_step(&mut self, key: &str, step: usize, cx: &mut Context<Self>) {
        let Some(req) = self.store.read(cx).requests().iter().find(|r| r.key == key) else {
            return;
        };
        let step = step.min(req.fields().len().saturating_sub(1));
        self.steps.insert(key.to_string(), (req.received_ms, step));
        cx.notify();
    }

    /// The card's primary action, as Enter runs it: Next before the last
    /// question of a stepped card, otherwise Submit.
    fn primary_action(&mut self, key: &str, cx: &mut Context<Self>) {
        let Some(req) = self.store.read(cx).requests().iter().find(|r| r.key == key) else {
            return;
        };
        let next = req.stepped() && self.step(req) + 1 < req.fields().len();
        self.request_action(key, if next { ACTION_NEXT } else { "accept" }, cx);
    }

    /// Keys of the requests `filter` lists.
    pub(super) fn keys(&self, filter: &RequestFilter, cx: &App) -> Vec<String> {
        let store = self.store.read(cx);
        match filter {
            RequestFilter::All => {
                let mut keys: Vec<(f64, String)> = store
                    .requests()
                    .iter()
                    .map(|r| (r.received_ms, r.key.clone()))
                    .collect();
                keys.sort_by(|a, b| b.0.total_cmp(&a.0));
                keys.into_iter().map(|(_, key)| key).collect()
            }
            RequestFilter::Session(session) => store
                .requests()
                .iter()
                .filter(|r| {
                    r.is_pending()
                        && r.agent_id == session.agent.as_str()
                        && r.session_id.as_deref() == Some(session.session.as_str())
                })
                .map(|r| r.key.clone())
                .collect(),
        }
    }

    /// Text input of one field (`custom`: its "Custom answer…" input). Typing
    /// updates the request's draft in the store, so nothing is lost when the
    /// card re-renders or the question is re-delivered.
    fn draft_input(
        &mut self,
        req: &PendingRequest,
        field: usize,
        custom: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<InputState> {
        let slot = (req.key.clone(), field, custom);
        if let Some((e, _)) = self.form_inputs.get(&slot) {
            return e.clone();
        }
        let kind = req.fields().get(field).map(|f| f.kind);
        let draft = req.drafts.get(field).cloned().unwrap_or_default();
        let initial = if custom {
            draft.custom.unwrap_or_default()
        } else {
            value_text(&draft.value)
        };
        let e = cx.new(|cx| {
            let state = InputState::new(window, cx).default_value(initial);
            if custom {
                state.placeholder("Custom answer…")
            } else {
                state
            }
        });
        let key = req.key.clone();
        let sub = cx.subscribe_in(&e, window, move |this, state, ev: &InputEvent, _, cx| {
            match ev {
                InputEvent::Change => {
                    let text = state.read(cx).value().to_string();
                    let array = kind == Some(FieldKind::Array);
                    let draft = if custom {
                        FieldDraft {
                            value: if array { json!([]) } else { Value::from("") },
                            custom: Some(text),
                        }
                    } else if array {
                        FieldDraft {
                            value: Value::Array(
                                text.split(',')
                                    .map(str::trim)
                                    .filter(|s| !s.is_empty())
                                    .map(Value::from)
                                    .collect(),
                            ),
                            custom: None,
                        }
                    } else {
                        FieldDraft {
                            value: Value::from(text),
                            custom: None,
                        }
                    };
                    this.store
                        .update(cx, |s, cx| s.set_draft(&key, field, draft, cx));
                }
                // Enter in a custom answer submits, as in the desktop app
                // (or goes on to the next question of a stepped card).
                InputEvent::PressEnter { shift: false, .. } if custom => {
                    this.primary_action(&key, cx);
                }
                _ => {}
            }
        });
        self.form_inputs.insert(slot, (e.clone(), sub));
        e
    }

    /// Run a card button: a permission option, or accept / decline / cancel,
    /// or Next on a stepped question card.
    pub(super) fn request_action(&mut self, key: &str, action: &str, cx: &mut Context<Self>) {
        let Some(req) = self.store.read(cx).requests().iter().find(|r| r.key == key) else {
            return;
        };
        if req.stepped() && req.answerable() {
            if action == ACTION_NEXT || action == ACTION_BACK {
                let step = self.step(req);
                let to = if action == ACTION_NEXT {
                    step + 1
                } else {
                    step.saturating_sub(1)
                };
                self.go_to_step(key, to, cx);
                return;
            }
            // Submit with a question left open shows that question; the
            // store refuses the answer and says what is missing.
            if action == "accept"
                && let Some(open) = req.first_incomplete()
            {
                self.go_to_step(key, open, cx);
            }
        }
        let Some(req) = self.store.read(cx).requests().iter().find(|r| r.key == key) else {
            return;
        };
        match &req.kind {
            RequestKind::Permission { .. } => {
                self.store
                    .update(cx, |s, cx| s.answer_permission(key, action, cx));
            }
            RequestKind::Elicitation { url, .. } => {
                if action == "accept"
                    && let Some(url) = url.clone()
                {
                    cx.open_url(&url);
                }
                self.store
                    .update(cx, |s, cx| s.answer_elicitation(key, action, cx));
            }
        }
    }

    /// The control and description of one form field.
    #[expect(
        clippy::too_many_arguments,
        reason = "debt: group the parameters into a view struct (ARGUMENT_DEBT in source_budget_tests.rs)"
    )]
    fn field_block(
        &mut self,
        req: &PendingRequest,
        fix: usize,
        field: &FormField,
        locked: bool,
        flat: bool,
        p: &Palette,
        t: &Tones,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let draft = req.drafts.get(fix).cloned().unwrap_or_default();
        let custom_active = draft.custom.is_some();
        let key = req.key.clone();
        let submitted = req.submitted();
        let set = move |this: &mut Self, draft: FieldDraft, cx: &mut Context<Self>| {
            this.store
                .update(cx, |s, cx| s.set_draft(&key, fix, draft, cx));
        };

        let label = {
            let text = format!("{}{}", field.label, if field.required { " *" } else { "" });
            if flat {
                div()
                    .text_size(kit::rpx(12.8))
                    .font_semibold()
                    .text_color(p.text)
                    .child(text)
            } else {
                div()
                    .text_xs()
                    .text_color(p.muted)
                    .child(text.to_uppercase())
            }
        };

        let control: AnyElement = match field.kind {
            FieldKind::Boolean => {
                let on = draft.value.as_bool().unwrap_or(false);
                let set = set.clone();
                option_row(
                    kit::keyed("req-bool", format!("{}/{fix}", req.key)),
                    true,
                    on,
                    if on { "Yes" } else { "No" },
                    None,
                    false,
                    locked,
                    flat,
                    p,
                    t,
                )
                .when(!locked, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        set(
                            this,
                            FieldDraft {
                                value: Value::Bool(!on),
                                custom: None,
                            },
                            cx,
                        )
                    }))
                })
                .into_any_element()
            }
            _ if !field.options.is_empty() => {
                let multi = field.kind == FieldKind::Array;
                let selected: Vec<String> = if custom_active {
                    Vec::new()
                } else if multi {
                    draft
                        .value
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(|v| v.as_str().map(str::to_owned))
                        .collect()
                } else {
                    draft
                        .value
                        .as_str()
                        .map(str::to_owned)
                        .into_iter()
                        .collect()
                };
                // A submitted card shows only what was chosen.
                let visible: Vec<&FieldOption> = field
                    .options
                    .iter()
                    .filter(|o| !submitted || selected.contains(&o.value))
                    .collect();
                let mut rows: Vec<AnyElement> = Vec::new();
                for o in visible {
                    let checked = selected.contains(&o.value);
                    let (set, value, current) = (set.clone(), o.value.clone(), selected.clone());
                    rows.push(
                        option_row(
                            kit::keyed("req-opt", format!("{}/{fix}/{}", req.key, o.value)),
                            multi,
                            checked,
                            o.label.clone(),
                            o.description.clone().map(Into::into),
                            false,
                            locked,
                            flat,
                            p,
                            t,
                        )
                        .debug_selector(|| format!("request-option:{fix}:{}:{checked}", o.value))
                        .when(!locked, |el| {
                            el.on_click(cx.listener(move |this, _, _, cx| {
                                let value = if multi {
                                    let mut next = current.clone();
                                    if checked {
                                        next.retain(|v| *v != value);
                                    } else {
                                        next.push(value.clone());
                                    }
                                    json!(next)
                                } else {
                                    Value::from(value.clone())
                                };
                                set(
                                    this,
                                    FieldDraft {
                                        value,
                                        custom: None,
                                    },
                                    cx,
                                );
                            }))
                        })
                        .into_any_element(),
                    );
                }
                if field.allow_custom && (!locked || custom_active) {
                    let (set, req2) = (set.clone(), req.clone());
                    let empty = if multi { json!([]) } else { Value::from("") };
                    rows.push(
                        v_flex()
                            .gap(kit::rpx(4.5))
                            .when(!locked, |el| el.child(or_divider(t, p)))
                            .child(
                                option_row(
                                    kit::keyed("req-custom", format!("{}/{fix}", req.key)),
                                    multi,
                                    custom_active,
                                    "Custom answer…",
                                    Some("Type a different response.".into()),
                                    true,
                                    locked,
                                    flat,
                                    p,
                                    t,
                                )
                                .when(!locked, |el| {
                                    el.on_click(cx.listener(move |this, _, window, cx| {
                                        if custom_active && multi {
                                            set(
                                                this,
                                                FieldDraft {
                                                    value: json!([]),
                                                    custom: None,
                                                },
                                                cx,
                                            );
                                            return;
                                        }
                                        if custom_active {
                                            return;
                                        }
                                        let input = this.draft_input(&req2, fix, true, window, cx);
                                        let text = input.read(cx).value().to_string();
                                        set(
                                            this,
                                            FieldDraft {
                                                value: empty.clone(),
                                                custom: Some(text),
                                            },
                                            cx,
                                        );
                                        input.update(cx, |s, cx| s.focus(window, cx));
                                    }))
                                }),
                            )
                            .into_any_element(),
                    );
                }
                let list = v_flex().gap(kit::rpx(2.)).min_w_0().children(rows);
                if custom_active {
                    let input = self.draft_input(req, fix, true, window, cx);
                    v_flex()
                        .gap_2()
                        .child(list)
                        .child(kit::input(&input).disabled(locked))
                        .into_any_element()
                } else {
                    list.into_any_element()
                }
            }
            _ => {
                let input = self.draft_input(req, fix, false, window, cx);
                kit::input(&input).disabled(locked).into_any_element()
            }
        };

        // The question already in the header is not repeated: a single
        // question's message, or the question on screen of a stepped card.
        let in_header = req.stepped() && !locked;
        let description = field
            .description
            .clone()
            .filter(|d| !in_header && d.trim() != req.detail.trim());
        v_flex()
            .debug_selector(move || format!("request-field:{fix}"))
            .gap_2()
            .min_w_0()
            .child(label)
            .child(control)
            .when_some(description, |el, d| {
                el.child(
                    div()
                        .debug_selector(move || format!("request-description:{fix}"))
                        .text_xs()
                        .text_color(p.muted)
                        .child(d),
                )
            })
            .into_any_element()
    }

    /// The progress bar of a stepped question card: one section per question
    /// (answered, on screen, open), in the quick panel's segmented-bar look
    /// but taller. A section shows its question when clicked and names it in
    /// a tooltip.
    fn step_bar(
        req: &PendingRequest,
        step: usize,
        radius: f32,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let states = req.step_states(step);
        let n = states.len();
        let sections = states.into_iter().enumerate().map(|(i, state)| {
            let (colour, hover) = match state {
                StepState::Done => (p.accent, p.accent.opacity(0.8)),
                StepState::Current => (p.accent_hover, p.accent_hover),
                StepState::Pending => (p.accent.opacity(0.22), p.accent.opacity(0.4)),
            };
            let group = SharedString::from(format!("req-step-{}/{i}", req.key));
            let header = req
                .fields()
                .get(i)
                .map(|f| f.label.clone())
                .unwrap_or_default();
            let key = req.key.clone();
            let current = state == StepState::Current;
            // The fill is as tall as the card's corners and cut to the bar's
            // height, so the two ends follow the card's rounded top corners.
            let fill = div()
                .h(kit::rpx(2. * radius))
                .w_full()
                .bg(colour)
                .group_hover(group.clone(), move |s| s.bg(hover))
                .when(i == 0, |el| el.rounded_tl(kit::rpx(radius)))
                .when(i + 1 == n, |el| el.rounded_tr(kit::rpx(radius)));
            div()
                .id(kit::keyed("req-step", format!("{}/{i}", req.key)))
                .debug_selector(move || format!("request-step:{i}:{}", state.as_str()))
                .group(group)
                .flex_1()
                .min_w_0()
                .h(kit::rpx(STEP_BAR))
                .overflow_hidden()
                .child(fill)
                .tooltip(move |window, cx| kit::wrap_tip(header.clone()).build(window, cx))
                .when(!current, |el| {
                    el.cursor_pointer()
                        .on_click(cx.listener(move |this, _, _, cx| this.go_to_step(&key, i, cx)))
                })
        });
        segment_bar::track(n)
            .debug_selector(|| "request-steps".into())
            .children(sections)
            .into_any_element()
    }

    /// Card for one request, painted in `p`: the app's palette on the Inbox
    /// page, the pane's own in the quick panel. `page`: the Inbox page
    /// (collapsible, session line, Open session); otherwise the compact card in
    /// the session view.
    pub(super) fn request_card(
        &mut self,
        key: &str,
        page: bool,
        collapsed_default: bool,
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let v = self.card_view(key, page, collapsed_default, p, cx)?;
        let header = Self::card_header(&v, cx);
        let context = Self::card_context(&v);
        let body = self.card_body(&v, window, cx);
        let (p, t) = (v.p, v.t);
        let pad = if !page || v.collapsed { 12. } else { 16. };
        // A stepped card's progress bar is a strip along the card's top edge,
        // its full width, inside the border; its ends follow the corners.
        let border = if v.flat { 0. } else { 1. };
        let bar = v.step.filter(|_| !v.collapsed).map(|step| {
            div()
                .absolute()
                .top_0()
                .left_0()
                .right_0()
                .child(Self::step_bar(&v.req, step, CARD_RADIUS - border, &p, cx))
        });

        Some(
            v_flex()
                .debug_selector(|| "request-card".into())
                .relative()
                .w_full()
                .min_w_0()
                .p(kit::rpx(pad))
                .when(bar.is_some(), |el| el.pt(kit::rpx(pad + STEP_BAR)))
                .rounded(kit::rpx(CARD_RADIUS))
                .map(|el| {
                    if v.flat {
                        el.bg(t.pill)
                    } else {
                        el.bg(p.card).border_1().border_color(p.border)
                    }
                })
                .when_some(context, |el, c| el.child(c.mb_3()))
                .child(header)
                .children(body)
                .children(bar)
                .into_any_element(),
        )
    }

    /// Everything the card reads from the store, resolved once.
    fn card_view(
        &self,
        key: &str,
        page: bool,
        collapsed_default: bool,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Option<CardView> {
        let t = tones(&p);
        let store = self.store.read(cx);
        let req = store.requests().iter().find(|r| r.key == key)?.clone();
        let show_agent = {
            let mut agents: Vec<&str> = store
                .requests()
                .iter()
                .map(|r| r.agent_id.as_str())
                .collect();
            agents.sort_unstable();
            agents.dedup();
            agents.len() > 1
        };
        let agent_name = store
            .config(&req.agent_id)
            .map(|c| c.name.clone())
            .unwrap_or_else(|| req.agent_id.clone());
        let summary = req
            .session_id
            .as_deref()
            .and_then(|s| store.session_summary(&req.agent_id, s))
            .cloned();
        // An acceptance names a delegation: its objective and delegate, as
        // the open session knows them.
        let accepted = match (&req.kind, req.session_id.as_deref()) {
            (
                RequestKind::Permission {
                    accept: Some(ask), ..
                },
                Some(session),
            ) => store
                .with_session(&SessionKey::new(&req.agent_id, session), cx, |view| {
                    view.delegations.get(&ask.args.delegation_id).cloned()
                })
                .flatten(),
            _ => None,
        };

        let collapsed = page
            && self
                .collapsed
                .get(key)
                .copied()
                .unwrap_or(collapsed_default);
        let pending = req.is_pending();
        let step = (req.stepped() && req.answerable()).then(|| self.step(&req));
        let detail = step
            .filter(|_| !collapsed)
            .and_then(|step| req.fields().get(step)?.description.clone())
            .unwrap_or_else(|| permission_detail(&req, store, cx));
        Some(CardView {
            key: key.to_string(),
            step,
            detail,
            page,
            collapsed,
            collapsed_default,
            pending,
            offline: req.offline && pending,
            locked: !req.answerable(),
            flat: page,
            show_agent,
            agent_name,
            summary,
            accepted,
            req,
            p,
            t,
        })
    }

    /// The header: chevron, title or detail, and the end cluster (copy, agent, state).
    fn card_header(v: &CardView, cx: &mut Context<Self>) -> Div {
        let key = v.key.as_str();
        let req = &v.req;
        let (page, collapsed, collapsed_default) = (v.page, v.collapsed, v.collapsed_default);
        let (pending, offline, flat) = (v.pending, v.offline, v.flat);
        let (summary, agent_name, show_agent) = (&v.summary, &v.agent_name, v.show_agent);
        let (p, t) = (v.p, v.t);
        // A question card is headed by the question alone, without the
        // request's title.
        let title = (!req.question).then(|| req.title.clone());
        let chevron = page.then(|| {
            let k = key.to_string();
            div()
                .id(kit::keyed("req-chevron", key.to_string()))
                .flex_none()
                .size(kit::rpx(19.2))
                .mt(kit::rpx(if collapsed { 0. } else { 2. }))
                .flex()
                .items_center()
                .justify_center()
                .rounded(kit::rpx(8.))
                .cursor_pointer()
                .hover(move |s| s.bg(t.row_hover))
                .child(kit::icon(
                    if collapsed {
                        IconName::ChevronRight
                    } else {
                        IconName::ChevronDown
                    },
                    14.,
                    p.muted,
                ))
                .on_click(cx.listener(move |this, _, _, cx| {
                    let c = this.collapsed.entry(k.clone()).or_insert(collapsed_default);
                    *c = !*c;
                    cx.notify();
                }))
        });
        let copy = if collapsed {
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .text_color(p.muted)
                .line_clamp(2)
                .child(v.detail.clone())
                .into_any_element()
        } else {
            v_flex()
                .flex_1()
                .min_w_0()
                .when_some(title.as_ref(), |el, title| {
                    el.child(
                        div()
                            .debug_selector(|| "request-title".into())
                            .text_sm()
                            .font_semibold()
                            .child(title.clone()),
                    )
                })
                .child(
                    div()
                        .debug_selector(|| format!("request-detail:{}", v.detail))
                        .when(title.is_some(), |el| el.mt_1())
                        .text_sm()
                        .text_color(p.muted)
                        .child(v.detail.clone()),
                )
                .into_any_element()
        };
        let marker = if req.submitted() {
            Some((IconName::CircleCheckBig, p.success, "Submitted"))
        } else if pending {
            Some((IconName::CircleDot, p.running, "Pending"))
        } else {
            None
        };
        let resolution = match &req.status {
            RequestStatus::Resolved(r) if marker.is_none() => Some(r.clone()),
            _ => None,
        };
        let open_session = page.then(|| req.session_id.clone()).flatten().map(|sid| {
            let (agent, summary) = (req.agent_id.clone(), summary.clone());
            let tip = sid.clone();
            h_flex()
                .id(kit::keyed("req-open", key.to_string()))
                .flex_none()
                .gap(kit::rpx(6.4))
                .h(kit::rpx(32.))
                .px(kit::rpx(12.))
                .rounded(kit::rpx(8.))
                .bg(t.pill)
                .text_size(kit::rpx(12.))
                .font_weight(FontWeight(550.))
                .text_color(p.text)
                .cursor_pointer()
                .hover(move |s| s.bg(t.pill_hover))
                .child("Open session")
                .child(kit::icon(IconName::ArrowUpRight, 12., p.text))
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                .on_click(cx.listener(move |_, _, _, cx| {
                    let (cwd, title) = summary
                        .as_ref()
                        .map(|s| (s.cwd.clone(), s.display_title()))
                        .unwrap_or_default();
                    cx.emit(RequestCardsEvent::OpenSession(SessionRef {
                        key: SessionKey::new(&agent, &sid),
                        cwd,
                        title,
                    }));
                }))
        });
        // The whole question as text, answered or not (spec
        // `desktop-input-request-help`); a permission has none.
        let copy_text = (!collapsed)
            .then(|| crate::store::request_help::request_text(req))
            .flatten()
            .map(|text| {
                div()
                    .debug_selector(|| "request-copy".into())
                    .flex_none()
                    .child(
                        Clipboard::new(kit::keyed("req-copy", key.to_string()))
                            .value(text)
                            .accessibility_label("Copy question")
                            .tooltip("Copy question")
                            .xsmall(),
                    )
            });
        let end = h_flex()
            .flex_none()
            .ml_auto()
            .gap_2()
            .children(copy_text)
            .when(page && !collapsed && show_agent, |el| {
                el.child(badge(agent_name.clone(), flat, &p, &t))
            })
            .when_some(marker, |el, (icon, color, label)| {
                el.child(
                    div()
                        .id(kit::keyed("req-marker", key.to_string()))
                        .flex_none()
                        .child(kit::icon(icon, 13., color))
                        .tooltip(move |window, cx| kit::wrap_tip(label).build(window, cx)),
                )
            })
            .when_some(resolution, |el, r| el.child(badge(r, flat, &p, &t)))
            .when(offline, |el| {
                el.child(badge("Temporarily unavailable", flat, &p, &t))
            })
            .children(open_session);
        h_flex()
            .w_full()
            .gap(kit::rpx(8.8))
            .map(|el| {
                if collapsed {
                    el.items_center()
                } else {
                    el.items_start()
                }
            })
            .children(chevron)
            .child(copy)
            .child(end)
    }

    /// The session line of the Inbox page.
    fn card_context(v: &CardView) -> Option<Div> {
        let (page, collapsed, req, summary, p) = (v.page, v.collapsed, &v.req, &v.summary, v.p);
        (page && !collapsed).then(|| {
            h_flex()
                .gap_2()
                .min_w_0()
                .text_xs()
                .text_color(p.dim)
                .when_some(req.session_id.clone(), |el, s| {
                    el.child(kit::identicon(&s, 14.))
                })
                .child(
                    div().font_medium().text_color(p.muted).truncate().child(
                        summary
                            .as_ref()
                            .map(|s| s.display_title())
                            .unwrap_or_else(|| "Session".into()),
                    ),
                )
                .when_some(summary.as_ref().map(|s| workspace_name(&s.cwd)), |el, w| {
                    el.child("·").child(w)
                })
                .child("·")
                .child(ago(req.received_ms))
        })
    }

    fn approval_arguments(&mut self, key: &str, text: SharedString, p: &Palette, cx: &App) -> Div {
        let handle = self.argument_scrolls.entry(key.to_owned()).or_default();
        let watch = handle.clone();
        let (fill, border) = summary_fill(p);
        div()
            .relative()
            .w_full()
            .mt_3()
            .rounded(kit::rpx(8.))
            .bg(fill)
            .when_some(border, |el, c| el.border_1().border_color(c))
            .child(
                div()
                    .id(kit::keyed("approval-viewport", key.to_owned()))
                    .debug_selector(|| "approval-viewport".into())
                    .w_full()
                    .max_h(kit::rpx(192.))
                    .overflow_scroll()
                    .track_scroll(handle)
                    .on_scroll(move |ev, window, cx| {
                        let delta = ev.delta.pixel_delta(window.rem_size());
                        let max = watch.max_offset();
                        if (delta.y != px(0.) && max.y > px(0.))
                            || (delta.x != px(0.) && max.x > px(0.))
                        {
                            cx.stop_propagation();
                        }
                    })
                    .child(
                        div()
                            .flex_none()
                            .whitespace_nowrap()
                            .px_3()
                            .py_2()
                            .font_family(kit::mono_family(cx))
                            .text_size(kit::mono_px(cx, 12.))
                            .debug_selector(|| format!("approval-arguments:{text}"))
                            .child(text),
                    ),
            )
            .child(
                div().absolute().inset_0().child(
                    Scrollbar::new(handle)
                        .id(kit::keyed("approval-scrollbar", key.to_owned()))
                        .axis(ScrollbarAxis::Both)
                        .mode(ScrollbarMode::Always)
                        .viewport_from_layout(),
                ),
            )
    }

    /// What the card holds besides its header: the answer fields, notices and actions.
    fn card_body(
        &mut self,
        v: &CardView,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        let key = v.key.as_str();
        let req = &v.req;
        let (collapsed, pending, offline, locked, flat) =
            (v.collapsed, v.pending, v.offline, v.locked, v.flat);
        let (p, t) = (v.p, v.t);
        let accepted = &v.accepted;
        let mut body: Vec<AnyElement> = Vec::new();
        if !collapsed {
            if let RequestKind::Permission {
                accept: Some(ask), ..
            } = &req.kind
            {
                body.push(accept_body(ask, accepted.as_ref(), &p, &t, flat, cx));
            } else if let RequestKind::Permission { arguments, .. } = &req.kind
                && !arguments.is_empty()
            {
                body.push(
                    self.approval_arguments(key, arguments.clone(), &p, cx)
                        .into_any_element(),
                );
            }
            let fields = req.fields().to_vec();
            // An open question form of several questions shows one at a
            // time under its progress bar; answered or locked, all of them.
            let step = v.step;
            if !fields.is_empty() && (pending || req.submitted()) {
                let blocks: Vec<AnyElement> = match step {
                    Some(step) => vec![self.field_block(
                        req,
                        step,
                        &fields[step],
                        locked,
                        flat,
                        &p,
                        &t,
                        window,
                        cx,
                    )],
                    None => fields
                        .iter()
                        .enumerate()
                        .map(|(fix, f)| {
                            self.field_block(req, fix, f, locked, flat, &p, &t, window, cx)
                        })
                        .collect(),
                };
                body.push(v_flex().mt_4().gap_3().children(blocks).into_any_element());
            }
            if offline {
                body.push(
                    h_flex()
                        .mt_4()
                        .gap_2()
                        .items_start()
                        .text_sm()
                        .text_color(p.muted)
                        .child(div().flex_none().mt(kit::rpx(2.)).child(kit::icon(
                            IconName::PlugZap,
                            14.,
                            p.muted,
                        )))
                        .child(div().flex_1().min_w_0().child(
                            "Waiting to reconnect. This question is temporarily unavailable, not \
                             cancelled; your draft is kept and you can answer once the connection \
                             recovers.",
                        ))
                        .into_any_element(),
                );
            }
            if let Some(error) = req.error.clone() {
                body.push(
                    div()
                        .mt_4()
                        .px_4()
                        .py_3()
                        .rounded(kit::rpx(12.))
                        .border_1()
                        .border_color(t.danger_border)
                        .bg(t.danger_bg)
                        .text_sm()
                        .text_color(p.danger)
                        .child(error)
                        .into_any_element(),
                );
            }
            if pending {
                let actions = match step {
                    Some(step) => req.actions_at(step),
                    None => req.actions(),
                };
                let buttons: Vec<AnyElement> = actions
                    .into_iter()
                    .map(|a| {
                        let (k, id) = (key.to_string(), a.id.clone());
                        let label = SharedString::from(a.label);
                        card_btn(
                            kit::keyed("req-action", format!("{key}/{}", a.id)),
                            label.clone(),
                            a.primary,
                            flat,
                            !locked,
                            &p,
                            &t,
                        )
                        .debug_selector(|| format!("request-action:{}:{label}", a.id))
                        .when(!locked, |el| {
                            el.on_click(
                                cx.listener(move |this, _, _, cx| this.request_action(&k, &id, cx)),
                            )
                        })
                        .into_any_element()
                    })
                    .collect();
                body.push(
                    h_flex()
                        .mt_4()
                        .gap_2()
                        .flex_wrap()
                        .children(buttons)
                        .into_any_element(),
                );
            }
        }
        body
    }
}

impl QmtApp {
    /// Show question `step` of the Inbox card of `key` (the film harness).
    #[cfg(test)]
    pub(crate) fn inbox_step_for_test(&mut self, key: &str, step: usize, cx: &mut Context<Self>) {
        self.inbox_cards
            .update(cx, |cards, cx| cards.go_to_step(key, step, cx));
    }

    /// Show question `step` of the session pane's card of `key` (the film
    /// harness).
    #[cfg(test)]
    pub(crate) fn session_step_for_test(&mut self, key: &str, step: usize, cx: &mut Context<Self>) {
        let cards = self.pane.read(cx).cards.clone();
        cards.update(cx, |cards, cx| cards.go_to_step(key, step, cx));
    }

    pub(super) fn render_inbox(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = *palette(cx);
        let t = tones(&p);
        let store = self.store.read(cx);
        // Newest first; answered cards stay listed below the open ones' time order.
        let keys = self.inbox_cards.read(cx).keys(&RequestFilter::All, cx);
        let pending = store.pending_request_count();
        let disconnected = store.connected_ids().is_empty();

        let header = kit::page_header(
            "Inbox",
            (pending > 0).then(|| kit::tone_chip(pending.to_string(), p.accent).into_any_element()),
            Some("Permission and input requests waiting for your response."),
            Vec::new(),
            &p,
        );

        let body = if disconnected && keys.is_empty() {
            panel(&p)
                .p_4()
                .child(
                    h_flex()
                        .gap_3()
                        .child(kit::icon(IconName::PlugZap, 18., p.dim))
                        .child(
                            v_flex()
                                .flex_1()
                                .child(div().text_sm().font_semibold().child("No agents connected"))
                                .child(div().text_xs().text_color(p.muted).child(
                                    "Connect an agent to receive permission and input requests.",
                                )),
                        )
                        .child(
                            card_btn("inbox-agents", "Open agents", true, true, true, &p, &t)
                                .on_click(cx.listener(|this, _, _, cx| this.go(Page::Agents, cx))),
                        ),
                )
                .into_any_element()
        } else if keys.is_empty() {
            h_flex()
                .gap_3()
                .px_4()
                .py(kit::rpx(14.4))
                .rounded(kit::rpx(12.))
                .bg(t.pill)
                .child(kit::icon(IconName::CircleCheck, 16., p.success))
                .child(
                    v_flex()
                        .child(
                            div()
                                .text_sm()
                                .font_semibold()
                                .child("No requests need attention"),
                        )
                        .child(
                            div()
                                .text_xs()
                                .text_color(p.muted)
                                .child("New permission and input requests will appear here."),
                        ),
                )
                .into_any_element()
        } else {
            let cards: Vec<AnyElement> = keys
                .iter()
                .enumerate()
                .filter_map(|(ix, k)| {
                    self.inbox_cards.update(cx, |cards, cx| {
                        cards.request_card(k, true, ix >= 3, p, window, cx)
                    })
                })
                .collect();
            v_flex().gap_3().children(cards).into_any_element()
        };

        kit::page([header.into_any_element(), body])
    }
}

#[cfg(test)]
mod stepper_tests;

#[cfg(test)]
mod tests {
    use super::summary_fill;
    use crate::quick::hud::hud_palette;
    use crate::theme::Palette;

    // quick-panel / Permission request over glass
    #[test]
    fn permission_request_over_glass() {
        let p = hud_palette(&Palette::dark(), true);
        let (fill, border) = summary_fill(&p);
        assert_eq!(fill, p.chip);
        assert!(fill.a < 1.);
        assert_eq!(border, None);
        for p in [
            Palette::dark(),
            Palette::light(),
            hud_palette(&Palette::dark(), false),
        ] {
            assert_eq!(summary_fill(&p), (p.bg, Some(p.border)));
        }
    }
}
