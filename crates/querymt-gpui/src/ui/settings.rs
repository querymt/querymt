//! Settings page: General, Appearance, Keybindings, Providers, Profiles.

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::input::Input;
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::{danger_btn, flat_btn, subtle};
use super::mesh::panel;
use super::{QmtApp, kit};
use crate::store::{ImageSendMode, ProviderAuth, SendShortcut};
use crate::theme::{Accent, Appearance, Palette, Preset, ThemeId, palette};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SettingsTab {
    General,
    Appearance,
    Keybindings,
    Providers,
    Connectors,
    Profiles,
}

const TABS: [(SettingsTab, IconName, &str, &str); 6] = [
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
        .rounded(px(12.))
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
        .min_h(px(59.))
        .justify_between()
        .gap_4()
        .px(px(14.4))
        .py(px(11.5))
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
                        .mt(px(3.2))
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
        .pt(px(5.6))
        .child(
            h_flex()
                .id(id)
                .w_full()
                .justify_between()
                .gap_4()
                .px(px(10.4))
                .py(px(9.6))
                .rounded(px(8.))
                .cursor_pointer()
                .text_color(p.muted)
                .hover(move |s| s.bg(hover_bg).text_color(hover_fg))
                .child(
                    v_flex()
                        .child(div().text_size(kit::rpx(12.5)).font_semibold().child(title))
                        .child(
                            div()
                                .mt(px(2.4))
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
        .children(content.map(|c| c.mt(px(5.6))))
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
        .min_h(px(84.))
        .gap(px(12.8))
        .px_4()
        .py(px(14.4))
        .rounded(px(12.))
        .bg(if error {
            p.danger.opacity(0.08)
        } else {
            p.card
        })
        .child(
            div()
                .flex_none()
                .size(px(34.4))
                .flex()
                .items_center()
                .justify_center()
                .rounded(px(8.))
                .bg(icon_bg)
                .child(kit::icon(IconName::WandSparkles, 17., icon_fg)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap(px(2.9))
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
                .mt(px(3.2))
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
    let bar = |w: f32| div().h(px(6.)).w(px(w)).rounded_full().bg(pal.border);
    // One turn, like the transcript: the user bubble sits right on the accent
    // tint (`Palette::accent_dim`), the assistant reply is plain text lines.
    let user_bubble = h_flex().justify_end().child(
        h_flex()
            .h(px(12.))
            .w(px(48.))
            .rounded(px(4.))
            .bg(pal.accent_dim),
    );
    h_flex()
        .size_full()
        .rounded(px(8.))
        .border_1()
        .border_color(pal.border)
        .bg(pal.bg)
        .overflow_hidden()
        .child(
            v_flex()
                .h_full()
                .w(relative(0.26))
                .flex_none()
                .gap(px(6.))
                .p(px(8.))
                // Overflow clipping is rectangular; round the painted child
                // to the frame's inner radius (8px minus its 1px border).
                .rounded_l(px(7.))
                .bg(pal.card)
                .child(div().size(px(6.)).rounded(px(2.)).bg(pal.border))
                .child(bar(34.))
                .child(bar(26.))
                .child(bar(22.)),
        )
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .h_full()
                .gap(px(6.))
                .p(px(8.))
                .child(user_bubble)
                .child(bar(72.))
                .child(bar(52.))
                .child(div().flex_1())
                .child(
                    h_flex()
                        .h(px(18.))
                        .justify_end()
                        .pr(px(5.))
                        .rounded(px(5.))
                        .border_1()
                        .border_color(pal.border)
                        .bg(pal.surface)
                        .child(div().size(px(7.)).rounded_full().bg(pal.accent)),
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
    let base = div().relative().w_full().h(px(THEME_PREVIEW_H));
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
                .rounded_r(px(8.))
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
        .py(px(1.))
        .min_w(px(22.))
        .text_center()
        .rounded(px(5.))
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
        let tab = self.settings_tab;
        // Desktop: only agents with MCP servers to sign in to get the tab.
        let connectors = self.has_connectors(cx) || tab == SettingsTab::Connectors;

        let nav = v_flex().w(px(220.)).flex_none().gap_0p5().children(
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
                        .rounded(px(10.))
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
                            this.settings_tab = t;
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
                .gap_6()
                .child(nav)
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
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
        let prefs = self.store.read(cx).prefs.clone();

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

        let models = settings_card(p).child(simple_row(
            "Switch model with the mode",
            "Changing a session's mode changes its model to the one last used in that mode. \
             The next prompt is sent without the previous model's cache.",
            div().debug_selector(|| "sw-mode-model".into()).child(
                kit::switch("sw-mode-model")
                    .checked(prefs.switches_model_with_mode())
                    .on_click(cx.listener(|this, v: &bool, _, cx| {
                        let v = *v;
                        this.store.update(cx, |s, cx| {
                            s.update_prefs(|p| p.mode_switches_model = Some(v), cx)
                        });
                    })),
            ),
            false,
            p,
        ));

        // ---- Advanced: prompt encoding
        let advanced_open = self.general_advanced_open;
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
                kit::segment(id, prefs.image_send_mode == mode, p)
                    .label(label)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store
                            .update(cx, |s, cx| s.update_prefs(|p| p.image_send_mode = mode, cx))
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
                this.general_advanced_open = !this.general_advanced_open;
                cx.notify();
            }),
            advanced,
            p,
        );

        // ---- Danger zone: reset app data
        let danger_open = self.general_danger_open;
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
                        this.confirm_reset = true;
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
                this.general_danger_open = !this.general_danger_open;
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

        v_flex()
            .gap(px(12.8))
            .child(sidebar)
            .child(models)
            .children(quick)
            .child(setup)
            .children(updates)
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
        let recording = self.quick_recording;
        let shortcut = if prefs.quick.shortcut.is_empty() {
            hotkey::default_shortcut()
        } else {
            prefs.quick.shortcut.as_str()
        };
        let note = self.quick_shortcut_note(cx);
        let recorder = div()
            .id("quick-record-area")
            .debug_selector(|| "quick-record".into())
            .track_focus(&self.quick_focus)
            .on_key_down(cx.listener(|this, ev: &KeyDownEvent, _, cx| {
                if !this.quick_recording {
                    return;
                }
                cx.stop_propagation();
                if ev.keystroke.key == "escape" {
                    this.quick_recording = false;
                } else if let Some(shortcut) = hotkey::shortcut_from_keystroke(&ev.keystroke) {
                    this.quick_recording = false;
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
                        this.quick_recording = !this.quick_recording;
                        if this.quick_recording {
                            this.quick_focus.focus(window, cx);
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
                        this.quick_recording = false;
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
        if self.quick_recording {
            return "Press the keys to use, with at least one modifier. Esc cancels.".into();
        }
        hotkey::status_lines(&status, error.as_deref()).join(" ")
    }

    /// Theme mode cards and accent swatches (desktop `AppearanceControls`),
    /// shared by Settings and setup.
    pub(super) fn appearance_controls(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        // Copy out `Copy` values: this runs on every render.
        let (mode, dark_theme, light_theme, accent) = {
            let prefs = &self.store.read(cx).prefs;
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
                .gap(px(12.))
                .children(modes.into_iter().map(|(card, id, label)| {
                    let selected = mode == card;
                    v_flex()
                        .id(id)
                        .flex_1()
                        .min_w_0()
                        .gap(px(8.))
                        .p(px(8.))
                        .rounded(px(12.))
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
                .size(px(26.))
                .rounded_full()
                .p(px(3.))
                .border_2()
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
                        .size(px(26.))
                        .rounded_full()
                        .p(px(3.))
                        .border_2()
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
            .gap(px(12.8))
            .child(
                v_flex()
                    .gap(px(8.))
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
                swatches,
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
        let open = self.theme_menu == Some(dark);
        let trigger = flat_btn(kit::keyed("theme-select", key), true, true, p)
            .debug_selector(move || format!("theme-select-{key}"))
            .min_w(px(176.))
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
                this.theme_menu = if this.theme_menu == Some(dark) {
                    None
                } else {
                    Some(dark)
                };
                cx.notify();
            }));
        let menu = open.then(|| {
            let hover = p.card_hover;
            let items: Vec<AnyElement> = ThemeId::of_appearance(dark)
                .into_iter()
                .map(|theme| {
                    let selected = theme == current;
                    let swatch = theme.palette_swatches();
                    h_flex()
                        .id(kit::keyed("theme-option", theme.key()))
                        .debug_selector(move || format!("theme-option-{}", theme.key()))
                        .h(px(30.))
                        .px_2()
                        .gap_2()
                        .flex_none()
                        .rounded(px(6.))
                        .cursor_pointer()
                        .text_size(kit::rpx(12.))
                        .hover(move |s| s.bg(hover))
                        .child(h_flex().flex_none().gap(px(2.)).children(swatch.map(|c| {
                            div()
                                .size(px(10.))
                                .rounded_full()
                                .border_1()
                                .border_color(p.border_strong)
                                .bg(c)
                        })))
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
                            this.theme_menu = None;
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
                    .top(px(36.))
                    .right_0()
                    .w(px(232.))
                    .max_h(px(320.))
                    .overflow_y_scroll()
                    .p_1()
                    .rounded(px(10.))
                    .bg(p.popover)
                    .border_1()
                    .border_color(p.border)
                    .when(p.overlay_shadow(), |el| el.shadow_lg())
                    .occlude()
                    .on_mouse_down_out(cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                        if this.theme_menu.take().is_some() {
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
        let prefs = self.store.read(cx).prefs.clone();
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
        let scroll_open = self.appearance_scroll_open;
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
                this.appearance_scroll_open = !this.appearance_scroll_open;
                cx.notify();
            }),
            scroll,
            p,
        );

        v_flex()
            .gap(px(12.8))
            .child(self.appearance_controls(p, cx))
            .child(text_card)
            .child(motion_card)
            .child(scroll)
    }

    fn settings_keys(&self, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let mac = cx.platform_info().is_mac();
        let m: &'static str = if mac { "Cmd" } else { "Ctrl" };
        let send = self.store.read(cx).prefs.send_shortcut;
        let send_keys: Vec<&'static str> = match send {
            SendShortcut::Enter => vec!["Enter"],
            SendShortcut::ShiftEnter => vec!["Shift", "Enter"],
            SendShortcut::SecondaryEnter => vec![m, "Enter"],
        };
        let newline_keys: Vec<&'static str> = match send {
            SendShortcut::Enter => vec!["Shift", "Enter"],
            _ => vec!["Enter"],
        };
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
        let groups: [(&str, Vec<Binding>); 4] = [
            (
                "Global",
                vec![
                    (vec![m, "N"], "New session"),
                    (vec![m, "P"], "Switch session"),
                    (vec![m, "Shift", "P"], "Toggle command palette"),
                    (vec![m, "B"], "Toggle sidebar"),
                    (vec![m, "1-9"], "Open sidebar session 1-9"),
                    (vec![m, "0"], "Open sidebar session 10"),
                    (vec!["Esc"], "Close dialog or popover"),
                    (vec![m, "Q"], "Quit"),
                ],
            ),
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
                    (send_keys, "Send prompt"),
                    (newline_keys, "New line in prompt"),
                ],
            ),
        ];
        let (subtle_border, _) = subtle(p);
        let row = |first: bool| {
            h_flex()
                .gap_4()
                .px(px(14.4))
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
            .gap(px(12.8))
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
        let store = self.store.read(cx);
        let not_running = |p: &Palette| {
            panel(p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("The agent is not running, so providers cannot be shown. Open Agents to start it or see why it failed.")
                .into_any_element()
        };
        let Some(agent) = store.primary_agent() else {
            return not_running(p);
        };
        let Some(rt) = store.runtime(&agent) else {
            return not_running(p);
        };

        // Desktop `sortProvidersByAction`: attention, then setup, then connected.
        let mut providers = rt.providers.clone();
        providers.sort_by(|a, b| {
            provider_state(a)
                .rank()
                .cmp(&provider_state(b).rank())
                .then_with(|| {
                    a.display_name
                        .to_lowercase()
                        .cmp(&b.display_name.to_lowercase())
                })
        });
        let oauth = rt.oauth.clone();
        let accounts = rt.accounts.clone();
        let error = rt.action_error.clone();
        let maintenance = rt.maintenance.clone();
        let failed = rt.failed_plugins.clone();
        let plugin_progress = rt.plugin_progress.clone();
        let model_count = rt.models.len();
        let (can_set_key, can_clear_key, can_set_method) = (
            rt.supports_method("querymt/auth/setApiToken"),
            rt.supports_method("querymt/auth/clearApiToken"),
            rt.supports_method("querymt/auth/setMethod"),
        );
        let busy: Vec<(bool, bool)> = providers
            .iter()
            .map(|pr| {
                let any = ["key", "oauth", "method"]
                    .iter()
                    .any(|k| store.is_pending(&agent, &format!("{k}:{}", pr.provider)));
                (
                    any,
                    store.is_pending(&agent, &format!("method:{}", pr.provider)),
                )
            })
            .collect();
        let (refreshing_models, updating_plugins) = (
            store.is_pending(&agent, "models"),
            store.is_pending(&agent, "plugins"),
        );
        let sign_in_locked = oauth.is_some();
        let usage_failed = !list_only && accounts.failed && !store.accounts_loading(&agent);

        let (subtle_border, subtle_surface) = subtle(p);

        // ---- overview (desktop `ProviderOverview`)
        let connected = providers
            .iter()
            .filter(|pr| provider_state(pr) == ProviderState::Connected)
            .count();
        let attention = providers
            .iter()
            .filter(|pr| provider_state(pr) == ProviderState::Attention)
            .count();
        let setup = providers.len() - connected - attention;
        let overview = h_flex()
            .gap_2()
            .text_sm()
            .text_color(p.muted)
            .child(format!("{connected} connected · {model_count} models"))
            .when(setup > 0, |el| {
                el.child(kit::chip(format!("{setup} need setup"), p))
            })
            .when(attention > 0, |el| {
                el.child(kit::tone_chip(
                    format!("{attention} need attention"),
                    p.warn,
                ))
            });

        // ---- provider rows (desktop `ProviderConnectionRow`)
        let count = providers.len();
        let mut rows: Vec<AnyElement> = Vec::new();
        for (ix, pr) in providers.iter().enumerate() {
            let state = provider_state(pr);
            let entry = (!list_only)
                .then(|| accounts.by_provider.get(&pr.provider))
                .flatten();
            let account = (!list_only)
                .then(|| accounts.account(&pr.provider))
                .flatten();
            let (pending, method_pending) = busy[ix];
            let pkey: SharedString = pr.provider.clone().into();
            let open = self.provider_open.contains(&pr.provider);
            let signing = oauth.as_ref().is_some_and(|f| f.provider == pr.provider);
            let primary = match state {
                ProviderState::Attention if pr.supports_oauth => "Reconnect",
                ProviderState::Setup => "Set up",
                _ => "Manage",
            };

            let primary_el: AnyElement = if signing {
                let a = agent.clone();
                h_flex()
                    .gap_1()
                    .child(
                        flat_btn(kit::keyed("prov-signing", pkey.clone()), false, true, p)
                            .child(kit::spinner(
                                kit::keyed("prov-spin", pkey.clone()),
                                14.,
                                p.muted,
                            ))
                            .child("Signing in…"),
                    )
                    .child(
                        kit::icon_button(
                            kit::keyed("prov-cancel", pkey.clone()),
                            IconName::CircleStop,
                            "Cancel sign-in",
                        )
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.cancel_oauth(&a, cx))
                        })),
                    )
                    .into_any_element()
            } else {
                // The whole header toggles the details; only an expired OAuth
                // connection keeps an explicit Reconnect action beside the chevron.
                let reconnect = primary == "Reconnect";
                let enabled = !pending && !sign_in_locked;
                let (a, prov) = (agent.clone(), pr.provider.clone());
                h_flex()
                    .flex_none()
                    .gap_2()
                    .when(reconnect, |el| {
                        el.child(
                            flat_btn(kit::keyed("prov-reconnect", pkey.clone()), enabled, true, p)
                                .text_color(p.warn)
                                .child(kit::icon(IconName::LogIn, 14., p.warn))
                                .child("Reconnect")
                                .when(enabled, |el| {
                                    el.on_click(cx.listener(move |this, _, _, cx| {
                                        cx.stop_propagation();
                                        this.store.update(cx, |s, cx| s.start_oauth(&a, &prov, cx));
                                    }))
                                }),
                        )
                    })
                    .child(
                        div()
                            .size(px(28.))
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
                    )
                    .into_any_element()
            };

            // Finish an OAuth flow in place (desktop opens a dialog for this).
            let oauth_box = oauth.as_ref().filter(|_| signing).map(|flow| {
                let (a, a2) = (agent.clone(), agent.clone());
                v_flex()
                    .gap_2()
                    .p_3()
                    .rounded(px(8.))
                    .bg(subtle_surface)
                    .child(div().text_size(kit::rpx(11.8)).text_color(p.muted).child(if flow.needs_code {
                        "A browser window opened. After approving, paste the callback URL or code here."
                    } else {
                        "A browser window opened. Approve the device there, then press Done."
                    }))
                    .child(
                        h_flex()
                            .gap_2()
                            .when(flow.needs_code, |el| el.child(Input::new(&self.oauth_code).small().flex_1()))
                            .when(!flow.needs_code, |el| el.child(div().flex_1()))
                            .child(kit::button(kit::keyed("oauth-cancel", pkey.clone())).small().label("Cancel").on_click(cx.listener(move |this, _, _, cx| {
                                this.store.update(cx, |s, cx| s.cancel_oauth(&a, cx))
                            })))
                            .child(kit::button(kit::keyed("oauth-done", pkey.clone())).small().primary().label("Done").on_click(cx.listener(move |this, _, window, cx| {
                                let code = this.oauth_code.read(cx).value().trim().to_string();
                                this.oauth_code.update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
                                this.store.update(cx, |s, cx| s.complete_oauth(&a2, code, cx));
                            }))),
                    )
            });

            let details = open.then(|| {
                let detail_row = |first: bool| {
                    h_flex()
                        .min_h(px(54.))
                        .justify_between()
                        .gap_4()
                        .px(px(12.))
                        .py(px(10.4))
                        .when(!first, |el| el.border_t_1().border_color(subtle_border))
                };
                let label = |title: &'static str, sub: Div| {
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .overflow_hidden()
                        .child(div().text_size(kit::rpx(11.8)).font_semibold().text_color(p.text).child(title))
                        .child(sub.mt(px(2.5)).text_size(kit::rpx(11.2)).text_color(p.muted))
                };

                // Authentication method: a pill select.
                let current = pr.preferred_method.clone().unwrap_or_else(|| "auto".into());
                let mut choices: Vec<(&'static str, &'static str)> = vec![("auto", "Auto"), ("api_key", "API key")];
                if pr.supports_oauth {
                    choices.push(("oauth", "OAuth"));
                }
                if pr.env_var_name.is_some() {
                    choices.push(("env_var", "Env var"));
                }
                let current_label = choices.iter().find(|c| c.0 == current).map_or(current.clone(), |c| c.1.to_string());
                let menu_open = self.method_menu.as_deref() == Some(pr.provider.as_str());
                let select_enabled = can_set_method && !method_pending;
                let prov = pr.provider.clone();
                let trigger = flat_btn(kit::keyed("prov-method", pkey.clone()), select_enabled, true, p)
                    .min_w(px(128.))
                    .justify_between()
                    .child(current_label)
                    .child(if method_pending {
                        kit::spinner(kit::keyed("prov-method-spin", pkey.clone()), 13., p.muted).into_any_element()
                    } else {
                        kit::icon(if menu_open { IconName::ChevronUp } else { IconName::ChevronDown }, 13., p.muted).into_any_element()
                    })
                    .when(select_enabled, |el| {
                        el.on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                            if this.dismissed.closed_by(&format!("method:{prov}"), ev) {
                                return;
                            }
                            this.method_menu = if this.method_menu.as_deref() == Some(prov.as_str()) { None } else { Some(prov.clone()) };
                            cx.notify();
                        }))
                    });
                let menu = menu_open.then(|| {
                    let hover = p.card_hover;
                    let items: Vec<AnyElement> = choices
                        .iter()
                        .map(|(value, text)| {
                            let (a, prov, value) = (agent.clone(), pr.provider.clone(), value.to_string());
                            let selected = value == current;
                            h_flex()
                                .id(kit::keyed("prov-method-opt", format!("{}:{value}", pr.provider)))
                                .h(px(30.))
                                .px_2()
                                .gap_2()
                                .rounded(px(6.))
                                .cursor_pointer()
                                .text_size(kit::rpx(12.))
                                .hover(move |s| s.bg(hover))
                                .child(div().flex_1().child(*text))
                                .when(selected, |el| el.child(kit::icon(IconName::Check, 13., p.accent)))
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.method_menu = None;
                                    if !selected {
                                        this.store.update(cx, |s, cx| s.set_auth_method(&a, &prov, &value, cx));
                                    }
                                    cx.notify();
                                }))
                                .into_any_element()
                        })
                        .collect();
                    deferred(
                        v_flex()
                            .id(kit::keyed("prov-method-menu", pkey.clone()))
                            .absolute()
                            .top(px(36.))
                            .right_0()
                            .w(px(160.))
                            .p_1()
                            .rounded(px(10.))
                            .bg(p.surface)
                            .border_1()
                            .border_color(p.border)
                            .shadow_lg()
                            .occlude()
                            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                                if let Some(prov) = this.method_menu.take() {
                                    this.dismissed.record(format!("method:{prov}"), ev);
                                }
                                cx.notify();
                            }))
                            .children(items),
                    )
                    .with_priority(1)
                });

                let show_set = can_set_key && pr.env_var_name.as_deref().is_some_and(|v| !v.trim().is_empty());
                let show_clear = show_set && can_clear_key && pr.has_stored_api_key;
                let oauth_connected = pr.oauth_status.as_deref() == Some("connected");
                let mut actions: Vec<AnyElement> = Vec::new();
                if pr.supports_oauth && !oauth_connected {
                    let enabled = !pending && !sign_in_locked;
                    let (a, prov) = (agent.clone(), pr.provider.clone());
                    actions.push(
                        flat_btn(kit::keyed("prov-signin", pkey.clone()), enabled, true, p)
                            .child(kit::icon(IconName::LogIn, 14., p.text))
                            .child(if pr.oauth_status.as_deref() == Some("expired") { "Reconnect OAuth" } else { "Sign in with OAuth" })
                            .when(enabled, |el| el.on_click(cx.listener(move |this, _, _, cx| this.store.update(cx, |s, cx| s.start_oauth(&a, &prov, cx)))))
                            .into_any_element(),
                    );
                }
                if pr.supports_oauth && oauth_connected {
                    let (a, prov) = (agent.clone(), pr.provider.clone());
                    actions.push(
                        flat_btn(kit::keyed("prov-signout", pkey.clone()), !pending, true, p)
                            .child(kit::icon(IconName::LogOut, 14., p.text))
                            .child("Disconnect OAuth")
                            .when(!pending, |el| el.on_click(cx.listener(move |this, _, _, cx| this.store.update(cx, |s, cx| s.logout_provider(&a, &prov, cx)))))
                            .into_any_element(),
                    );
                }
                if show_set {
                    let prov = pr.provider.clone();
                    actions.push(
                        flat_btn(kit::keyed("prov-setkey", pkey.clone()), !pending, true, p)
                            .child(kit::icon(IconName::KeyRound, 14., p.text))
                            .child(if pr.has_stored_api_key { "Replace API key" } else { "Set API key" })
                            .when(!pending, |el| {
                                el.on_click(cx.listener(move |this, _, window, cx| {
                                    this.key_editing = Some(prov.clone());
                                    this.key_input.update(cx, |s, cx| {
                                        s.set_value(SharedString::default(), window, cx);
                                        s.focus(window, cx);
                                    });
                                    cx.notify();
                                }))
                            })
                            .into_any_element(),
                    );
                }
                if show_clear {
                    let (a, prov) = (agent.clone(), pr.provider.clone());
                    actions.push(
                        danger_btn(kit::keyed("prov-clearkey", pkey.clone()), !pending, p)
                            .child(kit::icon(IconName::Trash, 14., p.danger))
                            .child("Clear API key")
                            .when(!pending, |el| el.on_click(cx.listener(move |this, _, _, cx| this.store.update(cx, |s, cx| s.clear_api_key(&a, &prov, cx)))))
                            .into_any_element(),
                    );
                }

                let editing = self.key_editing.as_deref() == Some(pr.provider.as_str());
                let editor = editing.then(|| {
                    let (a, prov) = (agent.clone(), pr.provider.clone());
                    h_flex()
                        .gap_2()
                        .px(px(12.))
                        .py(px(11.2))
                        .border_t_1()
                        .border_color(subtle_border)
                        .child(Input::new(&self.key_input).small().flex_1().mask_toggle())
                        .child(kit::button(kit::keyed("key-cancel", pkey.clone())).small().label("Cancel").on_click(cx.listener(|this, _, _, cx| {
                            this.key_editing = None;
                            cx.notify();
                        })))
                        .child(kit::button(kit::keyed("key-save", pkey.clone())).small().primary().label("Save").on_click(cx.listener(move |this, _, window, cx| {
                            let key = this.key_input.read(cx).value().trim().to_string();
                            if key.is_empty() {
                                return;
                            }
                            this.key_editing = None;
                            this.key_input.update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
                            this.store.update(cx, |s, cx| s.set_api_key(&a, &prov, key, cx));
                        })))
                });

                v_flex()
                    .mt_1()
                    .rounded(px(8.))
                    .bg(subtle_surface)
                    .child(
                        detail_row(true)
                            .child(label(
                                "Authentication method",
                                div().child(if can_set_method {
                                    "Choose the preferred credential source."
                                } else {
                                    "This agent version does not support changing the preferred auth method."
                                }),
                            ))
                            .child(div().relative().flex_none().child(trigger).children(menu)),
                    )
                    .child(detail_row(false).child(label("Provider ID", div().font_family(kit::mono_family(cx)).truncate().child(pr.provider.clone()))))
                    .when_some(pr.env_var_name.clone(), |el, env| {
                        el.child(
                            detail_row(false)
                                .child(label("Environment variable", div().font_family(kit::mono_family(cx)).truncate().child(env)))
                                .child(
                                    div()
                                        .flex_none()
                                        .text_size(kit::rpx(11.2))
                                        .text_color(if pr.has_env_api_key { p.success } else { p.dim })
                                        .child(if pr.has_env_api_key { "Available" } else { "Not set" }),
                                ),
                        )
                    })
                    .when(!actions.is_empty(), |el| {
                        el.child(h_flex().flex_wrap().gap(px(7.2)).px(px(12.)).py(px(11.2)).border_t_1().border_color(subtle_border).children(actions))
                    })
                    .children(editor)
            });

            let hover = p.card_hover;
            let strip = match state {
                ProviderState::Connected => Some(p.success),
                ProviderState::Attention => Some(p.warn),
                ProviderState::Setup => None,
            };
            // GPUI's overflow mask is rectangular, so the list can't clip its
            // rows: the first and last rows round their own outer corners.
            let (first, last) = (ix == 0, ix + 1 == count);
            let prov = pr.provider.clone();
            let has_body = oauth_box.is_some() || details.is_some();
            rows.push(
                v_flex()
                    .id(kit::keyed("prov-row", pkey.clone()))
                    .relative()
                    .min_w_0()
                    .bg(if open { hover } else { p.card })
                    .when(first, |el| el.rounded_t(px(12.)))
                    .when(last, |el| el.rounded_b(px(12.)))
                    .when(!first, |el| el.border_t_1().border_color(subtle_border))
                    .child(
                        h_flex()
                            .id(kit::keyed("prov-head", pkey))
                            .relative()
                            .min_w_0()
                            .gap_3()
                            .px_3()
                            .py_2()
                            .cursor_pointer()
                            .when(first, |el| el.rounded_t(px(12.)))
                            .when(last && !has_body, |el| el.rounded_b(px(12.)))
                            .hover(move |s| s.bg(hover))
                            .child(kit::dot(strip.unwrap_or(p.status_muted)))
                            .child(
                                h_flex()
                                    .flex_1()
                                    .min_w_0()
                                    .gap_2()
                                    .child(
                                        div()
                                            .font_semibold()
                                            .text_sm()
                                            .truncate()
                                            .child(pr.display_name.clone()),
                                    )
                                    .child(kit::chip(provider_summary(pr), p))
                                    .when_some(
                                        account.and_then(|a| a.plan.as_deref()),
                                        |el, plan| el.child(kit::chip(capitalize(plan), p)),
                                    ),
                            )
                            .when(!open, |el| {
                                el.children(
                                    account
                                        .and_then(crate::store::accounts::headline_limit)
                                        .map(|limit| kit::account_meter(limit, false, p)),
                                )
                            })
                            .child(primary_el)
                            .on_click(cx.listener(move |this, _, _, cx| {
                                if !this.provider_open.remove(&prov) {
                                    this.provider_open.insert(prov.clone());
                                }
                                this.method_menu = None;
                                cx.notify();
                            })),
                    )
                    .when(has_body, |el| {
                        el.child(
                            v_flex()
                                .min_w_0()
                                .gap(px(7.2))
                                .px(px(12.))
                                .pb(px(12.))
                                .children(entry.and_then(|entry| provider_usage(Some(entry), p)))
                                .children(oauth_box)
                                .children(details),
                        )
                    })
                    .into_any_element(),
            );
        }
        let list = if rows.is_empty() {
            panel(p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("No auth-enabled providers reported by this agent.")
                .into_any_element()
        } else {
            v_flex()
                .min_w_0()
                .rounded(px(12.))
                .bg(p.card)
                .children(rows)
                .into_any_element()
        };

        // ---- Advanced maintenance (desktop `ProviderMaintenance`)
        let maintenance_el =
            {
                let (a, a2) = (agent.clone(), agent.clone());
                let refresh = flat_btn("maint-refresh", !refreshing_models, false, p)
                    .child(if refreshing_models {
                        kit::spinner("maint-refresh-spin", 14., p.muted).into_any_element()
                    } else {
                        kit::icon(IconName::RefreshCw, 14., p.text).into_any_element()
                    })
                    .child(if refreshing_models {
                        "Refreshing…"
                    } else {
                        "Refresh models"
                    })
                    .when(!refreshing_models, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.refresh_models(&a, cx))
                        }))
                    });
                let update = flat_btn("maint-update", !updating_plugins, false, p)
                    .debug_selector(|| "maint-update".into())
                    .when(updating_plugins, |el| {
                        el.child(kit::spinner("maint-update-spin", 14., p.muted))
                    })
                    .child(if updating_plugins {
                        "Updating…"
                    } else {
                        "Update plugins"
                    })
                    .when(!updating_plugins, |el| {
                        el.on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.update_plugins(&a2, cx))
                        }))
                    });
                // Desktop `provider-maintenance-progress`.
                let progress_box = plugin_progress.clone().map(|pr| {
                    v_flex()
                        .id("maint-progress")
                        .debug_selector(|| "maint-progress".into())
                        .mx(px(14.4))
                        .my(px(11.2))
                        .px_3()
                        .py_2()
                        .gap(px(6.))
                        .rounded(px(8.))
                        .border_1()
                        .border_color(subtle_border)
                        .bg(subtle_surface)
                        .text_size(kit::rpx(12.))
                        .child(
                            h_flex()
                                .justify_between()
                                .gap_3()
                                .child(
                                    div()
                                        .font_semibold()
                                        .text_color(p.text)
                                        .child(pr.plugin.clone()),
                                )
                                .child(div().text_color(p.muted).child(pr.status())),
                        )
                        .when_some(pr.percent, |el, pct| {
                            el.child(
                                div()
                                    .h(px(4.))
                                    .w_full()
                                    .rounded_full()
                                    .bg(subtle_border)
                                    .child(
                                        div()
                                            .h_full()
                                            .w(relative(pct as f32 / 100.))
                                            .rounded_full()
                                            .bg(p.accent),
                                    ),
                            )
                        })
                        .when_some(pr.message, |el, msg| {
                            el.child(div().text_color(p.muted).child(msg))
                        })
                });
                let failed_open = self.failed_plugins_open;
                let failed_box =
                    (!failed.is_empty()).then(|| {
                        let n = failed.len();
                        v_flex()
                            .px(px(14.4))
                            .py(px(8.8))
                            .border_t_1()
                            .border_color(subtle_border)
                            .child(
                                h_flex()
                                    .id("maint-failed")
                                    .justify_between()
                                    .gap_4()
                                    .cursor_pointer()
                                    .text_size(kit::rpx(11.8))
                                    .font_semibold()
                                    .text_color(p.danger)
                                    .child(format!(
                                        "{n} plugin {}",
                                        if n == 1 {
                                            "update needs attention"
                                        } else {
                                            "updates need attention"
                                        }
                                    ))
                                    .child(kit::icon(
                                        if failed_open {
                                            IconName::ChevronUp
                                        } else {
                                            IconName::ChevronDown
                                        },
                                        14.,
                                        p.danger,
                                    ))
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.failed_plugins_open = !this.failed_plugins_open;
                                        cx.notify();
                                    })),
                            )
                            .when(failed_open, |el| {
                                el.child(v_flex().mt(px(8.8)).gap(px(5.6)).children(
                                    failed.iter().map(|(name, msg)| {
                                        h_flex()
                                            .items_start()
                                            .gap(px(11.2))
                                            .text_size(kit::rpx(11.5))
                                            .child(
                                                div()
                                                    .min_w(px(112.))
                                                    .text_color(p.text)
                                                    .font_semibold()
                                                    .child(name.clone()),
                                            )
                                            .child(
                                                div()
                                                    .flex_1()
                                                    .min_w_0()
                                                    .text_color(p.muted)
                                                    .child(msg.clone()),
                                            )
                                    }),
                                ))
                            })
                    });
                v_flex()
                    .gap_2()
                    .child(
                        h_flex()
                            .gap_2()
                            .border_t_1()
                            .border_color(subtle_border)
                            .pt_2()
                            .child(
                                div()
                                    .flex_1()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child("Maintenance"),
                            )
                            .child(refresh)
                            .child(update),
                    )
                    .children(progress_box)
                    .when_some(maintenance.clone(), |el, (msg, is_err)| {
                        let color = if is_err { p.danger } else { p.success };
                        el.child(
                            div()
                                .mx(px(14.4))
                                .my(px(11.2))
                                .px_3()
                                .py_2()
                                .rounded(px(8.))
                                .bg(color.opacity(0.1))
                                .text_size(kit::rpx(12.))
                                .text_color(color)
                                .child(msg),
                        )
                    })
                    .children(failed_box)
            };

        v_flex()
            .gap(px(12.8))
            .when(!list_only, |el| el.child(overview))
            .when(usage_failed, |el| {
                el.child(
                    div()
                        .text_sm()
                        .text_color(p.muted)
                        .child("Usage unavailable"),
                )
            })
            .when_some(error, |el, err| {
                let a = agent.clone();
                el.child(
                    h_flex()
                        .gap_2()
                        .px_3()
                        .py_2()
                        .rounded(px(10.))
                        .bg(p.danger.opacity(0.1))
                        .text_sm()
                        .child(kit::icon(IconName::CircleAlert, 15., p.danger))
                        .child(div().flex_1().child(err))
                        .child(
                            kit::icon_button("prov-err", IconName::X, "Dismiss").on_click(
                                cx.listener(move |this, _, _, cx| {
                                    this.store.update(cx, |s, cx| s.clear_action_error(&a, cx))
                                }),
                            ),
                        ),
                )
            })
            .child(list)
            .when(!list_only, |el| el.child(maintenance_el))
            .into_any_element()
    }

    /// Re-read the curated templates and their enabled state.
    pub(super) fn refresh_templates(&mut self) {
        self.templates = crate::profile_templates::list();
    }

    fn enable_template(&mut self, id: &str, cx: &mut Context<Self>) {
        let feedback = match crate::profile_templates::enable(id) {
            Ok(updated) => {
                let message = format!("{} is ready to use.", updated.name);
                if let Ok(list) = &mut self.templates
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
        self.template_feedback.insert(id.to_string(), feedback);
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

        let list: AnyElement = match &self.templates {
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
                    let open = self.template_details.contains(&t.id);
                    let feedback = self.template_feedback.get(&t.id).cloned();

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
                            .size(px(28.))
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
                            .gap(px(11.2))
                            .text_size(kit::rpx(11.2))
                            .text_color(p.muted)
                            .child(
                                div()
                                    .w(px(88.))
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
                            .gap(px(5.6))
                            .px(px(12.))
                            .py(px(10.4))
                            .rounded(px(8.))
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
                        .when(first, |el| el.rounded_t(px(12.)))
                        .when(last, |el| el.rounded_b(px(12.)))
                        .when(!first, |el| el.border_t_1().border_color(subtle_border))
                        .child(
                            h_flex()
                                .id(kit::keyed("tpl-head", key))
                                .relative()
                                .min_w_0()
                                .gap_3()
                                .pl(px(18.))
                                .pr(px(10.))
                                .py(px(12.))
                                .cursor_pointer()
                                .when(first, |el| el.rounded_t(px(12.)))
                                .when(last && !has_body, |el| el.rounded_b(px(12.)))
                                .hover(move |s| s.bg(hover))
                                // Enabled: the same leading green bar as a
                                // connected provider.
                                .when(t.enabled(), |el| {
                                    el.child(
                                        div()
                                            .absolute()
                                            .left(px(7.))
                                            .top(px(14.))
                                            .bottom(px(14.))
                                            .w(px(3.))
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
                                                .mt(px(3.2))
                                                .truncate()
                                                .text_size(kit::rpx(12.))
                                                .text_color(p.muted)
                                                .child(t.description.clone()),
                                        ),
                                )
                                .child(end)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    if !this.template_details.remove(&id) {
                                        this.template_details.insert(id.clone());
                                    }
                                    cx.notify();
                                })),
                        )
                        .when(has_body, |el| {
                            el.child(
                                v_flex()
                                    .min_w_0()
                                    .gap(px(7.2))
                                    .px(px(12.))
                                    .pb(px(12.))
                                    .children(feedback)
                                    .children(details),
                            )
                        })
                        .into_any_element()
                });
                v_flex()
                    .min_w_0()
                    .rounded(px(12.))
                    .bg(p.card)
                    .children(rows)
                    .into_any_element()
            }
        };

        let help_open = self.templates_help_open;
        let help = help_open.then(|| {
            v_flex()
                .px(px(14.4))
                .py(px(12.))
                .rounded(px(12.))
                .bg(subtle_surface)
                .child(
                    div()
                        .max_w(px(672.))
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
                this.templates_help_open = !this.templates_help_open;
                cx.notify();
            }),
            help,
            p,
        );

        v_flex().gap(px(12.8)).child(list).child(help)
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
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| store);
            let window = gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store.clone(), window, cx))
            })
            .unwrap();
            // The host starts with the panel off; a desktop without a
            // shortcut service is stood in for before it is turned on, so
            // that no real shortcut, tray icon or socket is created.
            let host = QuickHost::install(store.clone(), Some(window.clone()), cx);
            host.update(cx, |host, _| {
                host.set_hotkey_for_test(Hotkey::Unavailable("no GlobalShortcuts portal".into()))
            });
            store.update(cx, |s, _| s.prefs.quick.enabled = true);
            window
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings_tab = SettingsTab::General;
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
        rt.providers.push(ProviderAuth {
            provider: "test".into(),
            display_name: "Test provider".into(),
            ..Default::default()
        });
        let mut account = ProviderAccount::new();
        account.push_limit(UsageLimit::new("quiet", 7.));
        account.push_limit(UsageLimit::new("busy", 85.));
        rt.accounts
            .by_provider
            .insert("test".into(), AccountEntry::Ok(account));
        let (handle, app) = cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            let store = cx.new(|_| store);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.page = Page::Settings;
                app.settings_tab = SettingsTab::Providers;
                cx.notify();
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("account-meter-busy").is_some());
        assert!(vcx.debug_bounds("account-meter-quiet").is_none());
    }

    #[gpui_kit::test]
    fn developer_mode_is_a_general_setting(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let store = crate::store::automations::schedule_ui_fixture();
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| store);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        let store = cx.update(|cx| app.read(cx).store.clone());
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings_tab = SettingsTab::General;
                app.general_advanced_open = true;
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let switch = vcx
            .debug_bounds("sw-developer")
            .expect("Developer mode switch");
        vcx.simulate_click(switch.center(), gpui_kit::Modifiers::none());
        assert!(store.read_with(cx, |s, _| s.prefs.developer_mode));
    }

    /// Render Settings' General tab over `prefs`, click "Switch model with
    /// the mode" once and return what the preference became: a click turns a
    /// switch that is shown on off, and one shown off on.
    fn click_mode_switch(
        cx: &mut gpui_kit::TestAppContext,
        mode_switches_model: Option<bool>,
    ) -> Option<bool> {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        store.prefs.mode_switches_model = mode_switches_model;
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| store);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        let store = cx.update(|cx| app.read(cx).store.clone());
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings_tab = SettingsTab::General;
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let switch = vcx
            .debug_bounds("sw-mode-model")
            .expect("Switch model with the mode");
        vcx.simulate_click(switch.center(), gpui_kit::Modifiers::none());
        store.read_with(cx, |s, _| s.prefs.mode_switches_model)
    }

    #[gpui_kit::test]
    fn setting_is_on_by_default(cx: &mut gpui_kit::TestAppContext) {
        // Preferences without the key: shown on, so the click turns it off.
        assert_eq!(click_mode_switch(cx, None), Some(false));
    }

    #[gpui_kit::test]
    fn switch_turned_off(cx: &mut gpui_kit::TestAppContext) {
        // Shown off, so the click turns it on; the behaviour while it is off
        // is tested in the store (`switch_turned_off_keeps_the_model`).
        assert_eq!(click_mode_switch(cx, Some(false)), Some(true));
    }

    #[gpui_kit::test]
    fn plugin_update_shows_progress_then_the_outcome(cx: &mut gpui_kit::TestAppContext) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| store);
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        let store = cx.update(|cx| app.read(cx).store.clone());
        let render = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        };
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(Page::Settings, cx);
                app.settings_tab = SettingsTab::Providers;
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
        prefs(&mut store.prefs);
        let (handle, app, store) = cx.update(|cx| {
            let store = cx.new(|_| store);
            let (handle, app) = gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store.clone(), window, cx))
            })
            .unwrap();
            (handle, app, store)
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.apply_theme(window, cx);
                app.go(Page::Settings, cx);
                app.settings_tab = SettingsTab::Appearance;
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
            store.read_with(cx, |s, _| s.prefs.theme_dark.clone()),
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
            store.read_with(cx, |s, _| s.prefs.theme_light.clone()),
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
                store.read_with(cx, |s, _| s.prefs.theme_dark.clone()),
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
        let prefs = store.read_with(cx, |s, _| s.prefs.clone());
        assert_eq!(prefs.accent_choice(), Accent::Theme);
        assert!(bounds(cx, handle, "accent-theme").is_some());
        // Orange is a preset like any other: not selected until picked.
        assert_ne!(prefs.accent_choice(), Accent::Preset(Preset::ORANGE));
        click(cx, handle, "accent-orange");
        assert_eq!(
            store.read_with(cx, |s, _| s.prefs.accent_choice()),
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
        assert_eq!(store.read_with(cx, |s, _| s.prefs.accent.clone()), "");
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
