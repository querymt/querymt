//! Pending quotes per session (change `add-message-quotes`, design D3): kept
//! in memory while the app runs, shared by every surface that shows the
//! session, and dropped when the session is deleted.

use std::collections::HashMap;

use gpui_kit::Context;

use super::AgentsStore;
use crate::session::open::SessionKey;
use crate::session::quotes::PendingQuote;

/// The pending quotes of each session, in the order added.
#[derive(Default)]
pub(crate) struct Quotes {
    by_session: HashMap<SessionKey, Vec<PendingQuote>>,
    next_id: u64,
}

impl AgentsStore {
    /// The pending quotes of `key`, in the order added.
    pub(crate) fn quotes(&self, key: &SessionKey) -> &[PendingQuote] {
        self.quotes.by_session.get(key).map_or(&[], Vec::as_slice)
    }

    /// Add `text` as a pending quote of `key`, without a comment; its id.
    pub(crate) fn add_quote(
        &mut self,
        key: &SessionKey,
        text: String,
        cx: &mut Context<Self>,
    ) -> u64 {
        self.quotes.next_id += 1;
        let id = self.quotes.next_id;
        self.quotes
            .by_session
            .entry(key.clone())
            .or_default()
            .push(PendingQuote {
                id,
                text,
                comment: String::new(),
            });
        cx.notify();
        id
    }

    /// Set the comment of quote `id` of `key`.
    pub(crate) fn set_quote_comment(
        &mut self,
        key: &SessionKey,
        id: u64,
        comment: String,
        cx: &mut Context<Self>,
    ) {
        let quote = self
            .quotes
            .by_session
            .get_mut(key)
            .and_then(|list| list.iter_mut().find(|q| q.id == id));
        if let Some(quote) = quote.filter(|q| q.comment != comment) {
            quote.comment = comment;
            cx.notify();
        }
    }

    /// Remove quote `id` of `key`.
    pub(crate) fn remove_quote(&mut self, key: &SessionKey, id: u64, cx: &mut Context<Self>) {
        if let Some(list) = self.quotes.by_session.get_mut(key) {
            list.retain(|q| q.id != id);
            if list.is_empty() {
                self.quotes.by_session.remove(key);
            }
            cx.notify();
        }
    }

    /// Remove and return every pending quote of `key` (they were sent).
    pub(crate) fn take_quotes(
        &mut self,
        key: &SessionKey,
        cx: &mut Context<Self>,
    ) -> Vec<PendingQuote> {
        let taken = self.quotes.by_session.remove(key).unwrap_or_default();
        if !taken.is_empty() {
            cx.notify();
        }
        taken
    }

    pub(super) fn restore_btw_quotes(
        &mut self,
        key: &SessionKey,
        sent: Vec<PendingQuote>,
        cx: &mut Context<Self>,
    ) {
        if sent.is_empty() {
            return;
        }
        let current = self.quotes.by_session.entry(key.clone()).or_default();
        for quote in sent {
            if let Err(index) = current.binary_search_by_key(&quote.id, |other| other.id) {
                current.insert(index, quote);
            }
        }
        cx.notify();
    }

    /// The session was deleted: its quotes go with it.
    pub(super) fn forget_quotes(&mut self, key: &SessionKey) {
        self.quotes.by_session.remove(key);
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::{AppContext as _, TestAppContext};

    use crate::session::open::SessionKey;

    #[gpui_kit::test]
    fn quotes_are_kept_per_session(cx: &mut TestAppContext) {
        let store = cx.new(|_| crate::store::automations::schedule_ui_fixture());
        let (a, b) = (SessionKey::new("ag", "a"), SessionKey::new("ag", "b"));
        store.update(cx, |s, cx| {
            let first = s.add_quote(&a, "One".into(), cx);
            s.add_quote(&a, "Two".into(), cx);
            s.set_quote_comment(&a, first, "Yes".into(), cx);
        });
        store.read_with(cx, |s, _| {
            assert!(s.quotes(&b).is_empty());
            let texts: Vec<_> = s
                .quotes(&a)
                .iter()
                .map(|q| (q.text.as_str(), q.comment.as_str()))
                .collect();
            assert_eq!(texts, [("One", "Yes"), ("Two", "")]);
        });
        let taken = store.update(cx, |s, cx| s.take_quotes(&a, cx));
        assert_eq!(taken.len(), 2);
        store.read_with(cx, |s, _| assert!(s.quotes(&a).is_empty()));
    }

    #[gpui_kit::test]
    fn refused_side_question_restores_quotes_in_added_order(cx: &mut TestAppContext) {
        let store = cx.new(|_| crate::store::automations::schedule_ui_fixture());
        let key = SessionKey::new("ag", "a");
        store.update(cx, |s, cx| {
            let first = s.add_quote(&key, "First".into(), cx);
            let second = s.add_quote(&key, "Second".into(), cx);
            let submitted = s.quotes(&key).to_vec();
            s.set_quote_comment(&key, first, "Newer edit".into(), cx);
            let third = s.add_quote(&key, "Third".into(), cx);
            s.remove_quote(&key, second, cx);
            s.restore_btw_quotes(&key, submitted.clone(), cx);
            s.restore_btw_quotes(&key, submitted, cx);
            let ids: Vec<_> = s.quotes(&key).iter().map(|quote| quote.id).collect();
            assert_eq!(ids, [first, second, third]);
            assert_eq!(s.quotes(&key)[0].comment, "Newer edit");
        });
    }

    #[gpui_kit::test]
    fn deleting_a_session_drops_its_quotes(cx: &mut TestAppContext) {
        let store = cx.new(|_| crate::store::automations::schedule_ui_fixture());
        let a = SessionKey::new("ag", "a");
        store.update(cx, |s, cx| {
            s.add_quote(&a, "One".into(), cx);
            s.forget_quotes(&a);
        });
        store.read_with(cx, |s, _| assert!(s.quotes(&a).is_empty()));
    }
}
