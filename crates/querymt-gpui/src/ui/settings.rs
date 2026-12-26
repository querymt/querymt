//! Settings page: General, Appearance, Keybindings, Providers, Profiles.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::{danger_btn, flat_btn, subtle};
use super::mesh::panel;
use super::{QmtApp, kit};
use crate::store::ProviderAuth;
use crate::store::prefs::{ImageSendMode, SendShortcut};
use crate::theme::{Accent, Appearance, Palette, Preset, ThemeId, palette};

mod providers;
mod state;

pub(super) use state::SettingsUi;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Appearance,
    Keybindings,
    Providers,
    Connectors,
    Profiles,
}

pub(super) const TABS: [(SettingsTab, IconName, &str, &str); 6] = [
    (
        SettingsTab::General,
        IconName::SlidersHorizontal,
        "General",
        "Sidebar, prompts and app data",
    ),
    (
        SettingsTab::Appearance,
        IconName::Palette,
        "Appearance",
        "Theme and accent color",
    ),
    (
        SettingsTab::Keybindings,
        IconName::Keyboard,
        "Keybindings",
        "Keyboard shortcuts",
    ),
    (
        SettingsTab::Profiles,
        IconName::WandSparkles,
        "Profiles",
        "Ready-made agent configurations",
    ),
    (
        SettingsTab::Providers,
        IconName::KeyRound,
        "Providers",
        "Authentication for models and services.",
    ),
    (
        SettingsTab::Connectors,
        IconName::Plug,
        "Connectors",
        "MCP servers to attach to sessions, and sign-in to the ones that need it.",
    ),
];

/// Curated profile templates are files on this computer: not in the web build
/// (the desktop app hides the section in its embedded UI too).
const HAS_PROFILE_TEMPLATES: bool = cfg!(not(target_family = "wasm"));

/// Rounded card that groups [`simple_row`]s (desktop `.settings-simple-row` list).
pub(super) fn settings_card(p: &Palette) -> Div {
    v_flex()
        .min_w_0()
        .rounded(kit::rpx(12.))
        .overflow_hidden()
        .bg(p.card)
}

/// One row of a [`settings_card`]: title and help on the left, control on the right.
pub(super) fn simple_row(
    title: impl Into<SharedString>,
    desc: impl Into<SharedString>,
    control: impl IntoElement,
    first: bool,
    p: &Palette,
) -> Div {
    let (subtle_border, _) = subtle(p);
    h_flex()
        .min_h(kit::rpx(59.))
        .justify_between()
        .gap_4()
        .px(kit::rpx(14.4))
        .py(kit::rpx(11.5))
        .when(!first, |el| el.border_t_1().border_color(subtle_border))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_size(kit::rpx(13.4))
                        .font_semibold()
                        .text_color(p.text)
                        .child(title.into()),
                )
                .child(
                    div()
                        .mt(kit::rpx(3.2))
                        .text_size(kit::rpx(12.))
                        .text_color(p.muted)
                        .child(desc.into()),
                ),
        )
        .child(control)
}

/// Collapsible section below a settings card (desktop `.settings-advanced`):
/// a quiet trigger row with title, help and chevron, then `content` when open.
fn disclosure(
    id: &'static str,
    title: &'static str,
    desc: &'static str,
    open: bool,
    on_toggle: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
    content: Option<Div>,
    p: &Palette,
) -> Div {
    let (subtle_border, subtle_surface) = subtle(p);
    let (hover_bg, hover_fg) = (subtle_surface, p.text);
    v_flex()
        .border_t_1()
        .border_color(subtle_border)
        .pt(kit::rpx(5.6))
        .child(
            h_flex()
                .id(id)
                .w_full()
                .justify_between()
                .gap_4()
                .px(kit::rpx(10.4))
                .py(kit::rpx(9.6))
                .rounded(kit::rpx(8.))
                .cursor_pointer()
                .text_color(p.muted)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .child(
                    v_flex()
                        .child(div().text_size(kit::rpx(12.5)).font_semibold().child(title))
                        .child(
                            div()
                                .mt(kit::rpx(2.4))
                                .text_size(kit::rpx(10.9))
                                .text_color(p.dim)
                                .child(desc),
                        ),
                )
                .child(kit::icon(
                    if open {
                        IconName::ChevronUp
                    } else {
                        IconName::ChevronDown
                    },
                    16.,
                    p.muted,
                ))
                .on_click(on_toggle),
        )
        .children(content.map(|c| c.mt(kit::rpx(5.6))))
}

