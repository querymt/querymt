//! `StartUi`: the state of the Start page (design D4 of
//! `finish-gpui-restructure`). Plain state and its logic; the page methods in
//! the parent module call it, then notify and talk to the store.

use gpui_kit::component::input::{InputState, TextareaState};
use gpui_kit::*;

use crate::store::launch::{LaunchProgress, RefusedLaunch};
use crate::store::{AgentsStore, Attachment};
use crate::ui::PendingOpen;
use crate::ui::profile_select::OptionSelect;
use crate::ui::smooth_scroll::SmoothScroll;
use crate::ui::workspace_select::WorkspaceField;

/// State of the Start page: the workspace and prompt fields, the options panel
/// with its selects, the attachments and the launch in progress. It holds no
/// `Context`: the page methods call it, then notify and talk to the store.
pub(in crate::ui) struct StartUi {
    pub(in crate::ui) cwd: Entity<InputState>,
    pub(in crate::ui) prompt: Entity<TextareaState>,
    pub(in crate::ui) options_open: bool,
    pub(in crate::ui) attachments: Vec<Attachment>,
    pub(in crate::ui) attach_error: Option<String>,
    #[cfg(any(target_family = "wasm", test))]
    pub(in crate::ui) browser_paste_epoch: u64,
    /// The session this window is starting from the start page.
    pub(in crate::ui) launch: LaunchProgress,
    pub(in crate::ui) launch_task: Option<Task<()>>,
    /// The last start sent nothing, since delegates could not be set.
    pub(in crate::ui) refused: Option<RefusedLaunch>,
    /// A session to open once its agent has listed it.
    pub(in crate::ui) pending_open: Option<PendingOpen>,
    /// The Profile and Target selects of the Options panel.
    pub(in crate::ui) select: OptionSelect,
    /// The composer's workspace field, editing `cwd`.
    pub(in crate::ui) workspace: Entity<WorkspaceField>,
}

impl StartUi {
    pub(in crate::ui) fn new(
        store: &Entity<AgentsStore>,
        smooth_scroll: &SmoothScroll,
        window: &mut Window,
        cx: &mut App,
    ) -> Self {
        let cwd_value = store.read(cx).prefs().cwd.clone();
        let cwd = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("/path/on/the/agent/machine")
                .default_value(cwd_value)
        });
        let prompt = cx.new(|cx| {
            TextareaState::new(window, cx)
                .auto_grow(4, 14)
                .placeholder("Ask QueryMT to inspect, change, debug, explain, or plan something.")
        });
        let workspace = {
            let (store, cwd, scroll) = (store.clone(), cwd.clone(), smooth_scroll.clone());
            cx.new(|cx| WorkspaceField::new(store, cwd, false, scroll, cx))
        };
        Self {
            cwd,
            prompt,
            options_open: false,
            attachments: Vec::new(),
            attach_error: None,
            #[cfg(any(target_family = "wasm", test))]
            browser_paste_epoch: 0,
            launch: LaunchProgress::default(),
            launch_task: None,
            refused: None,
            pending_open: None,
            select: OptionSelect::new(window, cx),
            workspace,
        }
    }

    /// A popover of the page is open: the Options panel or one of its selects.
    pub(in crate::ui) fn has_overlay(&self) -> bool {
        self.options_open || self.select.has_overlay()
    }
}
