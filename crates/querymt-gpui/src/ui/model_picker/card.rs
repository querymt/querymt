use super::recipes::pickable_entry;
use super::*;
use crate::store::delegates::{Assignment, REASONING, RouteChange};
use crate::store::recipes::RowState;
use crate::store::types::model::find_model;
use crate::ui::delegates::{default_model, launch_effort};

/// The dialog's size, at the design's text size; less in a smaller window.
const DIALOG_W: f32 = 840.;
const DIALOG_H: f32 = 640.;

/// Presentation snapshot of the reasoning-effort control.
pub(super) struct ReasoningControl {
    /// Session config option to update; `None` edits the launch preference.
    config_id: Option<String>,
    current: String,
    /// `(value, label)` pairs, in display order.
    choices: Vec<(String, String)>,
    /// A change was sent and the agent has not confirmed it yet.
    pending: bool,
}

/// "Profile default", with the model that is, when the profile says so.
fn default_label(a: &Assignment, models: &[Model]) -> String {
    let id = || a.default_model.clone();
    match default_model(a, models)
        .map(|m| m.label.clone())
        .or_else(id)
    {
        Some(model) => format!("Profile default · {model}"),
        None => "Profile default".into(),
    }
}

/// The effort a delegate uses when none is chosen for it.
const INHERIT: &str = "inherit";

impl ModelPicker {
    /// The delegate the dialog chooses for, with what is chosen for it now.
    fn delegate(&self, cx: &App) -> Option<(SessionKey, Assignment)> {
        let Some(Target::Launch {
            delegate: Some((key, id)),
            ..
        }) = &self.target
        else {
            return None;
        };
        let routes = self.store.read(cx).delegate_state(key)?.routes.as_ref()?;
        let row = routes.assignments.iter().find(|a| &a.agent_id == id)?;
        Some((key.clone(), row.clone()))
    }

    /// The reasoning-effort control of the target, if it has one.
    fn reasoning(&self, cx: &App) -> Option<ReasoningControl> {
        match self.target.as_ref()? {
            Target::Launch {
                delegate: Some(_), ..
            } => {
                let inherit = format!("Inherit · {}", launch_effort(self.store.read(cx)));
                let levels = REASONING
                    .iter()
                    .map(|(v, l)| (v.to_string(), l.to_string()));
                Some(ReasoningControl {
                    config_id: None,
                    current: self
                        .delegate(cx)?
                        .1
                        .reasoning
                        .unwrap_or_else(|| INHERIT.into()),
                    choices: std::iter::once((INHERIT.to_string(), inherit))
                        .chain(levels)
                        .collect(),
                    pending: false,
                })
            }
            Target::Session(session) => {
                let v = &session.read(cx).view;
                let r = v.reasoning_option()?;
                Some(ReasoningControl {
                    config_id: Some(r.id.clone()),
                    current: r.current.clone(),
                    choices: r.choices.clone(),
                    pending: v.pending_options.contains(&r.id),
                })
            }
            Target::Launch { .. } if self.launch_reasoning => Some(ReasoningControl {
                config_id: None,
                current: self.store.read(cx).prefs().reasoning().to_string(),
                choices: LAUNCH_REASONING
                    .iter()
                    .map(|(v, l, _)| (v.to_string(), l.to_string()))
                    .collect(),
                pending: false,
            }),
            Target::Launch { .. } => None,
        }
    }