/// Desktop `.state-panel`: icon, title and explanation, an action on the right.
fn profile_state_panel(
    title: &'static str,
    body: String,
    error: bool,
    action: AnyElement,
    p: &Palette,
) -> AnyElement {
    let (_, subtle_surface) = subtle(p);
    let (icon_bg, icon_fg) = if error {
        (p.danger.opacity(0.12), p.danger)
    } else {
        (subtle_surface, p.muted)
    };
    h_flex()
        .min_h(kit::rpx(84.))
        .gap(kit::rpx(12.8))
        .px_4()
        .py(kit::rpx(14.4))
        .rounded(kit::rpx(12.))
        .bg(if error {
            p.danger.opacity(0.08)
        } else {
            p.card
        })
        .child(
            div()
                .flex_none()
                .size(kit::rpx(34.4))
                .flex()
                .items_center()
                .justify_center()
                .rounded(kit::rpx(8.))
                .bg(icon_bg)
                .child(kit::icon(IconName::WandSparkles, 17., icon_fg)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(kit::rpx(2.9))
                .child(
                    div()
                        .text_size(kit::rpx(13.4))
                        .font_semibold()
                        .text_color(p.text)
                        .child(title),
                )
                .child(
                    div()
                        .text_size(kit::rpx(12.))
                        .text_color(p.muted)
                        .child(body),
                ),
        )
        .child(action)
        .into_any_element()
}

/// Title and help above a group of settings that is not a card row.
fn section_heading(title: &'static str, desc: &'static str, p: &Palette) -> Div {
    v_flex()
        .child(
            div()
                .text_size(kit::rpx(13.4))
                .font_semibold()
                .text_color(p.text)
                .child(title),
        )
        .child(
            div()
                .mt(kit::rpx(3.2))
                .text_size(kit::rpx(12.))
                .text_color(p.muted)
                .child(desc),
        )
}

const THEME_PREVIEW_H: f32 = 112.;

/// What the Theme swatch is painted with: the shown theme's own accent, never
/// the palette's, which holds a picked preset.
fn theme_swatch_colour(p: &Palette) -> Hsla {
    p.theme.accent()
}

/// The palette a preview of `theme` paints with, under `accent`.
fn preview_palette(theme: ThemeId, accent: Accent) -> Palette {
    Appearance { theme, accent }.palette()
}

/// Miniature app window drawn in `pal`: sidebar, header, text lines and a
/// composer with the accent dot.
fn theme_mock(pal: &Palette) -> Div {
    let bar = |w: f32| {
        div()
            .h(kit::rpx(6.))
            .w(kit::rpx(w))
            .rounded_full()
            .bg(pal.border)
    };
    // One turn, like the transcript: the user bubble sits right on the accent
    // tint (`Palette::accent_dim`), the assistant reply is plain text lines.
    let user_bubble = h_flex().justify_end().child(
        h_flex()
            .h(kit::rpx(12.))
            .w(kit::rpx(48.))
            .rounded(kit::rpx(4.))
            .bg(pal.accent_dim),
    );
    h_flex()
        .size_full()
        .rounded(kit::rpx(8.))
        .border_1()
        .border_color(pal.border)
        .bg(pal.bg)
        .overflow_hidden()
        .child(
            v_flex()
                .h_full()
                .w(relative(0.26))
                .flex_none()
                .gap(kit::rpx(6.))
                .p(kit::rpx(8.))
                // Overflow clipping is rectangular; round the painted child
                // to the frame's inner radius (8px minus its 1px border).
                .rounded_l(kit::rpx(7.))
                .bg(pal.card)
                .child(
                    div()
                        .size(kit::rpx(6.))
                        .rounded(kit::rpx(2.))
                        .bg(pal.border),
                )
                .child(bar(34.))
                .child(bar(26.))
                .child(bar(22.)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .gap(kit::rpx(6.))
                .p(kit::rpx(8.))
                .child(user_bubble)
                .child(bar(72.))
                .child(bar(52.))
                .child(div().flex_1())
                .child(
                    h_flex()
                        .h(kit::rpx(18.))
                        .justify_end()
                        .pr(kit::rpx(5.))
                        .rounded(kit::rpx(5.))
                        .border_1()
                        .border_color(pal.border)
                        .bg(pal.surface)
                        .child(div().size(kit::rpx(7.)).rounded_full().bg(pal.accent)),
                ),
        )
}

/// Preview for a theme mode: light, dark, or (System) light with its right
/// half shown in dark. Each is drawn in the theme chosen for its appearance.
fn theme_preview(
    mode: Option<bool>,
    dark: ThemeId,
    light: ThemeId,
    accent: Accent,
    p: &Palette,
) -> Div {
    let (light, dark) = (
        preview_palette(light, accent),
        preview_palette(dark, accent),
    );
    let base = div().relative().w_full().h(kit::rpx(THEME_PREVIEW_H));
    match mode {
        Some(true) => base.child(theme_mock(&dark)),
        Some(false) => base.child(theme_mock(&light)),
        None => base.child(theme_mock(&light)).child(
            // The dark mock is twice the half's width and anchored right,
            // so only its right half shows.
            div()
                .absolute()
                .top_0()
                .bottom_0()
                .right_0()
                .w(relative(0.5))
                .overflow_hidden()
                .rounded_r(kit::rpx(8.))
                .border_l_1()
                .border_color(p.border_strong)
                .child(
                    div()
                        .absolute()
                        .top_0()
                        .bottom_0()
                        .right_0()
                        .w(relative(2.))
                        .child(theme_mock(&dark)),
                ),
        ),
    }
}

/// Key combination and what it does, for the Keybindings tab.
type Binding = (Vec<&'static str>, &'static str);

fn keycap(k: &str, p: &Palette, cx: &App) -> Div {
    div()
        .px_1p5()
        .py(kit::rpx(1.))
        .min_w(kit::rpx(22.))
        .text_center()
        .rounded(kit::rpx(5.))
        // Translucent fill, no outline: matches the segment track and stays
        // visible on the `card` rows the keycaps sit on.
        .bg(p.chip)
        .text_color(p.muted)
        .font_family(kit::mono_family(cx))
        .text_xs()
        .child(k.to_string())
}

impl QmtApp {
    pub(super) fn render_settings(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *palette(cx);
        let tab = self.settings.tab;
        // Desktop: only agents with MCP servers to sign in to get the tab.
        let connectors = self.has_connectors(cx) || tab == SettingsTab::Connectors;

        let nav = v_flex().w(kit::rpx(220.)).flex_none().gap_0p5().children(
            TABS.iter()
                .filter(|t| HAS_PROFILE_TEMPLATES || t.0 != SettingsTab::Profiles)
                .filter(|t| connectors || t.0 != SettingsTab::Connectors)
                .map(|(t, icon, label, desc)| {
                    let t = *t;
                    let active = t == tab;
                    let hover = p.card;
                    h_flex()
                        .id(*label)
                        .gap_2p5()
                        .items_start()
                        .px_3()
                        .py_2()
                        .rounded(kit::rpx(10.))
                        .cursor_pointer()
                        .when(active, |el| el.bg(p.card))
                        .hover(move |s| s.bg(hover))
                        .child(div().pt_0p5().child(kit::icon(
                            *icon,
                            15.,
                            if active { p.accent } else { p.muted },
                        )))
                        .child(
                            // Constrained so long descriptions wrap inside the item.
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(div().text_sm().font_semibold().child(*label))
                                .child(div().text_xs().text_color(p.dim).child(*desc)),
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.settings.tab = t;
                            if t == SettingsTab::Profiles {
                                this.refresh_templates();
                            }
                            if t == SettingsTab::Providers
                                && let Some(agent) = this.store.read(cx).primary_agent()
                            {
                                this.store
                                    .update(cx, |s, cx| s.load_accounts(&agent, false, cx));
                            }
                            cx.notify();
                        }))
                }),
        );

        let body = match tab {
            SettingsTab::General => self.settings_general(&p, cx).into_any_element(),
            SettingsTab::Appearance => self.settings_appearance(&p, cx).into_any_element(),
            SettingsTab::Keybindings => self.settings_keys(&p, cx).into_any_element(),
            SettingsTab::Providers => self.settings_providers(false, &p, cx).into_any_element(),
            SettingsTab::Connectors => self.settings_connectors(&p, cx),
            SettingsTab::Profiles => self.settings_profiles(&p, cx).into_any_element(),
        };
        let (title, desc) = TABS
            .iter()
            .find(|x| x.0 == tab)
            .map(|x| (x.2, x.3))
            .unwrap_or_default();

        kit::page([
            kit::page_header(
                "Settings",
                None,
                Some("Appearance, behavior, provider access and profiles."),
                Vec::new(),
                &p,
            )
            .into_any_element(),
            h_flex()
                .items_start()
                // The tabs are above the page where it has no room beside them.
                .flex_wrap()
                .gap_6()
                .child(nav)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w(kit::rpx(330.))
                        .gap_3()
                        .child(
                            h_flex()
                                .items_start()
                                .justify_between()
                                .gap_4()
                                .child(
                                    v_flex()
                                        .child(div().text_lg().font_semibold().child(title))
                                        .when(tab != SettingsTab::Providers, |el| {
                                            el.child(
                                                div().text_sm().text_color(p.muted).child(desc),
                                            )
                                        }),
                                )
                                .when(tab == SettingsTab::Profiles, |el| {
                                    el.child(
                                        kit::loading_icon_button(
                                            "tpl-refresh",
                                            IconName::RefreshCw,
                                            "Refresh profiles",
                                            false,
                                            32.,
                                        )
                                        .on_click(
                                            cx.listener(|this, _, _, cx| {
                                                this.refresh_templates();
                                                cx.notify();
                                            }),
                                        ),
                                    )
                                })
                                .when(
                                    matches!(tab, SettingsTab::Providers | SettingsTab::Connectors),
                                    |el| {
                                        let store = self.store.read(cx);
                                        let agent = store.primary_agent();
                                        let loading = agent.as_ref().is_some_and(|a| {
                                            store.is_pending(a, "extras")
                                                || (tab == SettingsTab::Providers
                                                    && store.accounts_loading(a))
                                        });
                                        el.child(
                                            kit::loading_icon_button(
                                                "prov-refresh",
                                                IconName::RefreshCw,
                                                if tab == SettingsTab::Connectors {
                                                    "Refresh connectors"
                                                } else {
                                                    "Refresh providers"
                                                },
                                                loading,
                                                32.,
                                            )
                                            .on_click(
                                                cx.listener(|this, _, _, cx| this.refresh_page(cx)),
                                            ),
                                        )
                                    },
                                ),
                        )
                        .child(body),
                )
                .into_any_element(),
        ])
    }

    fn settings_general(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let prefs = self.store.read(cx).prefs().clone();

        let sidebar = settings_card(p)
            .child(simple_row(
                "Show pinned sessions in sidebar",
                "Keep pinned sessions above Open sessions.",
                kit::switch("sw-pinned")
                    .checked(prefs.show_pinned_sidebar)
                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                        let v = *v;
                        this.store.update(cx, |s, cx| {
                            s.update_prefs(|p| p.show_pinned_sidebar = v, cx)
                        });
                    })),
                true,
                p,
            ))
            .child(simple_row(
                "Collapse sidebar",
                "Show only icons in the left panel. Toggle anytime with Ctrl+B.",
                kit::switch("sw-collapse")
                    .checked(prefs.sidebar_collapsed)
                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                        let v = *v;
                        this.store
                            .update(cx, |s, cx| s.update_prefs(|p| p.sidebar_collapsed = v, cx));
                    })),
                false,
                p,
            ));

        // ---- Advanced: prompt encoding
        let advanced_open = self.settings.general_advanced_open;
        let advanced = advanced_open.then(|| {
            let modes = [
                (ImageSendMode::Image, "Native image"),
                (ImageSendMode::Resource, "Embedded resource"),
            ];
            let encoding = kit::segment_bar(p).children(modes.into_iter().map(|(mode, label)| {
                let id = match mode {
                    ImageSendMode::Image => "image-mode-image",
                    ImageSendMode::Resource => "image-mode-resource",
                };
                kit::segment(id, prefs.sending.image_send_mode == mode, p)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.update(cx, |s, cx| {
                            s.update_prefs(|p| p.sending.image_send_mode = mode, cx)
                        })
                    }))
            }));
            settings_card(p)
                .child(simple_row(
                    "Image attachment encoding",
                    "Send images as native ACP image blocks or embedded resources.",
                    encoding,
                    true,
                    p,
                ))
                .child(simple_row(
                    "Developer mode",
                    "Show developer-only tools: protocol debug events and message metadata.",
                    div().debug_selector(|| "sw-developer".into()).child(
                        kit::switch("sw-developer")
                            .checked(prefs.developer_mode)
                            .on_click(cx.listener(|this, v: &bool, _, cx| {
                                let v = *v;
                                this.store.update(cx, |s, cx| s.set_developer_mode(v, cx));
                            })),
                    ),
                    false,
                    p,
                ))
        });
        let advanced = disclosure(
            "general-advanced",
            "Advanced",
            "How prompts are sent to agents, and developer tools.",
            advanced_open,
            cx.listener(|this, _, _, cx| {
                this.settings.general_advanced_open = !this.settings.general_advanced_open;
                cx.notify();
            }),
            advanced,
            p,
        );

        // ---- Danger zone: reset app data
        let danger_open = self.settings.general_danger_open;
        let danger = danger_open.then(|| {
            settings_card(p).child(simple_row(
                "Reset app data",
                "Removes configured agents, saved MCP servers and preferences stored by this \
                 app, then starts \
                 over like a fresh install. Agent sessions, provider sign-ins and project \
                 files are not touched.",
                danger_btn("reset-app-data", true, p)
                    .child("Reset app data")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.settings.confirm_reset = true;
                        cx.notify();
                    })),
                true,
                p,
            ))
        });
        let danger = disclosure(
            "general-danger",
            "Danger zone",
            "Irreversible actions for app data.",
            danger_open,
            cx.listener(|this, _, _, cx| {
                this.settings.general_danger_open = !this.settings.general_danger_open;
                cx.notify();
            }),
            danger,
            p,
        );

        let setup = settings_card(p).child(simple_row(
            "Setup",
            "Walk through appearance, agent, providers and model again.",
            flat_btn("run-setup", true, true, p)
                .child("Run setup again")
                .on_click(cx.listener(|this, _, _, cx| this.open_setup(None, cx))),
            true,
            p,
        ));

        // The quick panel is a desktop feature: the web build has no section.
        #[cfg(not(target_family = "wasm"))]
        let quick = Some(self.settings_quick(&prefs, p, cx));
        #[cfg(target_family = "wasm")]
        let quick: Option<Div> = None;

        // Updates are a desktop feature: the web build has no updater.
        #[cfg(not(target_family = "wasm"))]
        let updates = Some(self.settings_updates(p, cx));
        #[cfg(target_family = "wasm")]
        let updates: Option<Div> = None;
        // Usage data has no meaning in the browser build.
        #[cfg(not(target_family = "wasm"))]
        let usage_data = Some(self.usage_data_controls(false, p, cx));
        #[cfg(target_family = "wasm")]
        let usage_data: Option<Div> = None;

        v_flex()
            .gap(kit::rpx(12.8))
            .child(sidebar)
            .children(quick)
            .child(setup)
            .children(updates)
            .children(usage_data)
            .child(advanced)
            .child(danger)
    }

    /// The quick panel: on or off, its global shortcut and whether that
    /// shortcut is registered.
    #[cfg(not(target_family = "wasm"))]
    fn settings_quick(
        &self,
        prefs: &crate::store::Prefs,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        use crate::quick::hotkey;

        let enabled = prefs.quick.enabled;
        let recording = self.settings.quick_recording;
        let shortcut = if prefs.quick.shortcut.is_empty() {
            hotkey::default_shortcut()
        } else {
            prefs.quick.shortcut.as_str()
        };
        let note = self.quick_shortcut_note(cx);
        let recorder = div()
            .id("quick-record-area")
            .debug_selector(|| "quick-record".into())
            .track_focus(&self.settings.quick_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if !this.settings.quick_recording {
                    return;
                }
                cx.stop_propagation();
                if ev.keystroke.key == "escape" {
                    this.settings.quick_recording = false;
                } else if let Some(shortcut) = hotkey::shortcut_from_keystroke(&ev.keystroke) {
                    this.settings.quick_recording = false;
                    this.store
                        .update(cx, |s, cx| s.set_quick_shortcut(&shortcut, cx));
                }
                cx.notify();
            }))
            .child(
                flat_btn("quick-record", true, recording, p)
                    .child(if recording {
                        "Press the new shortcut…".to_string()
                    } else {
                        hotkey::describe(shortcut)
                    })
                    .on_click(cx.listener(|this, _, window, cx| {
                        this.settings.quick_recording = !this.settings.quick_recording;
                        if this.settings.quick_recording {
                            this.settings.quick_focus.focus(window, cx);
                        }
                        cx.notify();
                    })),
            );
        settings_card(p)
            .child(simple_row(
                "Quick panel",
                "A floating chat you open with a global shortcut from any app. While it is on, \
                 QueryMT keeps running with a tray icon when the main window is closed.",
                kit::switch("sw-quick")
                    .checked(enabled)
                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                        let v = *v;
                        this.settings.quick_recording = false;
                        this.store.update(cx, |s, cx| s.set_quick_enabled(v, cx));
                    })),
                true,
                p,
            ))
            .when(enabled, |card| {
                card.child(simple_row("Shortcut", note, recorder, false, p))
            })
    }

    /// What the Shortcut row says: the shortcut when it is registered, why
    /// it is not otherwise, and the command to bind by hand.
    #[cfg(not(target_family = "wasm"))]
    pub(crate) fn quick_shortcut_note(&self, cx: &App) -> String {
        use crate::quick::{QuickHost, hotkey};

        let (status, error) = QuickHost::global(cx)
            .map(|host| {
                let host = host.read(cx);
                (host.hotkey_status(), host.hotkey_error().map(str::to_owned))
            })
            .unwrap_or((hotkey::HotkeyStatus::Off, None));
        if self.settings.quick_recording {
            return "Press the keys to use, with at least one modifier. Esc cancels.".into();
        }
        hotkey::status_lines(&status, error.as_deref()).join(" ")
    }

    /// Theme mode cards and accent swatches (desktop `AppearanceControls`),
    /// shared by Settings and setup.
    pub(super) fn appearance_controls(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        // Copy out `Copy` values: this runs on every render.
        let (mode, dark_theme, light_theme, accent) = {
            let prefs = &self.store.read(cx).prefs();
            (
                prefs.dark,
                prefs.theme_id(true),
                prefs.theme_id(false),
                prefs.accent_choice(),
            )
        };

        // ---- Application theme: one preview card per mode.
        let modes = [
            (None, "theme-system", "System"),
            (Some(false), "theme-light", "Light"),
            (Some(true), "theme-dark", "Dark"),
        ];
        let (hover, accent_dim, accent_fg) = (p.card_hover, p.accent_dim, p.accent);
        let theme_cards =
            h_flex()
                .gap(kit::rpx(12.))
                .children(modes.into_iter().map(|(card, id, label)| {
                    let selected = mode == card;
                    v_flex()
                        .id(id)
                        .flex_1()
                        .min_w_0()
                        .gap(kit::rpx(8.))
                        .p(kit::rpx(8.))
                        .rounded(kit::rpx(12.))
                        .border_1()
                        .cursor_pointer()
                        .map(|el| {
                            if selected {
                                el.bg(accent_dim).border_color(accent_fg)
                            } else {
                                el.bg(p.card)
                                    .border_color(transparent_black())
                                    .hover(move |s| s.bg(hover))
                            }
                        })
                        .child(theme_preview(card, dark_theme, light_theme, accent, p))
                        .child(
                            div()
                                .text_center()
                                .text_size(kit::rpx(12.5))
                                .font_semibold()
                                .text_color(if selected { p.text } else { p.muted })
                                .child(label),
                        )
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.store.update(cx, |s, cx| s.set_theme_mode(card, cx));
                            this.apply_theme(window, cx);
                        }))
                }));

        // ---- Dark and light theme.
        let theme_rows = settings_card(p)
            .child(self.theme_select_row(true, dark_theme, p, cx))
            .child(self.theme_select_row(false, light_theme, p, cx));

        // ---- Accent color: the theme's own, then the presets.
        let theme_swatch = {
            // The shown theme's own accent, never the palette's (which holds
            // a picked preset).
            let color = theme_swatch_colour(p);
            let selected = accent == Accent::Theme;
            div()
                .id("accent-theme")
                .debug_selector(|| "accent-theme".into())
                .size(kit::rpx(26.))
                .rounded_full()
                .p(kit::rpx(3.))
                .border(kit::rpx(2.))
                .border_color(if selected { color } else { transparent_black() })
                .cursor_pointer()
                .tooltip(move |window, cx| kit::wrap_tip("Theme").build(window, cx))
                .child(div().size_full().rounded_full().bg(color))
                .on_click(cx.listener(|this, _, window, cx| {
                    this.store.update(cx, |s, cx| {
                        s.update_prefs(|p| p.accent = Accent::Theme.id().to_string(), cx)
                    });
                    this.apply_theme(window, cx);
                }))
        };
        let swatches =
            h_flex()
                .flex_none()
                .gap_2()
                .child(theme_swatch)
                .children(Preset::all().map(|preset| {
                    let color = preset.color(p.dark);
                    let selected = accent == Accent::Preset(preset);
                    div()
                        .id(preset.id())
                        .debug_selector(move || format!("accent-{}", preset.id()))
                        .size(kit::rpx(26.))
                        .rounded_full()
                        .p(kit::rpx(3.))
                        .border(kit::rpx(2.))
                        .border_color(if selected { color } else { transparent_black() })
                        .cursor_pointer()
                        .tooltip(move |window, cx| kit::wrap_tip(preset.label()).build(window, cx))
                        .child(div().size_full().rounded_full().bg(color))
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.store.update(cx, |s, cx| {
                                s.update_prefs(
                                    |p| p.accent = Accent::Preset(preset).id().to_string(),
                                    cx,
                                )
                            });
                            this.apply_theme(window, cx);
                        }))
                }));

        v_flex()
            .gap(kit::rpx(12.8))
            .child(
                v_flex()
                    .gap(kit::rpx(8.))
                    .child(section_heading(
                        "Application theme",
                        "Follow the system or pick a fixed theme.",
                        p,
                    ))
                    .child(theme_cards),
            )
            .child(theme_rows)
            .child(settings_card(p).child(simple_row(
                "Accent color",
                "Theme uses the theme's own accent; a color overrides it. Applies instantly.",
                // Little room at a larger size: two lines, so the text has some.
                swatches.when(kit::rem_scale(cx) > 1. && self.side.room < 1080., |el| {
                    el.flex_wrap().w(kit::rpx(170.))
                }),
                true,
                p,
            )))
    }

    /// One "Dark theme" / "Light theme" row: a pill select over the themes of
    /// that appearance, the theme in use marked.
    fn theme_select_row(
        &self,
        dark: bool,
        current: ThemeId,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let (title, help, key) = if dark {
            (
                "Dark theme",
                "Shown in Dark mode, and in System mode when the desktop is dark.",
                "dark",
            )
        } else {
            (
                "Light theme",
                "Shown in Light mode, and in System mode when the desktop is light.",
                "light",
            )
        };
        let open = self.settings.theme_menu == Some(dark);
        let trigger = flat_btn(kit::keyed("theme-select", key), true, true, p)
            .debug_selector(move || format!("theme-select-{key}"))
            .min_w(kit::rpx(176.))
            .justify_between()
            .child(current.label())
            .child(kit::icon(
                if open {
                    IconName::ChevronUp
                } else {
                    IconName::ChevronDown
                },
                13.,
                p.muted,
            ))
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                if this.dismissed.closed_by(&format!("theme:{dark}"), ev) {
                    return;
                }
                this.settings.theme_menu = if this.settings.theme_menu == Some(dark) {
                    None
                } else {
                    Some(dark)
                };
                cx.notify();
            }));
        let menu = open.then(|| {
            let hover = p.card_hover;
            let items: Vec<AnyElement> =
                ThemeId::of_appearance(dark)
                    .into_iter()
                    .map(|theme| {
                        let selected = theme == current;
                        let swatch = theme.palette_swatches();
                        h_flex()
                            .id(kit::keyed("theme-option", theme.key()))
                            .debug_selector(move || format!("theme-option-{}", theme.key()))
                            .h(kit::rpx(30.))
                            .px_2()
                            .gap_2()
                            .flex_none()
                            .rounded(kit::rpx(6.))
                            .cursor_pointer()
                            .text_size(kit::rpx(12.))
                            .hover(move |s| s.bg(hover))
                            .child(h_flex().flex_none().gap(kit::rpx(2.)).children(swatch.map(
                                |c| {
                                    div()
                                        .size(kit::rpx(10.))
                                        .rounded_full()
                                        .border_1()
                                        .border_color(p.border_strong)
                                        .bg(c)
                                },
                            )))
                            .child(div().flex_1().truncate().child(theme.label()))
                            .when(selected, |el| {
                                el.child(
                                    div()
                                        .debug_selector(move || {
                                            format!("theme-selected-{}", theme.key())
                                        })
                                        .child(kit::icon(IconName::Check, 13., p.accent)),
                                )
                            })
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.settings.theme_menu = None;
                                this.store.update(cx, |s, cx| {
                                    s.update_prefs(
                                        |prefs| {
                                            let key = theme.key().to_string();
                                            if dark {
                                                prefs.theme_dark = key;
                                            } else {
                                                prefs.theme_light = key;
                                            }
                                        },
                                        cx,
                                    )
                                });
                                this.apply_theme(window, cx);
                            }))
                            .into_any_element()
                    })
                    .collect();
            deferred(
                v_flex()
                    .id(kit::keyed("theme-menu", key))
                    .debug_selector(move || format!("theme-menu-{key}"))
                    .absolute()
                    .top(kit::rpx(36.))
                    .right_0()
                    .w(kit::rpx(232.))
                    .max_h(kit::rpx(320.))
                    .overflow_y_scroll()
                    .p_1()
                    .rounded(kit::rpx(10.))
                    .bg(p.popover)
                    .border_1()
                    .border_color(p.border)
                    .when(p.overlay_shadow(), |el| el.shadow_lg())
                    .occlude()
                    .on_mouse_down_out(cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        if this.settings.theme_menu.take().is_some() {
                            this.dismissed.record(format!("theme:{dark}"), ev);
                        }
                        cx.notify();
                    }))
                    .children(items),
            )
            .with_priority(1)
        });
        simple_row(
            title,
            help,
            div().relative().child(trigger).children(menu),
            dark,
            p,
        )
    }

    fn settings_appearance(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let prefs = self.store.read(cx).prefs().clone();
        let text_card = self.text_card(p, cx);
        let motion_card = settings_card(p).child(simple_row(
                "Fade in streamed text",
                "Replies and reasoning fade in word by word as they arrive. Off when the system reduces motion.",
                kit::switch("sw-stream-fade")
                    .checked(prefs.stream_fade.unwrap_or(true))
                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                        let v = *v;
                        this.store
                            .update(cx, |s, cx| s.update_prefs(|p| p.stream_fade = Some(v), cx));
                    })),
                true,
                p,
            ));

        // ---- Mouse-wheel scrolling (collapsible: rarely changed).
        let scroll_open = self.settings.appearance_scroll_open;
        let scroll = scroll_open.then(|| {
            let smoothing = if prefs.scroll_smoothing.is_empty() {
                super::smooth_scroll::DEFAULT_PRESET
            } else {
                prefs.scroll_smoothing.as_str()
            };
            let scroll_seg =
                kit::segment_bar(p).children(super::smooth_scroll::PRESETS.iter().enumerate().map(
                    |(ix, (id, label, _))| {
                        let id: &'static str = id;
                        kit::segment(("scroll-smoothing", ix), smoothing == id, p)
                            .label(*label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.store.update(cx, |s, cx| {
                                    s.update_prefs(|p| p.scroll_smoothing = id.to_string(), cx)
                                })
                            }))
                    },
                ));

            let curve = if prefs.scroll_curve.is_empty() {
                super::smooth_scroll::DEFAULT_CURVE
            } else {
                prefs.scroll_curve.as_str()
            };
            let curve_seg =
                kit::segment_bar(p).children(super::smooth_scroll::CURVES.iter().enumerate().map(
                    |(ix, (id, label, _))| {
                        let id: &'static str = id;
                        kit::segment(("scroll-curve", ix), curve == id, p)
                            .label(*label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.store.update(cx, |s, cx| {
                                    s.update_prefs(|p| p.scroll_curve = id.to_string(), cx)
                                })
                            }))
                    },
                ));

            let inertia = if prefs.scroll_inertia.is_empty() {
                super::smooth_scroll::DEFAULT_INERTIA
            } else {
                prefs.scroll_inertia.as_str()
            };
            let inertia_seg =
                kit::segment_bar(p).children(super::smooth_scroll::INERTIAS.iter().enumerate().map(
                    |(ix, (id, label, _))| {
                        let id: &'static str = id;
                        kit::segment(("scroll-inertia", ix), inertia == id, p)
                            .label(*label)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                this.store.update(cx, |s, cx| {
                                    s.update_prefs(|p| p.scroll_inertia = id.to_string(), cx)
                                })
                            }))
                    },
                ));

            settings_card(p)
                .child(simple_row(
                    "Smoothing",
                    "How long mouse-wheel steps take to settle.",
                    scroll_seg,
                    true,
                    p,
                ))
                .child(simple_row(
                    "Curve",
                    "Ease out starts at full speed and slows. Ease in-out ramps up first, like browsers.",
                    curve_seg,
                    false,
                    p,
                ))
                .child(simple_row(
                    "Inertia",
                    "Fast wheel spins scroll further, and the view coasts briefly after you stop.",
                    inertia_seg,
                    false,
                    p,
                ))
        });
        let scroll = disclosure(
            "appearance-scroll",
            "Mouse-wheel scrolling",
            "Smoothing, curve and inertia. Trackpads are unaffected.",
            scroll_open,
            cx.listener(|this, _, _, cx| {
                this.settings.appearance_scroll_open = !this.settings.appearance_scroll_open;
                cx.notify();
            }),
            scroll,
            p,
        );

        v_flex()
            .gap(kit::rpx(12.8))
            .child(self.appearance_controls(p, cx))
            .child(text_card)
            .child(motion_card)
            .child(scroll)
    }

    fn settings_keys(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mac = cx.platform_info().is_mac();
        let m: &'static str = if mac { "Cmd" } else { "Ctrl" };
        let send = self.store.read(cx).prefs().send_shortcut;
        // The same keys the composer uses and shows (`SendShortcut`).
        let send_keys = send.keys(mac);
        let newline_keys = send.newline_keys();
        let alternate_keys = send.alternate_keys(mac);
        // The browser keeps its own back, forward and reload keys.
        let navigation: Vec<Binding> = if cfg!(target_family = "wasm") {
            vec![
                (vec!["Backspace"], "Back (outside text fields)"),
                (vec!["Shift", "Backspace"], "Forward (outside text fields)"),
                (vec!["Mouse back / forward"], "Back / Forward"),
            ]
        } else {
            vec![
                (
                    if mac {
                        vec!["Cmd", "["]
                    } else {
                        vec!["Alt", "←"]
                    },
                    "Back",
                ),
                (
                    if mac {
                        vec!["Cmd", "]"]
                    } else {
                        vec!["Alt", "→"]
                    },
                    "Forward",
                ),
                (vec!["Backspace"], "Back (outside text fields)"),
                (vec!["Shift", "Backspace"], "Forward (outside text fields)"),
                (vec!["Mouse back / forward"], "Back / Forward"),
                (vec!["F5"], "Refresh the page"),
                (vec![m, "R"], "Refresh the page"),
            ]
        };
        let mut global: Vec<Binding> = vec![
            (vec![m, "N"], "New session"),
            (vec![m, "P"], "Switch session"),
            (vec![m, "Shift", "P"], "Toggle command palette"),
            (vec![m, "B"], "Toggle sidebar"),
            (vec![m, "Shift", "B"], "Widen sidebar, then reset its width"),
            (vec![m, "1-9"], "Open sidebar session 1-9"),
            (vec![m, "0"], "Open sidebar session 10"),
            (vec!["Esc"], "Close dialog or popover"),
            (vec![m, "Q"], "Quit"),
        ];
        // The browser zooms the page with these keys.
        if !cfg!(target_family = "wasm") {
            global.extend([
                (vec![m, "+"], "Larger interface"),
                (vec![m, "−"], "Smaller interface"),
            ]);
        }
        let groups: [(&str, Vec<Binding>); 4] = [
            ("Global", global),
            ("Navigation", navigation),
            (
                "Session view",
                vec![
                    (vec!["Esc", "Esc"], "Cancel the running agent"),
                    (vec![m, "Z"], "Undo workspace to latest turn"),
                    (vec![m, "Shift", "Z"], "Redo workspace change"),
                ],
            ),
            (
                "Composer",
                vec![
                    (vec![m, "M"], "Open model quick picker"),
                    (vec![m, "T"], "Cycle reasoning option"),
                    (vec!["Tab"], "Cycle mode option"),
                    (
                        send_keys,
                        "Send prompt (the chosen steer or queue while the agent works)",
                    ),
                    (
                        alternate_keys,
                        "Send the other way once while the agent works (queue instead of steer, or steer instead of queue)",
                    ),
                    (newline_keys, "New line in prompt"),
                ],
            ),
        ];
        let (subtle_border, _) = subtle(p);
        let row = |first: bool| {
            h_flex()
                .gap_4()
                .px(kit::rpx(14.4))
                .py_2p5()
                .when(!first, |el| el.border_t_1().border_color(subtle_border))
        };
        let label = |text: &'static str| {
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .font_semibold()
                .text_color(p.text)
                .child(text)
        };
        let keys = |keys: &[&str]| {
            h_flex()
                .flex_none()
                .gap_1()
                .text_xs()
                .text_color(p.dim)
                .children(keys.iter().enumerate().flat_map(|(ix, k)| {
                    let plus = (ix > 0).then(|| div().child("+").into_any_element());
                    plus.into_iter()
                        .chain(std::iter::once(keycap(k, p, cx).into_any_element()))
                }))
        };

        let send_options = [
            (SendShortcut::Enter, "send-enter", "Enter"),
            (SendShortcut::ShiftEnter, "send-shift-enter", "Shift+Enter"),
            (
                SendShortcut::SecondaryEnter,
                "send-secondary-enter",
                if mac { "Cmd+Enter" } else { "Ctrl+Enter" },
            ),
        ];
        let mut send_picker = Some(kit::segment_bar(p).children(send_options.into_iter().map(
            |(value, id, text)| {
                kit::segment(id, send == value, p)
                    .label(text)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store
                            .update(cx, |s, cx| s.update_prefs(|p| p.send_shortcut = value, cx))
                    }))
            },
        )));

        v_flex()
            .gap(kit::rpx(12.8))
            .children(groups.into_iter().map(|(title, entries)| {
                let composer = title == "Composer";
                v_flex()
                    .gap_1p5()
                    .child(
                        div()
                            .px_1()
                            .text_size(kit::rpx(13.4))
                            .font_semibold()
                            .text_color(p.text)
                            .child(title),
                    )
                    .child(
                        settings_card(p)
                            .children(entries.into_iter().enumerate().map(|(ix, (combo, text))| {
                                row(ix == 0).child(label(text)).child(keys(&combo))
                            }))
                            .when_some(
                                composer.then(|| send_picker.take()).flatten(),
                                |el, picker| {
                                    el.child(
                                        row(false)
                                            .py_1()
                                            .child(label("Send messages with"))
                                            .child(picker),
                                    )
                                },
                            ),
                    )
            }))
    }

    /// Provider sign-in and API keys; `list_only` (setup) leaves out the
    /// overview and maintenance.
    pub(super) fn settings_providers(
        &self,
        list_only: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(v) = Self::provider_view(list_only, p, self.store.read(cx)) else {
            return panel(p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("The agent is not running, so providers cannot be shown. Open Agents to start it or see why it failed.")
                .into_any_element();
        };
        let list = self.provider_rows(&v, cx);
        v_flex()
            .gap(kit::rpx(12.8))
            .when(!list_only, |el| el.child(Self::provider_overview(&v)))
            .when(v.usage_failed, |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(p.muted)
                        .child("Usage unavailable"),
                )
            })
            .when_some(v.error.clone(), |el, err| {
                el.child(Self::provider_error(&v, err, cx))
            })
            .child(list)
            .when(!list_only, |el| el.child(self.provider_maintenance(&v, cx)))
            .into_any_element()
    }

    /// Re-read the curated templates and their enabled state.
    pub(super) fn refresh_templates(&mut self) {
        self.settings.templates = crate::profile_templates::list();
    }

    fn enable_template(&mut self, id: &str, cx: &mut Context<Self>) {
        let feedback = match crate::profile_templates::enable(id) {
            Ok(updated) => {
                let message = format!("{} is ready to use.", updated.name);
                if let Ok(list) = &mut self.settings.templates
                    && let Some(slot) = list.iter_mut().find(|t| t.id == updated.id)
                {
                    *slot = updated;
                }
                // Running agents pick the new file up; refresh their profile lists.
                let agents = self.store.read(cx).connected_ids();
                self.store.update(cx, |s, cx| {
                    for a in &agents {
                        s.refresh_extras(a, cx);
                    }
                });
                (message, false)
            }
            Err(err) => (err, true),
        };
        self.settings
            .template_feedback
            .insert(id.to_string(), feedback);
        cx.notify();
    }

    /// Desktop `ProfilesSettingsPanel`: curated templates with Enable / Details,
    /// then the "How profiles work" disclosure.
    fn settings_profiles(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let (subtle_border, subtle_surface) = subtle(p);
        let refresh = |id: &'static str, label: &'static str, cx: &mut Context<Self>| {
            flat_btn(id, true, true, p)
                .child(label)
                .on_click(cx.listener(|this, _, _, cx| {
                    this.refresh_templates();
                    cx.notify();
                }))
                .into_any_element()
        };

        let list: AnyElement = match &self.settings.templates {
            Err(err) => profile_state_panel(
                "Profiles could not be loaded",
                err.clone(),
                true,
                refresh("tpl-retry", "Try again", cx),
                p,
            ),
            Ok(templates) if templates.is_empty() => profile_state_panel(
                "No curated profiles available",
                "Refresh to check for ready-made configurations.".to_string(),
                false,
                refresh("tpl-empty-refresh", "Refresh", cx),
                p,
            ),
            Ok(templates) => {
                let count = templates.len();
                let hover = p.card_hover;
                let rows = templates.iter().enumerate().map(|(ix, t)| {
                    let key: SharedString = t.id.clone().into();
                    let open = self.settings.template_details.contains(&t.id);
                    let feedback = self.settings.template_feedback.get(&t.id).cloned();

                    let enable = (!t.enabled()).then(|| {
                        let id = t.id.clone();
                        flat_btn(kit::keyed("tpl-enable", key.clone()), true, true, p)
                            .child("Enable")
                            .on_click(cx.listener(move |this, _, _, cx| {
                                cx.stop_propagation();
                                this.enable_template(&id, cx)
                            }))
                    });
                    let end = h_flex().flex_none().gap_2().children(enable).child(
                        div()
                            .size(kit::rpx(28.))
                            .flex()
                            .items_center()
                            .justify_center()
                            .child(kit::icon(
                                if open {
                                    IconName::ChevronUp
                                } else {
                                    IconName::ChevronDown
                                },
                                15.,
                                p.muted,
                            )),
                    );

                    let detail_row = |label: &'static str, value: String| {
                        h_flex()
                            .gap(kit::rpx(11.2))
                            .text_size(kit::rpx(11.2))
                            .text_color(p.muted)
                            .child(
                                div()
                                    .w(kit::rpx(88.))
                                    .flex_none()
                                    .font_semibold()
                                    .text_color(p.dim)
                                    .child(label),
                            )
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .font_family(kit::mono_family(cx))
                                    .child(value),
                            )
                    };
                    let details = open.then(|| {
                        v_flex()
                            .gap(kit::rpx(5.6))
                            .px(kit::rpx(12.))
                            .py(kit::rpx(10.4))
                            .rounded(kit::rpx(8.))
                            .bg(subtle_surface)
                            .when(!t.tags.is_empty(), |el| {
                                el.child(detail_row("Tags", t.tags.join(", ")))
                            })
                            .child(detail_row("Profile ID", t.id.clone()))
                            .when_some(t.user_path.clone(), |el, path| {
                                el.child(detail_row("Installed at", path))
                            })
                    });
                    let feedback = feedback.map(|(message, error)| {
                        div()
                            .text_size(kit::rpx(11.5))
                            .text_color(if error { p.danger } else { p.success })
                            .child(message)
                    });

                    // GPUI's overflow mask is rectangular, so the list can't clip
                    // its rows: the first and last rows round their own corners.
                    let (first, last) = (ix == 0, ix + 1 == count);
                    let has_body = details.is_some() || feedback.is_some();
                    let id = t.id.clone();
                    v_flex()
                        .id(kit::keyed("tpl-row", key.clone()))
                        .relative()
                        .min_w_0()
                        .bg(if open { hover } else { p.card })
                        .when(first, |el| el.rounded_t(kit::rpx(12.)))
                        .when(last, |el| el.rounded_b(kit::rpx(12.)))
                        .when(!first, |el| el.border_t_1().border_color(subtle_border))
                        .child(
                            h_flex()
                                .id(kit::keyed("tpl-head", key))
                                .relative()
                                .min_w_0()
                                .gap_3()
                                .pl(kit::rpx(18.))
                                .pr(kit::rpx(10.))
                                .py(kit::rpx(12.))
                                .cursor_pointer()
                                .when(first, |el| el.rounded_t(kit::rpx(12.)))
                                .when(last && !has_body, |el| el.rounded_b(kit::rpx(12.)))
                                .hover(move |s| s.bg(hover))
                                // Enabled: the same leading green bar as a
                                // connected provider.
                                .when(t.enabled(), |el| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .left(kit::rpx(7.))
                                            .top(kit::rpx(14.))
                                            .bottom(kit::rpx(14.))
                                            .w(kit::rpx(3.))
                                            .rounded_full()
                                            .bg(p.success),
                                    )
                                })
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .overflow_hidden()
                                        .child(
                                            div()
                                                .truncate()
                                                .text_size(kit::rpx(13.4))
                                                .font_semibold()
                                                .text_color(p.text)
                                                .child(t.name.clone()),
                                        )
                                        .child(
                                            div()
                                                .mt(kit::rpx(3.2))
                                                .truncate()
                                                .text_size(kit::rpx(12.))
                                                .text_color(p.muted)
                                                .child(t.description.clone()),
                                        ),
                                )
                                .child(end)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.settings.template_details.remove(&id) {
                                        this.settings.template_details.insert(id.clone());
                                    }
                                    cx.notify();
                                })),
                        )
                        .when(has_body, |el| {
                            el.child(
                                v_flex()
                                    .min_w_0()
                                    .gap(kit::rpx(7.2))
                                    .px(kit::rpx(12.))
                                    .pb(kit::rpx(12.))
                                    .children(feedback)
                                    .children(details),
                            )
                        })
                        .into_any_element()
                });
                v_flex()
                    .min_w_0()
                    .rounded(kit::rpx(12.))
                    .bg(p.card)
                    .children(rows)
                    .into_any_element()
            }
        };

        let help_open = self.settings.templates_help_open;
        let help = help_open.then(|| {
            v_flex()
                .px(kit::rpx(14.4))
                .py(kit::rpx(12.))
                .rounded(kit::rpx(12.))
                .bg(subtle_surface)
                .child(
                    div()
                        .max_w(kit::rpx(672.))
                        .text_size(kit::rpx(12.))
                        .text_color(p.muted)
                        .child(
                            "Profiles are stored as TOML configuration files in ~/.qmt/profiles. \
                             Enabling a curated profile never overwrites an existing copy, and \
                             running agents pick up profile changes automatically.",
                        ),
                )
        });
        let help = disclosure(
            "profiles-help",
            "How profiles work",
            "Storage, updates, and existing copies",
            help_open,
            cx.listener(|this, _, _, cx| {
                this.settings.templates_help_open = !this.settings.templates_help_open;
                cx.notify();
            }),
            help,
            p,
        );

        v_flex().gap(kit::rpx(12.8)).child(list).child(help)
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum ProviderState {
    Attention,
    Setup,
    Connected,
}

