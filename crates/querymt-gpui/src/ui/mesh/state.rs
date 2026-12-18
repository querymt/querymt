//! `MeshUi`: the state of the Mesh page and its dialogs (design D4 of
//! `finish-gpui-restructure`). Plain state and its logic; the page methods in
//! the parent module call it, then notify and talk to the store.

use gpui_kit::component::input::InputState;
use gpui_kit::*;

use super::MeshAction;
#[cfg(not(target_family = "wasm"))]
use super::MeshConfirm;
use crate::ui::mesh_sharing::SharingPage;

/// State of the Mesh page: the invite and join dialogs, the connection
/// details, the peer sharing editor and the confirmations of a mesh switch, a
/// revoke or a leave. It holds no `Context`: the page methods call it, then
/// notify and talk to the store.
pub(in crate::ui) struct MeshUi {
    /// The Invite dialog is open.
    pub(in crate::ui) invite_form: bool,
    /// The agent the Invite dialog was opened for: it keeps showing and
    /// acting on that agent even if another one becomes primary.
    pub(in crate::ui) invite_agent: Option<String>,
    pub(in crate::ui) invite_ttl: &'static str,
    /// Join dialog: the link field, and the text it last showed (so a link
    /// that arrives from elsewhere is written into it once).
    pub(in crate::ui) join_input: Entity<InputState>,
    pub(in crate::ui) join_seen: String,
    /// The connection details are open.
    pub(in crate::ui) details: bool,
    /// Peer sharing editor (open peer, drafts, limit editor).
    pub(in crate::ui) sharing: SharingPage,
    /// A mesh switch of the bundled agent waiting for the user to confirm the
    /// restart (native only: the browser starts no processes).
    #[cfg(not(target_family = "wasm"))]
    pub(in crate::ui) confirm: Option<MeshConfirm>,
    /// A revoke or a leave waiting for its confirmation.
    pub(in crate::ui) action: Option<MeshAction>,
}

impl MeshUi {
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut App) -> Self {
        let join_input = cx.new(|cx| InputState::new(window, cx).placeholder("qmt://mesh/join/…"));
        Self::with_parts(join_input, SharingPage::new(window, cx))
    }

    fn with_parts(join_input: Entity<InputState>, sharing: SharingPage) -> Self {
        Self {
            invite_form: false,
            invite_agent: None,
            invite_ttl: "24h",
            join_input,
            join_seen: String::new(),
            details: false,
            sharing,
            #[cfg(not(target_family = "wasm"))]
            confirm: None,
            action: None,
        }
    }

    /// Whether a confirmation of the page is open (a dialog over the page):
    /// the restart, a revoke or a leave.
    pub(in crate::ui) fn confirm_open(&self) -> bool {
        #[cfg(not(target_family = "wasm"))]
        if self.confirm.is_some() {
            return true;
        }
        self.action.is_some()
    }

    /// Escape, or an answer: the confirmation closes. Whether one was open.
    pub(in crate::ui) fn close_confirm(&mut self) -> bool {
        let action = self.action.take().is_some();
        #[cfg(not(target_family = "wasm"))]
        {
            self.confirm.take().is_some() || action
        }
        #[cfg(target_family = "wasm")]
        {
            action
        }
    }

    /// A dialog or confirmation of the page is open. `join_open` is the
    /// store's join flow; the sharing editor only counts on the Mesh page.
    pub(in crate::ui) fn has_overlay(&self, join_open: bool, on_mesh_page: bool) -> bool {
        self.confirm_open()
            || self.invite_form
            || join_open
            || (on_mesh_page && self.sharing.editor_open())
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob brings a `test` macro that shadows `#[test]`.
    use super::{MeshAction, MeshUi};
    use crate::ui::mesh_sharing::SharingPage;

    /// A `MeshUi` needs its inputs, which need a window.
    fn mesh_ui(cx: &mut gpui_kit::TestAppContext) -> MeshUi {
        use gpui_kit::component::input::InputState;
        let (join_input, window) = cx.add_window_view(InputState::new);
        let sharing = window.update(SharingPage::new);
        MeshUi::with_parts(join_input, sharing)
    }

    #[gpui_kit::test]
    fn mesh_ui_reports_invite_join_and_pending_actions(cx: &mut gpui_kit::TestAppContext) {
        let mut mesh = mesh_ui(cx);
        assert!(!mesh.has_overlay(false, true));

        mesh.invite_form = true;
        assert!(mesh.has_overlay(false, false));
        mesh.invite_form = false;

        assert!(mesh.has_overlay(true, false), "the store's join flow");

        assert!(!mesh.close_confirm(), "nothing to answer");
        mesh.action = Some(MeshAction::Revoke {
            agent: "a".into(),
            invite_id: "i".into(),
            name: "n".into(),
        });
        assert!(mesh.confirm_open() && mesh.has_overlay(false, false));
        assert!(mesh.close_confirm());
        assert!(!mesh.has_overlay(false, true));
    }
}
