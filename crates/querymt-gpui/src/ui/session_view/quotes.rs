//! Quotes of agent replies in the session pane (change `add-message-quotes`):
//! adding one from a selection, the dock's count pill and the list of
//! pending quotes with their comments (design D6).

use gpui_kit::component::input::{InputEvent, Textarea, TextareaState};

use super::body::halo_pill;
use super::*;
use crate::session::quotes::{PendingQuote, compose_prompt};

/// A quote's comment input and the subscription that saves its edits.
pub(crate) struct QuoteComment {
    input: Entity<TextareaState>,
    _edits: Subscription,
}

impl QuoteComment {
    /// The comment input has the keyboard (tests).
    #[cfg(test)]
    pub(crate) fn is_focused(&self, window: &Window, cx: &App) -> bool {
        Focusable::focus_handle(&self.input, cx).is_focused(window)
    }
}

impl SessionPane {
    /// Add `text` as a pending quote of the shown session. With `comment`,
    /// the quotes list opens with the new quote's comment focused; without,
    /// nothing else changes. Nothing for a blank text or a session that
    /// takes no prompts.
    pub(crate) fn quote(
        &mut self,
        text: &str,
        comment: bool,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let text = text.trim();
        if text.is_empty() || !self.takes_quotes(cx) {
            return;
        }
        let Some(key) = self.key(cx) else {
            return;
        };
        let id = self
            .store
            .update(cx, |s, cx| s.add_quote(&key, text.to_owned(), cx));
        if comment {
            self.chrome.quotes_open = true;
            self.chrome.waiting_open = false;
            let input = self.comment_input(&key, id, window, cx);
            input.update(cx, |s, cx| s.focus(window, cx));
        }
        cx.notify();
    }

    /// The shown session takes prompts, so its replies can be quoted.
    pub(crate) fn takes_quotes(&self, cx: &App) -> bool {
        self.view(cx).is_some_and(|v| v.access.is_none())
    }