impl ProviderState {
    fn rank(self) -> u8 {
        self as u8
    }
}

/// Desktop `providerConnectionState`.
fn provider_state(pr: &ProviderAuth) -> ProviderState {
    if pr.usable() {
        ProviderState::Connected
    } else if pr.oauth_status.as_deref() == Some("expired") {
        ProviderState::Attention
    } else {
        ProviderState::Setup
    }
}

/// What the provider reports about its account, under the row's summary:
/// limits, plan and credits; a short line when the query failed. Nothing for
/// providers without account data or credential (the summary says why).
fn provider_usage(
    entry: Option<&crate::store::accounts::AccountEntry>,
    p: &Palette,
) -> Option<AnyElement> {
    use crate::store::accounts::AccountEntry;
    match entry? {
        AccountEntry::Ok(account)
            if !account.limits.is_empty()
                || account
                    .credits
                    .as_ref()
                    .and_then(crate::store::accounts::credits_label)
                    .is_some() =>
        {
            Some(kit::account_summary(account, p).into_any_element())
        }
        AccountEntry::Error => Some(
            div()
                .text_size(kit::rpx(11.5))
                .text_color(p.dim)
                .child("Usage unavailable")
                .into_any_element(),
        ),
        _ => None,
    }
}

/// Desktop `providerConnectionSummary`.
fn provider_summary(pr: &ProviderAuth) -> &'static str {
    match pr.preferred_method.as_deref() {
        Some("env_var") if pr.has_env_api_key => "Env key",
        Some("api_key") if pr.has_stored_api_key => "API key",
        _ if pr.oauth_status.as_deref() == Some("connected") => "OAuth",
        _ if pr.has_stored_api_key => "API key",
        _ if pr.has_env_api_key => "Env key",
        _ if pr.oauth_status.as_deref() == Some("expired") => "Expired",
        _ if pr.needs_no_credentials() => "No credentials",
        _ => "Needs setup",
    }
}

