//! The composer's draft: one for each session, which the store keeps
//! (`store/drafts.rs`), and one for the chat that has not started yet, which
//! the pane keeps while it shows a session.

use super::*;
use crate::session::open::OpenSession;
use crate::store::drafts::Draft;

impl SessionPane {
    /// Put the draft of the session shown into the composer when that holds
    /// another one: the pane went to another session, or the draft changed
    /// elsewhere (in another window, or a message came back undelivered).
    /// The undo history starts anew, so it never brings back another
    /// session's text.
    pub(crate) fn sync_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let key = self.key(cx);
        let kept = key.as_ref().and_then(|key| self.store.read(cx).draft(key));
        let shown = (key, kept.map_or(0, |draft| draft.edit));
        if self.composer.shown_draft == shown {
            return;
        }
        let draft = kept.cloned().unwrap_or_default();
        let draft = match (&self.composer.shown_draft.0, &shown.0) {
            (None, _) => {
                self.composer.next_chat = Draft {
                    text: self.draft(cx),
                    attachments: std::mem::take(&mut self.composer.attachments),
                    edit: 0,
                };
                draft
            }
            (_, None) => std::mem::take(&mut self.composer.next_chat),
            _ => draft,
        };
        self.composer.shown_draft = shown;
        self.composer.attachments = draft.attachments;
        self.composer.attach_error = None;
        self.composer.on_edit();
        self.composer.prompt.update(cx, |input, cx| {
            let end = draft.text.len();
            input.set_value(SharedString::from(draft.text), window, cx);
            input.set_selected_range(end..end, cx);
        });
    }

    /// Keep a change made in the composer in the draft it shows.
    pub(crate) fn keep_draft(&mut self, change: impl FnOnce(&mut Draft), cx: &mut Context<Self>) {
        if let (Some(key), edit) = &mut self.composer.shown_draft {
            *edit = self.store.update(cx, |s, cx| s.edit_draft(key, change, cx));
        }
    }

    /// Keep the composer's text in the draft it shows.
    pub(crate) fn keep_text(&mut self, cx: &mut Context<Self>) {
        let text = self.draft(cx);
        self.keep_draft(|draft| draft.text = text, cx);
    }

    /// Empty the composer and the draft it shows.
    pub(crate) fn clear_draft(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        #[cfg(any(target_family = "wasm", test))]
        {
            self.composer.browser_paste_epoch += 1;
        }
        self.composer.attachments.clear();
        self.composer.attach_error = None;
        self.composer
            .prompt
            .update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
        self.keep_draft(|draft| *draft = Draft::default(), cx);
    }

    /// Text written for the chat that has not started yet.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn next_chat_text(&self, cx: &App) -> String {
        match self.composer.shown_draft {
            (None, _) => self.draft(cx),
            _ => self.composer.next_chat.text.clone(),
        }
    }

    /// The chat written here started as `session`: show it, with nothing left
    /// of that draft.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn show_started(
        &mut self,
        session: Entity<OpenSession>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        self.clear(cx);
        self.sync_draft(window, cx);
        self.clear_draft(window, cx);
        self.show(session, cx);
    }
}