    /// The comment input of quote `id`, made the first time it is needed.
    fn comment_input(
        &mut self,
        key: &SessionKey,
        id: u64,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Entity<TextareaState> {
        if let Some(comment) = self.composer.quote_comments.get(&id) {
            return comment.input.clone();
        }
        let input = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(1, 4)
                .placeholder("Add a comment…")
        });
        let comment = self
            .store
            .read(cx)
            .quotes(key)
            .iter()
            .find(|q| q.id == id)
            .map(|q| q.comment.clone())
            .unwrap_or_default();
        if !comment.is_empty() {
            input.update(cx, |s, cx| s.set_value(comment, window, cx));
        }
        let key = key.clone();
        let edits = cx.subscribe(&input, move |this, input, ev: &InputEvent, cx| {
            if matches!(ev, InputEvent::Change) {
                let value = input.read(cx).value().to_string();
                this.store
                    .update(cx, |s, cx| s.set_quote_comment(&key, id, value, cx));
            }
        });
        self.composer.quote_comments.insert(
            id,
            QuoteComment {
                input: input.clone(),
                _edits: edits,
            },
        );
        input
    }

    /// Remove quote `id` of the shown session; the list closes with the last.
    fn remove_quote(&mut self, id: u64, cx: &mut Context<Self>) {
        let Some(key) = self.key(cx) else {
            return;
        };
        self.store.update(cx, |s, cx| s.remove_quote(&key, id, cx));
        self.composer.quote_comments.remove(&id);
        cx.notify();
    }

    /// The dock's pill that counts the pending quotes; a click toggles their
    /// list. Built like the waiting-messages bubble.
    pub(super) fn quotes_bubble(
        count: usize,
        open: bool,
        p: Palette,
        glass: bool,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        (count > 0).then(|| {
            let (text, hover) = (p.text, p.card_hover);
            let hint = format!(
                "{count} pending {}",
                if count == 1 { "quote" } else { "quotes" }
            );
            halo_pill(h_flex().id("quotes-bubble"), &p, glass)
                .debug_selector(|| "quotes-bubble".into())
                .gap(px(6.4))
                .px(px(9.6))
                .cursor_pointer()
                .when(open, |el| {
                    el.text_color(text)
                        .bg(if glass { hover } else { p.bg.blend(hover) })
                })
                .hover(move |s| s.text_color(text).bg(hover))
                .tooltip(move |window, cx| kit::wrap_tip(hint.clone()).build(window, cx))
                .child(kit::icon(
                    IconName::Quote,
                    14.,
                    if open { p.text } else { p.muted },
                ))
                .child(
                    div()
                        .debug_selector(move || format!("quotes-count-{count}"))
                        .text_size(kit::rpx(12.5))
                        .font_semibold()
                        .text_color(p.text)
                        .child(count.to_string()),
                )
                .on_click(cx.listener(|this, _, _, cx| {
                    this.chrome.quotes_open = !this.chrome.quotes_open;
                    if this.chrome.quotes_open {
                        this.chrome.waiting_open = false;
                    }
                    cx.notify();
                }))
        })
    }

    /// The list above the dock: each pending quote with its comment, copy and
    /// remove. Built like the waiting-messages panel.
    pub(super) fn quotes_panel(
        &mut self,
        key: &SessionKey,
        quotes: &[PendingQuote],
        p: Palette,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        // Inputs of quotes that are gone (sent, removed elsewhere) go too.
        self.composer
            .quote_comments
            .retain(|id, _| quotes.iter().any(|q| q.id == *id));
        if !self.chrome.quotes_open || quotes.is_empty() {
            return None;
        }
        let rows: Vec<_> = quotes
            .iter()
            .map(|quote| {
                let input = self.comment_input(key, quote.id, window, cx);
                self.quote_row(quote, input, p, cx)
            })
            .collect();
        Some(
            v_flex()
                .id("quotes-panel")
                .debug_selector(|| "quotes-panel".into())
                .occlude()
                .w_full()
                .p(px(5.))
                .rounded(px(12.))
                .border_1()
                .border_color(p.border)
                .bg(kit::overlay_fill(&p))
                .when(p.overlay_shadow(), |el| el.shadow_lg())
                .child(
                    v_flex()
                        .id("quotes-list")
                        .max_h(px(256.))
                        .overflow_y_scroll()
                        .gap(px(3.))
                        .children(rows)
                        .map(|el| self.smooth_scroll.region("quotes-list", el)),
                ),
        )
    }

    /// One row of the quotes list.
    fn quote_row(
        &self,
        quote: &PendingQuote,
        input: Entity<TextareaState>,
        p: Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let id = quote.id;
        let (row, copy, rm, comment) = (
            format!("quote-row-{id}"),
            format!("quote-copy-{id}"),
            format!("quote-rm-{id}"),
            format!("quote-comment-{id}"),
        );
        h_flex()
            .debug_selector(move || row)
            .items_start()
            .gap_2()
            .pl_2()
            .pr(px(6.))
            .py_1()
            .rounded(px(8.))
            .bg(p.card)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_1()
                    .child(
                        div()
                            .pl_2()
                            .border_l_2()
                            .border_color(p.border)
                            .text_size(kit::rpx(11.8))
                            .line_height(kit::rpx(20.))
                            .text_color(p.muted)
                            .line_clamp(3)
                            .child(quote.text.clone()),
                    )
                    .child(
                        div()
                            .debug_selector(move || comment)
                            .text_size(kit::rpx(11.8))
                            // Escape leaves the comment for the composer and
                            // closes the list.
                            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                                if ev.keystroke.key == "escape" {
                                    cx.stop_propagation();
                                    this.chrome.quotes_open = false;
                                    this.restore_focus(window, cx);
                                    cx.notify();
                                }
                            }))
                            .child(Textarea::new(&input).appearance(false)),
                    ),
            )
            .child(
                div()
                    .flex_none()
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .debug_selector(move || copy)
                    .child(kit::copy_button(
                        kit::keyed("quote-copy", id.to_string()),
                        compose_prompt("", std::slice::from_ref(quote)),
                        "Copy quote",
                    )),
            )
            .child(
                div()
                    .id(kit::keyed("quote-rm", id.to_string()))
                    .debug_selector(move || rm)
                    .flex_none()
                    .size(px(24.))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(8.))
                    .cursor_pointer()
                    .hover(move |s| s.bg(p.card_hover))
                    .tooltip(|window, cx| kit::wrap_tip("Remove quote").build(window, cx))
                    .child(kit::icon(IconName::X, 13., p.dim))
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_quote(id, cx))),
            )
    }
}