fn capitalize(text: &str) -> String {
    let mut chars = text.chars();
    chars
        .next()
        .map(|first| first.to_uppercase().chain(chars).collect())
        .unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::SettingsTab;
    use crate::ui::{Page, QmtApp};
    use gpui_kit::AppContext as _;

    /// A provider row shows usage only when there is some to show, or a
    /// short line when the query failed; never for API keys without account
    /// data or a missing credential (the row's summary says that already).
    #[test]
    fn provider_rows_show_usage_only_when_reported() {
        use crate::store::accounts::AccountEntry;
        use querymt::plugin::{ProviderAccount, UsageLimit};
        let p = crate::theme::Palette::dark();
        let mut account = ProviderAccount::new();
        account.push_limit(UsageLimit::new("primary", 40.));

        assert!(super::provider_usage(None, &p).is_none());
        assert!(
            super::provider_usage(Some(&AccountEntry::Ok(ProviderAccount::new())), &p).is_none(),
            "an empty snapshot has nothing to show"
        );
        assert!(super::provider_usage(Some(&AccountEntry::Ok(account)), &p).is_some());
        assert!(super::provider_usage(Some(&AccountEntry::Error), &p).is_some());
    }
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::{Value, json};

    #[cfg(not(target_family = "wasm"))]
    #[gpui_kit::test]
    fn unavailable_hotkey_shows_cli_hint(cx: &mut gpui_kit::TestAppContext) {
        use crate::quick::{QuickHost, hotkey::Hotkey};

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let store = crate::store::automations::schedule_ui_fixture();
        let store = cx.update(|cx| cx.new(|_| store));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store.clone(), window, cx))
        });
        // The host starts with the panel off; a desktop without a
        // shortcut service is stood in for before it is turned on, so
        // that no real shortcut, tray icon or socket is created.
        let host =
            cx.update(|cx| QuickHost::install(store.clone(), Some((handle, app.clone())), cx));
        host.update(cx, |host, _| {
            host.set_hotkey_for_test(Hotkey::Unavailable("no GlobalShortcuts portal".into()))
        });
        store.update(cx, |s, _| s.prefs_mut().quick.enabled = true);
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings.tab = SettingsTab::General;
            });
            window.render_frame(cx);
        })
        .unwrap();
        let note = cx.update(|cx| app.read(cx).quick_shortcut_note(cx));
        assert!(note.contains("unavailable"), "{note}");
        assert!(note.contains("no GlobalShortcuts portal"), "{note}");
        assert!(note.contains("querymt-gpui --quick"), "{note}");
        // The row with the recorder is on the page.
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("quick-record").is_some());
    }

    #[gpui_kit::test]
    fn collapsed_provider_renders_only_its_busiest_limit(cx: &mut gpui_kit::TestAppContext) {
        use crate::store::{ProviderAuth, accounts::AccountEntry};
        use querymt::plugin::{ProviderAccount, UsageLimit};
        let mut store = crate::store::automations::schedule_ui_fixture();
        let rt = store.runtime_mut_for_test("test-agent");
        rt.auth_state.providers.push(ProviderAuth {
            provider: "test".into(),
            display_name: "Test provider".into(),
            ..Default::default()
        });
        let mut account = ProviderAccount::new();
        account.push_limit(UsageLimit::new("quiet", 7.));
        account.push_limit(UsageLimit::new("busy", 85.));
        rt.auth_state
            .accounts
            .by_provider
            .insert("test".into(), AccountEntry::Ok(account));
        let store = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);

            cx.new(|_| store)
        });
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.page = Page::Settings;
                app.settings.tab = SettingsTab::Providers;
                cx.notify();
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("account-meter-busy").is_some());
        assert!(vcx.debug_bounds("account-meter-quiet").is_none());
    }

    /// A percentage stays on one line at a large interface size, in the
    /// provider's row and in its opened card.
    #[gpui_kit::test]
    fn usage_percentages_stay_on_one_line(cx: &mut gpui_kit::TestAppContext) {
        use crate::store::{ProviderAuth, accounts::AccountEntry};
        use querymt::plugin::{ProviderAccount, UsageLimit};
        let mut store = crate::store::automations::schedule_ui_fixture();
        store.prefs_mut().ui_font_size = Some(28.);
        let rt = store.runtime_mut_for_test("test-agent");
        for (id, used) in [("a", 5.), ("b", 29.), ("c", 100.)] {
            rt.auth_state.providers.push(ProviderAuth {
                provider: id.into(),
                display_name: id.into(),
                ..Default::default()
            });
            let mut account = ProviderAccount::new();
            account.push_limit(UsageLimit::new(id, used));
            let entry = AccountEntry::Ok(account);
            rt.auth_state.accounts.by_provider.insert(id.into(), entry);
        }
        let store = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            cx.new(|_| store)
        });
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        for open in [false, true] {
            cx.update_window(handle, |_, window, cx| {
                app.update(cx, |app, cx| {
                    app.apply_theme(window, cx);
                    app.page = Page::Settings;
                    app.settings.tab = SettingsTab::Providers;
                    if open {
                        let all = ["a", "b", "c"].map(String::from);
                        app.settings.provider_open.extend(all);
                    }
                    cx.notify();
                });
                window.render_frame(cx);
            })
            .unwrap();
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            let [five, more, full] = ["account-meter-a", "account-meter-b", "account-meter-c"]
                .map(|id| vcx.debug_bounds(id).expect("on screen").size.height);
            assert_eq!((more, full), (five, five), "open: {open}");
        }
    }

    #[gpui_kit::test]
    fn developer_mode_is_a_general_setting(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let store = crate::store::automations::schedule_ui_fixture();
        let store = cx.update(|cx| cx.new(|_| store));
        // Tall: the Advanced section is far down the General page.
        let (handle, app) = crate::ui::test_window::open(
            cx,
            Some(gpui_kit::size(gpui_kit::px(1280.), gpui_kit::px(2400.))),
            |window, cx| cx.new(|cx| QmtApp::new(store, window, cx)),
        );
        let store = cx.update(|cx| app.read(cx).store.clone());
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings.tab = SettingsTab::General;
                app.settings.general_advanced_open = true;
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let switch = vcx
            .debug_bounds("sw-developer")
            .expect("Developer mode switch");
        vcx.simulate_click(switch.center(), gpui_kit::Modifiers::none());
        assert!(store.read_with(cx, |s, _| s.prefs().developer_mode));
    }

    #[gpui_kit::test]
    fn plugin_update_shows_progress_then_the_outcome(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let store = cx.update(|cx| cx.new(|_| store));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        let store = cx.update(|cx| app.read(cx).store.clone());
        let render = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        };
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings.tab = SettingsTab::Providers;
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("maint-progress").is_none());
        let update = vcx.debug_bounds("maint-update").expect("Update button");
        vcx.simulate_click(update.center(), gpui_kit::Modifiers::none());
        let progress = |cx: &mut gpui_kit::TestAppContext| {
            store.read_with(cx, |s, _| {
                s.runtime("test-agent").unwrap().plugin_progress.clone()
            })
        };
        // Until the agent reports a step, the update shows as starting.
        assert_eq!(progress(cx).unwrap().plugin, "Preparing update");
        render(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("maint-progress").is_some());

        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.notify_for_test(
                    "test-agent",
                    "_querymt/pluginUpdateStatus",
                    json!({ "plugin_name": "openai", "image_reference": "ghcr.io/o",
                            "phase": "downloading", "bytes_downloaded": 5, "percent": 50.0 }),
                    cx,
                )
            })
        });
        assert_eq!(progress(cx).unwrap().status(), "downloading · 50%");
        render(cx);

        // Opening Settings asks for the sign-in status first.
        let sent: Vec<Value> = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str(&r).unwrap())
            .collect();
        let request = sent
            .iter()
            .find(|r| r["method"] == "_querymt/updatePlugins")
            .expect("update sent");
        rpc.handle(
            &json!({ "id": request["id"], "result": { "results": [
                { "plugin_name": "openai", "success": true },
                { "plugin_name": "xai", "success": true }
            ] } })
            .to_string(),
        );
        cx.run_until_parked();
        store.read_with(cx, |s, _| {
            let rt = s.runtime("test-agent").unwrap();
            assert_eq!(rt.plugin_progress, None);
            assert_eq!(rt.maintenance, Some(("Updated 2 plugins.".into(), false)));
        });
        render(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("maint-progress").is_none());
    }

    // ---- themes

    use crate::store::{AgentsStore, Prefs};
    use crate::theme::{Accent, Appearance, Preset, ThemeId};
    use gpui_kit::{AnyWindowHandle, Entity, Modifiers, TestAppContext, VisualTestContext};

    fn theme(key: &str, dark: bool) -> ThemeId {
        let id = ThemeId::resolve(key, dark);
        assert_eq!(*id.key(), *key, "no such theme");
        id
    }

    /// Settings -> Appearance with `prefs` applied, as the app starts.
    fn appearance_page(
        cx: &mut TestAppContext,
        prefs: impl FnOnce(&mut Prefs),
    ) -> (AnyWindowHandle, Entity<QmtApp>, Entity<AgentsStore>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        prefs(store.prefs_mut());
        let store = cx.update(|cx| cx.new(|_| store));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store.clone(), window, cx))
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.apply_theme(window, cx);
                app.go(Page::Settings, cx);
                app.settings.tab = SettingsTab::Appearance;
            });
            window.render_frame(cx);
        })
        .unwrap();
        (handle, app, store)
    }

    fn render(cx: &mut TestAppContext, handle: AnyWindowHandle) {
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    /// Where `selector` is on screen, if it is.
    fn bounds(
        cx: &mut TestAppContext,
        handle: AnyWindowHandle,
        selector: &str,
    ) -> Option<gpui_kit::Bounds<gpui_kit::Pixels>> {
        let selector: &'static str = Box::leak(selector.to_string().into_boxed_str());
        VisualTestContext::from_window(handle, cx).debug_bounds(selector)
    }

    fn click(cx: &mut TestAppContext, handle: AnyWindowHandle, selector: &str) {
        let at = bounds(cx, handle, selector)
            .unwrap_or_else(|| panic!("{selector} is not on screen"))
            .center();
        VisualTestContext::from_window(handle, cx).simulate_click(at, Modifiers::none());
        render(cx, handle);
    }

    /// Scroll the open theme menu until `selector` is inside it.
    fn scroll_to(cx: &mut TestAppContext, handle: AnyWindowHandle, menu: &str, selector: &str) {
        let at = bounds(cx, handle, menu).expect("the menu is open").center();
        for _ in 0..40 {
            let (menu_b, row_b) = (
                bounds(cx, handle, menu).expect("menu"),
                bounds(cx, handle, selector).expect("row"),
            );
            if row_b.bottom() <= menu_b.bottom() && row_b.top() >= menu_b.top() {
                return;
            }
            VisualTestContext::from_window(handle, cx).simulate_event(gpui_kit::ScrollEvent {
                position: at,
                delta: gpui_kit::ScrollDelta::Pixels(gpui_kit::point(
                    gpui_kit::px(0.),
                    gpui_kit::px(-60.),
                )),
                ..Default::default()
            });
            render(cx, handle);
        }
        panic!("{selector} never came into view");
    }

    fn shown_bg(cx: &mut TestAppContext) -> gpui_kit::Hsla {
        cx.update(|cx| crate::theme::palette(cx).bg)
    }

    fn lists_only(cx: &mut TestAppContext, dark: bool) {
        let (handle, ..) = appearance_page(cx, |_| {});
        let which = if dark { "dark" } else { "light" };
        assert!(bounds(cx, handle, &format!("theme-select-{which}")).is_some());
        click(cx, handle, &format!("theme-select-{which}"));
        let shown = ThemeId::of_appearance(dark);
        let hidden = ThemeId::of_appearance(!dark);
        assert_eq!(shown.len(), if dark { 33 } else { 17 });
        for id in shown {
            assert!(
                bounds(cx, handle, &format!("theme-option-{}", id.key())).is_some(),
                "{}",
                id.label()
            );
        }
        for id in hidden {
            assert!(
                bounds(cx, handle, &format!("theme-option-{}", id.key())).is_none(),
                "{}",
                id.label()
            );
        }
    }

    #[gpui_kit::test]
    fn dark_select_lists_only_dark_themes(cx: &mut TestAppContext) {
        lists_only(cx, true);
    }

    #[gpui_kit::test]
    fn light_select_lists_only_light_themes(cx: &mut TestAppContext) {
        lists_only(cx, false);
    }

    #[gpui_kit::test]
    fn picking_the_shown_appearance_applies_at_once(cx: &mut TestAppContext) {
        let (handle, _, store) = appearance_page(cx, |p| p.dark = Some(true));
        let before = shown_bg(cx);
        click(cx, handle, "theme-select-dark");
        scroll_to(cx, handle, "theme-menu-dark", "theme-option-tokyo-night");
        click(cx, handle, "theme-option-tokyo-night");
        let tokyo = theme("tokyo-night", true);
        assert_eq!(
            store.read_with(cx, |s, _| s.prefs().theme_dark.clone()),
            "tokyo-night"
        );
        let bg = shown_bg(cx);
        assert_ne!(bg, before);
        assert_eq!(
            bg,
            Appearance {
                theme: tokyo,
                accent: Accent::Theme
            }
            .palette()
            .bg
        );
        assert!(
            bounds(cx, handle, "theme-option-tokyo-night").is_none(),
            "the menu closed"
        );
    }

    #[gpui_kit::test]
    fn picking_the_other_appearance_keeps_the_window(cx: &mut TestAppContext) {
        let (handle, _, store) = appearance_page(cx, |p| {
            p.dark = Some(true);
            p.theme_dark = "tokyo-night".into();
        });
        let before = cx.update(|cx| *crate::theme::palette(cx));
        assert_eq!(before.theme, theme("tokyo-night", true));
        click(cx, handle, "theme-select-light");
        scroll_to(
            cx,
            handle,
            "theme-menu-light",
            "theme-option-solarized-light",
        );
        click(cx, handle, "theme-option-solarized-light");
        assert_eq!(
            store.read_with(cx, |s, _| s.prefs().theme_light.clone()),
            "solarized-light"
        );
        assert_eq!(cx.update(|cx| *crate::theme::palette(cx)), before);
    }

    #[gpui_kit::test]
    fn select_marks_the_theme_in_use(cx: &mut TestAppContext, other: &mut TestAppContext) {
        // A saved id that names no theme, and one that names a light theme.
        for (cx, saved) in [(cx, "removed-theme"), (other, "solarized-light")] {
            let (handle, _, store) = appearance_page(cx, |p| p.theme_dark = saved.into());
            click(cx, handle, "theme-select-dark");
            assert!(
                bounds(cx, handle, "theme-selected-qmt-dark").is_some(),
                "{saved}"
            );
            for id in ThemeId::of_appearance(true).into_iter().skip(1) {
                assert!(bounds(cx, handle, &format!("theme-selected-{}", id.key())).is_none());
            }
            assert_eq!(
                store.read_with(cx, |s, _| s.prefs().theme_dark.clone()),
                saved
            );
        }
    }

    /// The test platform has no public way to flip the window's appearance:
    /// the window is light, and the dark half is given to the same code the
    /// appearance observer runs.
    #[gpui_kit::test]
    fn system_mode_switches_between_the_chosen_themes(cx: &mut TestAppContext) {
        let (handle, app, _) = appearance_page(cx, |p| {
            p.dark = None;
            p.theme_dark = "catppuccin-mocha".into();
            p.theme_light = "catppuccin-latte".into();
        });
        let (mocha, latte) = (
            theme("catppuccin-mocha", true),
            theme("catppuccin-latte", false),
        );
        let shown = |cx: &mut TestAppContext| cx.update(|cx| crate::theme::palette(cx).theme);
        // The window's own (light) appearance, as the observer reads it.
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.apply_theme(window, cx))
        })
        .unwrap();
        assert_eq!(shown(cx), latte);
        cx.update(|cx| app.update(cx, |app, cx| app.apply_theme_for(true, cx)));
        assert_eq!(shown(cx), mocha);
        cx.update(|cx| app.update(cx, |app, cx| app.apply_theme_for(false, cx)));
        assert_eq!(shown(cx), latte);
    }

    #[gpui_kit::test]
    fn theme_swatch_is_selected_by_default(cx: &mut TestAppContext) {
        let (handle, _, store) = appearance_page(cx, |_| {});
        let prefs = store.read_with(cx, |s, _| s.prefs().clone());
        assert_eq!(prefs.accent_choice(), Accent::Theme);
        assert!(bounds(cx, handle, "accent-theme").is_some());
        // Orange is a preset like any other: not selected until picked.
        assert_ne!(prefs.accent_choice(), Accent::Preset(Preset::ORANGE));
        click(cx, handle, "accent-orange");
        assert_eq!(
            store.read_with(cx, |s, _| s.prefs().accent_choice()),
            Accent::Preset(Preset::ORANGE)
        );
    }

    #[test]
    fn theme_swatch_shows_the_theme_accent_with_a_preset() {
        let tokyo = theme("tokyo-night", true);
        let blue = Preset::all().find(|p| p.id() == "blue").expect("blue");
        let p = Appearance {
            theme: tokyo,
            accent: Accent::Preset(blue),
        }
        .palette();
        assert_eq!(super::theme_swatch_colour(&p), tokyo.accent());
        assert_ne!(super::theme_swatch_colour(&p), p.accent);
        assert_eq!(p.accent, blue.color(true));
    }

    #[gpui_kit::test]
    fn picking_theme_swatch_restores_the_theme_accent(cx: &mut TestAppContext) {
        let (handle, _, store) = appearance_page(cx, |p| {
            p.dark = Some(true);
            p.theme_dark = "tokyo-night".into();
            p.accent = "blue".into();
        });
        let tokyo = theme("tokyo-night", true);
        let accent = |cx: &mut TestAppContext| cx.update(|cx| crate::theme::palette(cx).accent);
        assert_ne!(accent(cx), tokyo.accent());
        click(cx, handle, "accent-theme");
        assert_eq!(store.read_with(cx, |s, _| s.prefs().accent.clone()), "");
        assert_eq!(accent(cx), tokyo.accent());
    }

    #[test]
    fn previews_show_the_chosen_themes() {
        let (dark, light) = (theme("gruvbox-dark", true), theme("flexoki-light", false));
        assert_eq!(
            super::preview_palette(dark, Accent::Theme).bg,
            dark.palette_swatches()[0]
        );
        assert_eq!(
            super::preview_palette(light, Accent::Theme).bg,
            light.palette_swatches()[0]
        );
        assert_ne!(
            super::preview_palette(dark, Accent::Theme).bg,
            super::preview_palette(ThemeId::QMT_DARK, Accent::Theme).bg
        );
    }
}
