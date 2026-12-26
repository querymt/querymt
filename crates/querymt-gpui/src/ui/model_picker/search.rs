use super::*;

/// Longest provider error shown in the picker; the agent log has it whole.
pub(super) const LISTING_ERROR_CHARS: usize = 140;

/// "Could not list `provider` models: …", on one line and shortened.
pub(super) fn listing_error_line(provider: &str, error: &str) -> String {
    let first = error.lines().next().unwrap_or_default().trim();
    let shown: String = first.chars().take(LISTING_ERROR_CHARS).collect();
    let ellipsis = if shown.len() < first.len() || error.lines().nth(1).is_some() {
        "…"
    } else {
        ""
    };
    format!("Could not list {provider} models: {shown}{ellipsis}")
}

impl ModelPicker {
    /// Search field with the refresh button, above the model rows.
    pub(crate) fn search(&self, agent: &str, p: &Palette, cx: &mut Context<Self>) -> Div {
        let refreshing = self
            .store
            .read(cx)
            .runtime(agent)
            .is_some_and(|rt| rt.pending.contains("models"));
        let agent = agent.to_owned();
        h_flex()
            .pl_2p5()
            .pr_1()
            .rounded(kit::rpx(10.))
            .bg(p.card)
            .border_1()
            .border_color(p.border)
            // Before the field, which takes Cmd/Ctrl+Backspace for its own editing.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let keystroke = &event.keystroke;
                if keystroke.key == "escape" && this.close_options(cx) {
                    cx.stop_propagation();
                    return;
                }
                if !keystroke.modifiers.secondary(cx) || keystroke.modifiers.shift {
                    return;
                }
                let handled = match keystroke.key.as_str() {
                    "i" if this.is_dialog.get() && this.recipes_on(cx) => {
                        this.open_details(cx);
                        true
                    }
                    _ => false,
                };
                if handled {
                    cx.stop_propagation();
                }
            }))
            // Cmd/Ctrl+Backspace is the field's own "delete to line / word start": on a downloading
            // recipe it cancels the download instead, otherwise the field edits as usual.
            .capture_action(cx.listener(|this, _: &DeleteToBeginningOfLine, _, cx| {
                if this.cancel_highlighted(cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &DeleteToPreviousWordStart, _, cx| {
                if this.cancel_highlighted(cx) {
                    cx.stop_propagation();
                }
            }))
            // Before the field, which would take the arrows for its caret.
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.move_cursor(false, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.move_cursor(true, cx) {
                    cx.stop_propagation();
                }
            }))
            // At the end of the text the caret has nowhere to go: there Right opens the options
            // of the highlighted recipe, and Left closes them.
            .capture_action(cx.listener(|this, _: &MoveRight, _, cx| {
                if this.options_shown()
                    || (this.caret_at_end(cx) && this.open_highlighted_options(cx))
                {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveLeft, _, cx| {
                if this.close_options(cx) {
                    cx.stop_propagation();
                }
            }))
            // Setup and the delegate dialog, which do not open the picker, keep Tab for their
            // own controls.
            .when(self.open, |el| {
                el.capture_action(cx.listener(|this, _: &IndentInline, _, cx| {
                    cx.stop_propagation();
                    this.next_source(false, cx);
                }))
                .capture_action(cx.listener(|this, _: &OutdentInline, _, cx| {
                    cx.stop_propagation();
                    this.next_source(true, cx);
                }))
            })
            .child(kit::icon(IconName::Search, 15., p.dim))
            // In the palette it is drawn in, not the app theme's: the quick
            // panel's is dark whatever the app theme.
            .when(self.palette.is_some(), |el| {
                el.child(kit::input_colours(&self.query, p))
            })
            // The name lets a film scene or a test find the field: `label:"Search models"`.
            .child(
                Input::new(&self.query)
                    .appearance(false)
                    .text_color(p.text)
                    .aria_label("Search models")
                    .flex_1(),
            )
            .child(if refreshing {
                div()
                    .p_1()
                    .child(kit::spinner("models-refreshing", 14., p.muted))
                    .into_any_element()
            } else {
                let store = self.store.clone();
                kit::icon_button("model-refresh", IconName::RefreshCw, "Refresh models")
                    .on_click(move |_, _, cx| {
                        store.update(cx, |s, cx| s.refresh_models(&agent, cx))
                    })
                    .into_any_element()
            })
    }

    /// Tab and Shift+Tab: the next or previous source, in the column or in the one list.
    fn next_source(&mut self, back: bool, cx: &mut Context<Self>) {
        if self.has_column() {
            self.step_source(back, cx);
        } else {
            self.jump_source(back, cx);
        }
    }

    fn caret_at_end(&self, cx: &App) -> bool {
        let query = self.query.read(cx);
        query.cursor() == query.value().len()
    }

    /// Providers whose models the agent could not list, under the search
    /// field: without it a rejected credential is just a missing provider.
    pub(super) fn listing_errors(&self, agent: &str, p: &Palette, cx: &App) -> Option<Div> {
        let rt = self.store.read(cx).runtime(agent)?;
        if rt.models_state.model_errors.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .debug_selector(|| "model-listing-errors".into())
                .px_4()
                .pt_2()
                .gap_0p5()
                .children(
                    rt.models_state
                        .model_errors
                        .iter()
                        .map(|(provider, error)| {
                            div()
                                .text_xs()
                                .text_color(p.warn)
                                .child(listing_error_line(provider, error))
                        }),
                ),
        )
    }
}