    /// The reasoning effort: one line with a pill per level, which its tooltip describes.
    fn reasoning_line(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let session = match &self.target {
            Some(Target::Session(session)) => Some(session.clone()),
            _ => None,
        };
        let ReasoningControl {
            config_id,
            current,
            choices,
            pending,
        } = self.reasoning(cx)?;
        let delegate = self.delegate(cx);
        let model = self.agent(cx).and_then(|agent| {
            let models = self.store.read(cx).models(&agent);
            let model = match self.selected_key(&agent, cx) {
                Some(key) => find_model(models, &key),
                None => default_model(&delegate.as_ref()?.1, models),
            };
            model.cloned().map(|model| (agent, model))
        });
        let own = delegate.is_some();
        let unused = model
            .and_then(|(agent, model)| super::effort_unused(&self.store, &agent, Some(&model), cx));
        let segments = choices.into_iter().enumerate().map(|(ix, (value, label))| {
            let config_id = config_id.clone();
            let session = session.clone();
            let delegate = delegate.clone();
            let selected = value == current;
            let describe = LAUNCH_REASONING.iter().find(|(v, _, _)| *v == value);
            kit::segment(("model-reasoning", ix), selected, p)
                .debug_selector(move || format!("model-effort:{ix}"))
                .flex_1()
                .label(label)
                .when_some(describe, |el, (_, _, text)| el.tooltip(*text))
                .inactive(pending || unused.is_some())
                .on_click(cx.listener(move |this, _, _, cx| {
                    if let Some((key, now)) = &delegate {
                        let change = RouteChange {
                            route: now.route.clone(),
                            reasoning: Some((value != INHERIT).then(|| value.clone())),
                        };
                        return this.store.update(cx, |s, cx| {
                            s.set_delegate_route(key, &now.agent_id, change, cx)
                        });
                    }
                    match (&config_id, &session) {
                        (Some(config_id), Some(session)) => this.store.update(cx, |s, cx| {
                            s.set_session_option(session, config_id, &value, cx)
                        }),
                        _ => this
                            .store
                            .update(cx, |s, cx| s.set_launch_reasoning(&value, cx)),
                    }
                }))
        });
        Some(
            h_flex()
                .debug_selector(|| "model-reasoning".into())
                .px_4()
                .pt_2p5()
                .gap_3()
                // A delegate's efforts are more: below the label where they do
                // not fit beside it.
                .when(own, |el| el.flex_wrap().gap_y_1())
                .border_t_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .flex_none()
                        .gap_1p5()
                        .text_xs()
                        .font_semibold()
                        .text_color(p.dim)
                        .child(kit::icon(IconName::Brain, 13., p.dim))
                        .child("Effort")
                        .when(pending, |el| {
                            el.child(kit::spinner("reasoning-pending", 12., p.dim))
                        }),
                )
                .child(
                    kit::segment_bar(p)
                        .flex_1()
                        .max_w(kit::rpx(if own { 580. } else { 400. }))
                        .when(own, |el| el.min_w(kit::rpx(340.)))
                        // The segments' own text colour hides the disabled one.
                        .when(unused.is_some(), |el| el.opacity(0.4))
                        .children(segments),
                )
                .children(unused.map(|note| {
                    div()
                        .debug_selector(|| "model-effort-unused".into())
                        .flex_1()
                        .min_w_0()
                        .text_xs()
                        .text_color(p.dim)
                        .child(note)
                })),
        )
    }

    /// The footer's words for Enter: what it does on the highlighted row, in the question or
    /// the preview, or why it does nothing there.
    fn enter_hint(&self, cx: &App) -> Option<String> {
        if let Some(text) = self.option_action(cx) {
            return Some(text);
        }
        let row = self.highlighted_row(cx);
        if let Some(text) = self.action_text(row.as_ref(), cx) {
            return Some(
                match row.is_some_and(|row| self.enter_is_idle(&row.key, cx)) {
                    true => text,
                    false => format!("Enter: {text}"),
                },
            );
        }
        // The preview, the question and the details replace the rows.
        let row = row.filter(|_| !self.details_shown())?;
        Some(match row.apart {
            Some(source) if self.apart_open(&source, cx) => "Enter: Hide them".to_string(),
            Some(_) => "Enter: Show them".to_string(),
            None => "Enter: Use this model".to_string(),
        })
    }

    /// Enter does nothing on this recipe now: it cannot be used, it downloads, or another
    /// one does.
    fn enter_is_idle(&self, key: &str, cx: &App) -> bool {
        let (Some(agent), Some((_, info))) = (self.agent(cx), self.recipe_of_key(key, cx)) else {
            return false;
        };
        let store = self.store.read(cx);
        !pickable_entry(&info)
            || (store.recipe_row_state(&agent, &info) != RowState::Ready
                && store.recipe_downloading(&agent).is_some())
    }

    /// The title row: what is chosen for, the model chosen now, and the close button.
    fn title_row(&self, agent: &str, p: &Palette, cx: &mut Context<Self>) -> Div {
        let delegate = self.delegate(cx).map(|(_, a)| a);
        let title: SharedString = match (&self.target, &delegate) {
            (Some(Target::Session(_)), _) => "Switch model".into(),
            (_, Some(a)) => format!("Choose a model for {}", a.name).into(),
            _ => "Choose a model".into(),
        };
        let store = self.store.read(cx);
        let label = |m: &Model| match m.recipe() {
            Some(info) => info.row_title(),
            None => m.label.clone(),
        };
        let now = match (self.selected_key(agent, cx), &delegate) {
            (Some(key), _) => find_model(store.models(agent), &key).map(label),
            (None, Some(a)) => Some(default_label(a, store.models(agent))),
            _ => None,
        };
        h_flex()
            .pl_4()
            .pr_2p5()
            .pt_3()
            .pb_2p5()
            .gap_3()
            .child(div().flex_none().font_semibold().child(title))
            .child(
                div()
                    .debug_selector(|| "model-now".into())
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_xs()
                    .text_color(p.dim)
                    .children(now.map(|now| format!("Now: {now}"))),
            )
            .child(
                kit::icon_button("model-close", IconName::X, "Close").on_click(cx.listener(
                    |this, _, _, cx| {
                        this.close(cx);
                    },
                )),
            )
    }

    /// Back to the profile's default for the delegate chosen for.
    fn default_button(
        &self,
        agent: &str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        let (key, now) = self.delegate(cx)?;
        let enabled = now.route.is_some();
        let label = default_label(&now, self.store.read(cx).models(agent));
        Some(
            kit::flat_btn("model-default", enabled, true, p)
                .debug_selector(|| "model-default".into())
                .child(kit::icon(IconName::RotateCcw, 14., p.text))
                .child(format!("Use {}{}", label[..1].to_lowercase(), &label[1..]))
                .when(enabled, |el| {
                    el.on_click(cx.listener(move |this, _, _, cx| {
                        let change = RouteChange {
                            route: None,
                            reasoning: None,
                        };
                        this.store.update(cx, |s, cx| {
                            s.set_delegate_route(&key, &now.agent_id, change, cx)
                        });
                        this.close(cx);
                    }))
                }),
        )
    }

    /// The picker's card: the main window's dialog, or the quick panel's
    /// sheet, which is the search field and the list and nothing else (design
    /// D20): the model and the effort change by key and in the conversation's
    /// header.
    pub(crate) fn card(
        &mut self,
        frame: PickerFrame,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.is_dialog.set(matches!(frame, PickerFrame::Card));
        self.on_query_changed(cx);
        let p = self.colours(cx);
        let agent = self.agent(cx)?;
        let rows = self.rows(cx);
        let search = self.search(&agent, &p, cx);
        let listing_errors = self.listing_errors(&agent, &p, cx);
        let list = v_flex()
            // The rows are the box's direct children: the keyboard
            // cursor scrolls to them by index.
            .id("model-list")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .px_2()
            .pb(kit::rpx(LIST_PAD_BOTTOM))
            .children(rows)
            .map(|el| self.smooth_scroll.region("model-list", el));
        let card = v_flex()
            .id("model-card")
            .on_click(|_, _, cx| cx.stop_propagation());
        Some(match frame {
            // No frame of its own: it lies on the host's surface (design
            // D17), which may be see-through, so no heading stays pinned.
            PickerFrame::Sheet { probe } => card
                .relative()
                .w_full()
                .flex_1()
                .min_h_0()
                .child(probe)
                .child(div().px_4().pt_4().child(search))
                .children(listing_errors)
                .child(list)
                .children(
                    self.option_action(cx)
                        .or_else(|| Some(format!("Enter: {}", self.recipe_action_text(cx)?)))
                        .map(|text| div().px_4().pb_1().text_xs().text_color(p.dim).child(text)),
                ),
            PickerFrame::Card => {
                let footer = h_flex()
                    .px_4()
                    .pt_2p5()
                    .pb_3()
                    .gap_3()
                    .child(
                        h_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_1p5()
                            .text_xs()
                            .text_color(p.muted)
                            .children(
                                self.enter_hint(cx)
                                    .map(|text| div().min_w_0().truncate().child(text)),
                            ),
                    )
                    .children(self.default_button(&agent, &p, cx))
                    .child(
                        kit::flat_btn("model-done", true, true, &p)
                            .debug_selector(|| "model-done".into())
                            .child("Done")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.close(cx);
                            })),
                    );
                let list = if p.popover.a >= 1. {
                    self.pinned_list(list, p.popover, kit::ui_px(cx, 8.), cx)
                        .into_any_element()
                } else {
                    list.into_any_element()
                };
                // The sources are counted once a frame.
                let lines = self.source_lines(cx);
                let source = self.shown_source(&lines, cx);
                let shown = v_flex()
                    .flex_1()
                    .min_w_0()
                    .h_full()
                    .map(
                        |el| match self.source_note(&lines, source.as_ref(), &p, cx) {
                            Some(note) => el.child(note),
                            None => el.pt_2(),
                        },
                    )
                    .child(list);
                card.w(kit::rpx(DIALOG_W))
                    .max_w_full()
                    .h(kit::rpx(DIALOG_H))
                    .max_h_full()
                    .rounded(kit::rpx(16.))
                    .bg(p.popover)
                    .border_1()
                    .border_color(p.border)
                    .when(p.overlay_shadow(), |el| el.shadow_lg())
                    .child(self.title_row(&agent, &p, cx))
                    .child(div().px_4().child(search))
                    .children(listing_errors)
                    .child(
                        h_flex()
                            .mt_3()
                            .flex_1()
                            .min_h_0()
                            .items_start()
                            .border_t_1()
                            .border_color(p.border)
                            .child(self.column(lines, source, &p, cx))
                            .child(shown),
                    )
                    .children(self.reasoning_line(&p, cx))
                    .child(footer)
            }
        })
    }
}
