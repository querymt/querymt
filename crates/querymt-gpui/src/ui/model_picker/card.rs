use super::*;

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

impl ModelPicker {
    /// The reasoning-effort control of the target, if it has one.
    fn reasoning(&self, cx: &App) -> Option<ReasoningControl> {
        match self.target.as_ref()? {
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

    /// The reasoning-effort footer: one pill per level, with the selected
    /// level's description underneath.
    fn reasoning_footer(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let in_session = matches!(self.target, Some(Target::Session(_)));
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
        let describe = LAUNCH_REASONING
            .iter()
            .find(|(v, _, _)| *v == current)
            .map(|(_, _, d)| d.to_string())
            .unwrap_or_else(|| {
                if in_session {
                    "Adjust reasoning for the next reply.".into()
                } else {
                    "Applied when the session starts.".into()
                }
            });
        let segments = choices.into_iter().enumerate().map(|(ix, (value, label))| {
            let config_id = config_id.clone();
            let session = session.clone();
            let selected = value == current;
            kit::segment(("model-reasoning", ix), selected, p)
                .flex_1()
                .label(label)
                .inactive(pending)
                .on_click(cx.listener(move |this, _, _, cx| {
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
            v_flex()
                .debug_selector(|| "model-reasoning".into())
                .mx_4()
                .pt_3()
                .gap_1p5()
                .border_t_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .font_semibold()
                        .text_color(p.dim)
                        .child(kit::icon(IconName::Brain, 13., p.dim))
                        .child("Reasoning effort")
                        .when(pending, |el| {
                            el.child(kit::spinner("reasoning-pending", 12., p.dim))
                        }),
                )
                .child(kit::segment_bar(p).children(segments))
                .child(div().text_xs().text_color(p.muted).child(describe)),
        )
    }

    /// The picker card: search + refresh, "Recent", models grouped by
    /// provider, the reasoning-effort control and Done.
    pub(crate) fn card(
        &mut self,
        frame: PickerFrame,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.on_query_changed(cx);
        let p = self.colours(cx);
        let agent = self.agent(cx)?;
        let in_session = matches!(self.target, Some(Target::Session(_)));
        let rows = self.rows(cx);
        let search = self.search(&agent, &p, cx);
        let listing_errors = self.listing_errors(&agent, &p, cx);
        let smooth_scroll = self.smooth_scroll.clone();
        // A sheet is the search field and the list and nothing else (design
        // D20): no title, reasoning footer, close button or Done. The model
        // and the effort change by key and in the conversation's header.
        let is_card = matches!(frame, PickerFrame::Card { .. });
        // Only the main window's picker has recipe details (the quick panel's sheet has none).
        self.recipe_ui.details_allowed.set(is_card);
        let action_line = self.recipe_action_text(cx).map(|text| {
            div()
                .px_4()
                .pb_1()
                .text_xs()
                .text_color(p.dim)
                .child(format!("Enter: {text}"))
        });
        let footer = if is_card {
            self.reasoning_footer(&p, cx)
        } else {
            None
        };
        let (framed, probe) = match frame {
            PickerFrame::Card { width, max_h } => (
                v_flex()
                    .id("model-card")
                    .w(width)
                    .max_h(max_h)
                    .rounded(px(16.))
                    .bg(p.popover)
                    .border_1()
                    .border_color(p.border)
                    .when(p.overlay_shadow(), |el| el.shadow_lg()),
                None,
            ),
            // No frame of its own: it lies on the host's surface (design D17).
            PickerFrame::Sheet { probe } => (
                v_flex()
                    .id("model-card")
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0(),
                Some(probe),
            ),
        };
        Some(
            framed
                .on_click(|_, _, cx| cx.stop_propagation())
                .children(probe)
                .when(is_card, |el| {
                    el.child(
                        h_flex()
                            .px_4()
                            .pt_4()
                            .pb_3()
                            .gap_3()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .child(div().font_semibold().child(if in_session {
                                        "Switch model"
                                    } else {
                                        "Choose a model"
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.dim)
                                            .child("Search by model, provider, or mesh node."),
                                    ),
                            )
                            .child(
                                kit::icon_button("model-close", IconName::X, "Close").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.close(cx);
                                    }),
                                ),
                            ),
                    )
                })
                // The sheet's search row takes the title row's top padding.
                .child(div().px_4().when(!is_card, |el| el.pt_4()).child(search))
                .children(listing_errors)
                .child(
                    // The rows are the box's direct children: the keyboard
                    // cursor scrolls to them by index.
                    v_flex()
                        .id("model-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .px_2()
                        .pb(px(LIST_PAD_BOTTOM))
                        .children(rows)
                        .map(|el| smooth_scroll.region("model-list", el))
                        // On the card's own opaque fill, the heading in view
                        // stays pinned and the edges fade. A sheet lies on
                        // its host's surface, which may be see-through.
                        .map(|list| {
                            if is_card && p.popover.a >= 1. {
                                self.pinned_list(list, p.popover, px(8.), cx)
                                    .into_any_element()
                            } else {
                                list.into_any_element()
                            }
                        }),
                )
                .children(action_line)
                .children(footer)
                .when(is_card, |el| {
                    el.child(
                        h_flex().px_4().py_3().justify_end().child(
                            kit::flat_btn("model-done", true, true, &p)
                                .debug_selector(|| "model-done".into())
                                .child("Done")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close(cx);
                                })),
                        ),
                    )
                }),
        )
    }
}
