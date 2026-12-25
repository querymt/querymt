//! What is written for each session and not sent yet. Kept like its quotes
//! (`quotes.rs`): in memory while the app runs, shared by every surface that
//! shows the session, and dropped when the session is deleted.

use std::collections::{HashMap, HashSet};

use gpui_kit::Context;

use super::{AgentsStore, Attachment};
use crate::session::open::SessionKey;

/// The text and the files of a prompt that is being written.
#[derive(Clone, Debug, Default)]
pub(crate) struct Draft {
    pub(crate) text: String,
    pub(crate) attachments: Vec<Attachment>,
    /// The edit that made it this, by which a composer sees that it shows an
    /// older one. No draft counts as edit 0.
    pub(crate) edit: u64,
}

impl Draft {
    /// A message that was not delivered comes back, before what was typed
    /// since.
    pub(crate) fn put_back(&mut self, text: String, attachments: Vec<Attachment>) {
        self.text = match (text.is_empty(), self.text.is_empty()) {
            (true, _) => return self.attachments.extend(attachments),
            (_, true) => text,
            _ => format!("{text}\n\n{}", self.text),
        };
        self.attachments.splice(0..0, attachments);
    }
}

/// The draft of each session that has one.
#[derive(Default)]
pub(crate) struct Drafts {
    by_session: HashMap<SessionKey, Draft>,
    deleted: HashSet<SessionKey>,
    edits: u64,
}

impl AgentsStore {
    /// The draft of `key`, unless it is empty.
    pub(crate) fn draft(&self, key: &SessionKey) -> Option<&Draft> {
        self.drafts.by_session.get(key)
    }

    /// Change the draft of `key`; the [`Draft::edit`] it has now.
    pub(crate) fn edit_draft(
        &mut self,
        key: &SessionKey,
        change: impl FnOnce(&mut Draft),
        cx: &mut Context<Self>,
    ) -> u64 {
        let mut draft = self.drafts.by_session.remove(key).unwrap_or_default();
        change(&mut draft);
        cx.notify();
        if draft.text.is_empty() && draft.attachments.is_empty() {
            return 0;
        }
        self.drafts.edits += 1;
        draft.edit = self.drafts.edits;
        self.drafts.by_session.insert(key.clone(), draft);
        self.drafts.edits
    }

    /// The session was deleted: its draft goes with it.
    pub(super) fn forget_draft(&mut self, key: &SessionKey) {
        self.drafts.by_session.remove(key);
        self.drafts.deleted.insert(key.clone());
    }

    /// The session was deleted here: a file still being read for its draft
    /// is dropped.
    pub(crate) fn draft_deleted(&self, key: &SessionKey) -> bool {
        self.drafts.deleted.contains(key)
    }
}
