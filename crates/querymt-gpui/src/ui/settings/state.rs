//! `SettingsUi`: the state of the Settings page (design D4 of
//! `finish-gpui-restructure`). Plain state and its logic; the page methods in
//! the parent module call it, then notify and talk to the store.

use std::collections::{HashMap, HashSet};

use gpui_kit::component::input::InputState;
use gpui_kit::*;

use super::SettingsTab;

/// State of the Settings page: the open tab, menus and disclosures, the provider key editor, the profile templates and the quick-panel shortcut recorder.
pub(in crate::ui) struct SettingsUi {
    pub(in crate::ui) tab: SettingsTab,
    /// Settings is recording the quick panel's shortcut: the next key
    /// combination becomes it.
    #[cfg(not(target_family = "wasm"))]
    pub(in crate::ui) quick_recording: bool,
    #[cfg(not(target_family = "wasm"))]
    pub(in crate::ui) quick_focus: FocusHandle,
    pub(in crate::ui) key_editing: Option<String>,
    /// Providers settings: expanded provider rows, the open auth-method menu,
    /// and the Advanced maintenance / failed-plugin disclosures.
    pub(in crate::ui) provider_open: HashSet<String>,
    pub(in crate::ui) method_menu: Option<String>,
    /// Appearance whose theme select is open (`true`: dark).
    pub(in crate::ui) theme_menu: Option<bool>,
    pub(in crate::ui) failed_plugins_open: bool,
    /// General settings: Advanced / Danger zone disclosures and the reset confirmation.
    pub(in crate::ui) general_advanced_open: bool,
    /// The details under the Usage data switch are open (Settings; setup always shows them).
    pub(in crate::ui) usage_data_info_open: bool,
    pub(in crate::ui) general_danger_open: bool,
    pub(in crate::ui) confirm_reset: bool,
    /// Profiles settings: curated templates (or why they could not be read),
    /// per-row feedback `(message, is_error)`, open Details rows and the
    /// "How profiles work" disclosure.
    pub(in crate::ui) templates: Result<Vec<crate::profile_templates::TemplateInfo>, String>,
    pub(in crate::ui) template_feedback: HashMap<String, (String, bool)>,
    pub(in crate::ui) template_details: HashSet<String>,
    pub(in crate::ui) templates_help_open: bool,
    /// Appearance settings: the mouse-wheel scrolling disclosure.
    pub(in crate::ui) appearance_scroll_open: bool,
    pub(in crate::ui) key_input: Entity<InputState>,
    pub(in crate::ui) oauth_code: Entity<InputState>,
}

impl SettingsUi {
    /// The page as the app starts: the General tab, everything closed.
    pub(in crate::ui) fn new(window: &mut Window, cx: &mut App) -> Self {
        let key_input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Paste API key")
                .masked(true)
        });
        let oauth_code =
            cx.new(|cx| InputState::new(window, cx).placeholder("Callback URL or code"));
        Self {
            tab: SettingsTab::General,
            #[cfg(not(target_family = "wasm"))]
            quick_recording: false,
            #[cfg(not(target_family = "wasm"))]
            quick_focus: cx.focus_handle(),
            key_editing: None,
            provider_open: HashSet::new(),
            method_menu: None,
            theme_menu: None,
            failed_plugins_open: false,
            general_advanced_open: false,
            usage_data_info_open: false,
            general_danger_open: false,
            confirm_reset: false,
            templates: crate::profile_templates::list(),
            template_feedback: HashMap::new(),
            template_details: HashSet::new(),
            templates_help_open: false,
            appearance_scroll_open: false,
            key_input,
            oauth_code,
        }
    }

    /// A menu or confirmation of the page is open. The provider's auth-method
    /// menu is part of the Providers page only; the others float over any page.
    pub(in crate::ui) fn has_overlay(&self, on_settings_page: bool) -> bool {
        self.theme_menu.is_some()
            || self.confirm_reset
            || (on_settings_page && self.method_menu.is_some())
    }

    /// Close the theme select; whether it was open.
    pub(in crate::ui) fn close_menus(&mut self) -> bool {
        self.theme_menu.take().is_some()
    }

    /// Dismiss the reset confirmation; whether there was one.
    pub(in crate::ui) fn close_confirmation(&mut self) -> bool {
        std::mem::take(&mut self.confirm_reset)
    }
}

#[cfg(test)]
mod tests {
    // Not `super::*`: the gpui glob brings a `test` macro that shadows `#[test]`.
    use gpui_kit::component::input::InputState;

    use super::SettingsUi;

    #[gpui_kit::test]
    fn settings_reports_an_open_method_menu_only_on_its_page(cx: &mut gpui_kit::TestAppContext) {
        let (_, vcx) = cx.add_window_view(InputState::new);
        let mut ui = vcx.update(SettingsUi::new);
        assert!(!ui.has_overlay(true) && !ui.has_overlay(false));

        ui.method_menu = Some("codex".into());
        assert!(ui.has_overlay(true));
        assert!(
            !ui.has_overlay(false),
            "the auth-method menu belongs to its page"
        );

        // The theme select and the reset confirmation float over any page, and each closes alone.
        ui.method_menu = None;
        ui.theme_menu = Some(true);
        ui.confirm_reset = true;
        assert!(ui.has_overlay(false));
        assert!(ui.close_menus());
        assert!(!ui.close_menus());
        assert!(ui.has_overlay(false));
        assert!(ui.close_confirmation());
        assert!(!ui.close_confirmation());
        assert!(!ui.has_overlay(false));
    }
}
