//! `SessionsUi`: the state of the Sessions page (design D4 of
//! `finish-gpui-restructure`). Plain state and its logic; the page methods in
//! the parent module call it, then notify and talk to the store.

use std::collections::{HashMap, HashSet};

use gpui_kit::component::input::InputState;
use gpui_kit::*;

use super::{GROUP_ROWS, GroupLimit, GroupOpenState, SessionList};
use crate::store::SessionSummary;
use crate::ui::SessionFilters;

/// State of the Sessions page: the search, the filters, which groups are open,
/// the virtual list and the delete confirmation. It holds no `Context`: the
/// page methods call it, then notify and talk to the store.
pub(in crate::ui) struct SessionsUi {
    pub(in crate::ui) query: Entity<InputState>,
    pub(in crate::ui) filters: SessionFilters,
    /// Which groups are open.
    pub(in crate::ui) groups: GroupOpenState,
    /// The virtualized list.
    pub(in crate::ui) list: SessionList,
    /// Display limits for expanded groups, keyed by group.
    pub(in crate::ui) shown: HashMap<String, GroupLimit>,
    /// `agent:session` keys of rows showing their child sessions.
    pub(in crate::ui) children: HashSet<String>,
    /// Session awaiting delete confirmation.
    pub(in crate::ui) confirm_delete: Option<SessionSummary>,
}

impl SessionsUi {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut App) -> Self {
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search sessions, workspaces, agents…")
        });
        Self::with_query(query)
    }

    fn with_query(query: Entity<InputState>) -> Self {
        Self {
            query,
            filters: SessionFilters::default(),
            groups: GroupOpenState::default(),
            list: SessionList::default(),
            shown: HashMap::new(),
            children: HashSet::new(),
            confirm_delete: None,
        }
    }

    /// How many rows of a group are shown.
    pub(super) fn group_limit(&self, key: &str) -> GroupLimit {
        self.shown
            .get(key)
            .copied()
            .unwrap_or(GroupLimit::First(GROUP_ROWS))
    }

    /// Show `limit` rows of a group; the default limit is not stored.
    pub(super) fn set_group_limit(&mut self, key: &str, limit: GroupLimit) {
        if matches!(limit, GroupLimit::First(GROUP_ROWS)) {
            self.shown.remove(key);
        } else {
            self.shown.insert(key.to_owned(), limit);
        }
    }

    /// Show or hide the child sessions of a row. Returns whether they are now
    /// shown, which is when the caller asks the store for them.
    pub(super) fn toggle_children(&mut self, key: &str) -> bool {
        if self.children.remove(key) {
            false
        } else {
            self.children.insert(key.to_owned());
            true
        }
    }

    /// A confirmation of the page is open.
    pub(in crate::ui) fn has_overlay(&self) -> bool {
        self.confirm_delete.is_some()
    }

    /// Dismiss the delete confirmation; whether there was one.
    pub(in crate::ui) fn close_overlays(&mut self) -> bool {
        self.confirm_delete.take().is_some()
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob brings a `test` macro that shadows `#[test]`.
    use super::{GROUP_ROWS, GroupLimit, SessionSummary, SessionsUi};

    /// A `SessionsUi` needs a query input, which needs a window.
    fn sessions_ui(cx: &mut gpui_kit::TestAppContext) -> SessionsUi {
        use gpui_kit::component::input::InputState;
        let (query, _) = cx.add_window_view(InputState::new);
        SessionsUi::with_query(query)
    }

    #[gpui_kit::test]
    fn sessions_ui_toggles_children_per_session_key(cx: &mut gpui_kit::TestAppContext) {
        let mut ui = sessions_ui(cx);
        // Showing the children is when the caller asks the store for them.
        assert!(ui.toggle_children("a:s1"));
        assert!(ui.toggle_children("a:s2"));
        assert!(ui.children.contains("a:s1") && ui.children.contains("a:s2"));
        assert!(!ui.toggle_children("a:s1"), "hiding does not ask again");
        assert!(!ui.children.contains("a:s1") && ui.children.contains("a:s2"));

        // The default limit is not stored; any other is, per group.
        assert!(matches!(ui.group_limit("g"), GroupLimit::First(GROUP_ROWS)));
        ui.set_group_limit("g", GroupLimit::All);
        assert!(matches!(ui.group_limit("g"), GroupLimit::All));
        assert!(matches!(ui.group_limit("h"), GroupLimit::First(GROUP_ROWS)));
        ui.set_group_limit("g", GroupLimit::First(GROUP_ROWS));
        assert!(ui.shown.is_empty());
    }

    #[gpui_kit::test]
    fn sessions_ui_reports_a_pending_delete_as_an_overlay(cx: &mut gpui_kit::TestAppContext) {
        let mut ui = sessions_ui(cx);
        assert!(!ui.has_overlay());
        assert!(!ui.close_overlays(), "nothing to dismiss");
        ui.confirm_delete = Some(SessionSummary {
            id: "s1".into(),
            ..Default::default()
        });
        assert!(ui.has_overlay());
        assert!(ui.close_overlays());
        assert!(!ui.has_overlay());
    }
}
