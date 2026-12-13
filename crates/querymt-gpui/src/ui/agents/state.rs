//! `AgentsUi`: the state of the Agents page (design D4 of
//! `finish-gpui-restructure`). Plain state and its logic; the page methods in
//! the parent module call it, then notify and talk to the store.

use gpui_kit::component::input::InputState;
use gpui_kit::*;

/// The add / edit dialog of an agent.
pub(in crate::ui) struct AgentDialog {
    pub editing: Option<String>,
    pub websocket: bool,
    pub error: Option<String>,
}

/// State of the Agents page: the add/edit dialog and its three inputs, the
/// open agent details and the delete confirmation. It holds no `Context`: the
/// page methods call it, then notify and talk to the store.
pub(in crate::ui) struct AgentsUi {
    pub(in crate::ui) dialog: Option<AgentDialog>,
    /// Agent whose details sheet is open.
    pub(in crate::ui) details: Option<String>,
    /// Agent awaiting delete confirmation.
    pub(in crate::ui) confirm_delete: Option<String>,
    pub(in crate::ui) name: Entity<InputState>,
    pub(in crate::ui) command: Entity<InputState>,
    pub(in crate::ui) address: Entity<InputState>,
}

impl AgentsUi {
    /// The dialog inputs; `details` is the agent whose sheet starts open.
    pub(in crate::ui) fn new(details: Option<String>, window: &mut Window, cx: &mut App) -> Self {
        let name = cx.new(|cx| InputState::new(window, cx).placeholder("e.g. Build server"));
        let command = cx.new(|cx| InputState::new(window, cx).placeholder("qmtcode --acp"));
        let address = cx.new(|cx| InputState::new(window, cx).placeholder("127.0.0.1:42069"));
        Self::with_inputs(details, [name, command, address])
    }

    fn with_inputs(
        details: Option<String>,
        [name, command, address]: [Entity<InputState>; 3],
    ) -> Self {
        Self {
            dialog: None,
            details,
            confirm_delete: None,
            name,
            command,
            address,
        }
    }

    /// The dialog, the details sheet or the delete confirmation is open.
    pub(in crate::ui) fn has_overlay(&self) -> bool {
        self.dialog.is_some() || self.details.is_some() || self.confirm_delete.is_some()
    }
}

#[cfg(test)]
mod tests {
    use super::{AgentDialog, AgentsUi};
    use gpui_kit::TestAppContext;
    use gpui_kit::component::input::InputState;

    fn dialog() -> AgentDialog {
        AgentDialog {
            editing: None,
            websocket: false,
            error: None,
        }
    }

    /// An `AgentsUi` needs three inputs, which need a window.
    fn agents_ui(cx: &mut TestAppContext) -> AgentsUi {
        let input = |cx: &mut TestAppContext| cx.add_window_view(InputState::new).0;
        AgentsUi::with_inputs(None, [input(cx), input(cx), input(cx)])
    }

    #[gpui_kit::test]
    fn agents_ui_reports_the_dialog_and_delete_confirmation(cx: &mut TestAppContext) {
        let mut agents = agents_ui(cx);
        assert!(!agents.has_overlay());
        agents.dialog = Some(dialog());
        assert!(agents.has_overlay());
        agents.dialog = None;
        agents.confirm_delete = Some("a".into());
        assert!(agents.has_overlay());
        agents.confirm_delete = None;
        agents.details = Some("a".into());
        assert!(agents.has_overlay());
        agents.details = None;
        assert!(!agents.has_overlay());
    }
}
