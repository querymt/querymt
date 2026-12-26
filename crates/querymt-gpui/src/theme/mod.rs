//! QueryMT design tokens (from `querymt-desktop/src/app.css`) applied to the
//! gpui-component theme, plus a `Palette` global for app-specific colors
//! (status tones, accent tints) that the component theme has no slot for.

mod accent;
mod catalogue;
mod fonts;

use gpui_kit::base::{Edges, ScrollbarThumbStyle};
use gpui_kit::component::{Theme, ThemeMode, ThemeRegistry};
use gpui_kit::{App, Global, Hsla, Rgba, px, rgb, rgba};

pub use accent::{Accent, Appearance, Preset};
pub use catalogue::{ThemeId, midpoint, syntax};
#[cfg(test)]
pub use fonts::resolve as resolve_typography;
pub use fonts::{
    DEFAULT_MONO_FAMILY, DEFAULT_MONO_SIZE, DEFAULT_UI_FAMILY, FontCatalog, FontPrefs, Installed,
    MONO_SIZE_RANGE, ThemeFonts, Typography, UI_SIZE_RANGE, clamp_size,
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Palette {
    /// The theme this palette belongs to: its syntax colours come with it.
    pub theme: ThemeId,
    pub dark: bool,
    pub bg: Hsla,
    pub surface: Hsla,
    /// What menus and pickers over the page are painted with. The same as
    /// `surface` in the app; the quick panel's own is neutral and, over its
    /// material, see-through (quick-panel / Overlays sit on the panel).
    pub popover: Hsla,
    pub card: Hsla,
    pub card_hover: Hsla,
    /// The highlighted row of a list or menu (the kit's `accent`). The theme's
    /// own selection colour; the built-ins' `card` (design D4).
    pub selected: Hsla,
    pub border: Hsla,
    pub border_strong: Hsla,
    pub text: Hsla,
    pub muted: Hsla,
    pub dim: Hsla,
    pub accent: Hsla,
    pub accent_hover: Hsla,
    pub accent_dim: Hsla,
    pub on_accent: Hsla,
    pub success: Hsla,
    pub running: Hsla,
    pub danger: Hsla,
    pub warn: Hsla,
    pub status_muted: Hsla,
    pub chip: Hsla,
}

impl Global for Palette {}

fn hex(v: u32) -> Hsla {
    rgb(v).into()
}
fn hexa(v: u32) -> Hsla {
    rgba(v).into()
}

impl Palette {
    /// QueryMT Dark or Light. Their fixed desktop greys and white overlays
    /// belong to these two; other themes take their own colours instead.
    pub fn builtin(&self) -> bool {
        self.theme == ThemeId::of_builtin(self.dark)
    }

    /// A translucent fill that paints exactly `target` over `under` and, over
    /// any other fill, still shows the same step in the theme's own hue (a
    /// neutral white overlay would grey a tinted theme).
    pub fn lift(under: Hsla, target: Hsla) -> Hsla {
        let (u, t) = (Rgba::from(under), Rgba::from(target));
        let c = |u: f32, t: f32| (2. * t - u).clamp(0., 1.);
        Rgba {
            r: c(u.r, t.r),
            g: c(u.g, t.g),
            b: c(u.b, t.b),
            a: 0.5,
        }
        .into()
    }

    /// Overlays (menus, pickers) cast a shadow. Not over the quick panel's
    /// material: the overlay is part of the panel's surface there, and a
    /// shadow on a see-through card would show as a dark smear (design D17).
    pub fn overlay_shadow(&self) -> bool {
        self.popover.a >= 1.
    }

    pub fn light() -> Self {
        Self {
            theme: ThemeId::QMT_LIGHT,
            dark: false,
            bg: hex(0xf6f5f4),
            surface: hex(0xffffff),
            popover: hex(0xffffff),
            card: hex(0xf1efed),
            card_hover: hex(0xebe9e6),
            selected: hex(0xf1efed),
            border: hex(0xdeddda),
            border_strong: hex(0xc0bfbc),
            text: hex(0x241f31),
            muted: hex(0x5e5c64),
            dim: hex(0x77767b),
            accent: hex(0xf97316),
            accent_hover: hex(0xea580c),
            accent_dim: hexa(0xf973161f),
            on_accent: hex(0xffffff),
            success: hex(0x1a7f47),
            running: hex(0x9a6700),
            danger: hex(0xc01c28),
            warn: hex(0xa45d00),
            status_muted: hex(0x5e5c64),
            chip: hexa(0x5e5c6414),
        }
    }

    pub fn dark() -> Self {
        Self {
            theme: ThemeId::QMT_DARK,
            dark: true,
            bg: hex(0x1b1b1b),
            surface: hex(0x202020),
            popover: hex(0x202020),
            card: hex(0x292929),
            card_hover: hex(0x303030),
            selected: hex(0x292929),
            border: hex(0x383838),
            border_strong: hex(0x505050),
            text: hex(0xf5f5f5),
            muted: hex(0xc4c4c4),
            dim: hex(0x999999),
            accent: hex(0xfb923c),
            accent_hover: hex(0xfdba74),
            accent_dim: hexa(0xfb923c29),
            on_accent: hex(0x1b1b1b),
            success: hex(0x86efac),
            running: hex(0xffd27a),
            danger: hex(0xfca5a5),
            warn: hex(0xfdba74),
            status_muted: hex(0xb8b8b8),
            chip: hexa(0xffffff12),
        }
    }
}

pub fn palette(cx: &App) -> &Palette {
    cx.global::<Palette>()
}

/// The type the theme `id` shows when the user has chosen nothing: its own
/// settings over the app defaults. What "Theme default" means in settings.
pub fn theme_typography(id: ThemeId, cx: &mut App) -> Typography {
    fonts::resolve_installed(&FontPrefs::default(), &id.fonts(), false, cx)
}

/// The type in force: the kit theme's fonts, as [`apply_with`] set them.
pub fn typography(cx: &App) -> Typography {
    let t = Theme::global(cx);
    Typography {
        ui_family: t.font_family.clone(),
        ui_size: f32::from(t.font_size),
        mono_family: t.mono_font_family.clone(),
        mono_size: f32::from(t.mono_font_size),
    }
}

/// [`apply_with`] with no user font choices: the theme's own type over the
/// app defaults. The app itself always has choices to pass (the tests and the
/// film scenes do not).
#[cfg(test)]
pub fn apply(appearance: Appearance, cx: &mut App) {
    apply_with(appearance, &FontPrefs::default(), cx);
}

/// Show `appearance`: set the palette, install the theme's kit config, then
/// write the app's own tokens over it (design D7). Each of the four type
/// fields is the user's setting in `fonts`, else the theme's, else the app
/// default; families that are not installed are skipped (see [`fonts`]).
pub fn apply_with(appearance: Appearance, fonts: &FontPrefs, cx: &mut App) {
    apply_resolved(appearance, fonts, &appearance.theme.fonts(), cx);
}

/// [`apply_with`] with the theme's type given (tests name fonts no bundled
/// theme file sets).
fn apply_resolved(
    appearance: Appearance,
    fonts: &FontPrefs,
    theme_fonts: &ThemeFonts,
    cx: &mut App,
) {
    let id = appearance.theme;
    let typography = fonts::resolve_installed(fonts, theme_fonts, true, cx);
    let dark = appearance.dark();
    let p = appearance.palette();
    cx.set_global(p);
    // The first call creates the kit theme; later ones only switch its mode.
    Theme::change(
        if dark {
            ThemeMode::Dark
        } else {
            ThemeMode::Light
        },
        None,
        cx,
    );
    let config = id.config().unwrap_or_else(|| {
        let registry = ThemeRegistry::global(cx);
        if dark {
            registry.default_dark_theme().clone()
        } else {
            registry.default_light_theme().clone()
        }
    });
    // Its own update: a mode change with the same config pointer makes the
    // kit reload the config over whatever the same closure wrote after it.
    Theme::update(cx, |t| t.apply_config(&config));
    let syntax = id.syntax();
    // The kit's corners grow with the interface size, like everything else.
    let scale = typography.ui_size / fonts::DEFAULT_UI_SIZE;
    Theme::update(cx, |t| {
        t.font_family = typography.ui_family.clone();
        t.font_size = px(typography.ui_size);
        t.mono_font_family = typography.mono_family.clone();
        t.mono_font_size = px(typography.mono_size);
        t.radius = px(8. * scale);
        t.radius_lg = px(12. * scale);
        // Its width and margins are fixed pixels in the kit.
        let notification = gpui_kit::component::notification::NotificationSettings::default();
        let margins = notification.margins;
        t.notification.width = notification.width * scale;
        t.notification.margins = Edges {
            top: margins.top * scale,
            right: margins.right * scale,
            bottom: margins.bottom * scale,
            left: margins.left * scale,
        };
        t.window_radius = if cfg!(target_os = "linux") {
            px(12.)
        } else {
            px(0.)
        };

        t.background = p.bg;
        t.foreground = p.text;
        t.border = p.border;
        t.input = p.border;
        t.ring = p.accent;
        t.caret = p.accent;
        t.selection = p.accent_dim;
        t.muted = p.card;
        t.muted_foreground = p.muted;
        t.link = p.accent;
        t.link_hover = p.accent_hover;

        t.primary = p.accent;
        t.primary_hover = p.accent_hover;
        t.primary_active = p.accent_hover;
        t.primary_foreground = p.on_accent;
        t.button_primary = p.accent;
        t.button_primary_hover = p.accent_hover;
        t.button_primary_active = p.accent_hover;
        t.button_primary_foreground = p.on_accent;

        t.secondary = p.card;
        t.secondary_hover = p.card_hover;
        t.secondary_active = p.card_hover;
        t.secondary_foreground = p.text;
        t.button = p.surface;
        t.button_hover = p.card;
        t.button_active = p.card_hover;
        t.button_foreground = p.text;

        t.accent = p.selected;
        t.accent_foreground = p.text;
        t.popover = p.popover;
        t.popover_foreground = p.text;
        t.list_hover = p.card;
        t.list_active = p.accent_dim;
        t.list_active_border = p.accent;

        t.sidebar = p.surface;
        t.sidebar_foreground = p.text;
        t.sidebar_border = p.border;
        t.sidebar_accent = p.selected;
        t.sidebar_accent_foreground = p.text;
        t.sidebar_primary = p.accent;
        t.sidebar_primary_foreground = p.on_accent;

        // The stock off-switch track (#404040) barely shows on a dark card.
        // The built-in themes take the desktop's greys; others their own
        // strong border.
        t.switch = if p.theme != ThemeId::of_builtin(p.dark) {
            p.border_strong
        } else if p.dark {
            hex(0x5c5c5c)
        } else {
            hex(0xc8c6c3)
        };
        t.switch_thumb = if p.dark { p.text } else { hex(0xffffff) };

        t.title_bar = p.bg;
        t.title_bar_border = p.bg;
        t.window_border = p.border;

        t.danger = p.danger;
        t.success = p.success;
        t.warning = p.warn;
        t.highlight_theme = syntax;
    });
    crate::highlight::install(cx);
    scale_scrollbars(scale, cx);
}

/// The kit's scrollbars, whose sizes are fixed pixels, at `scale`. They read
/// the base theme, which every `Theme::update` writes anew.
fn scale_scrollbars(scale: f32, cx: &mut App) {
    if gpui_kit::is_mobile() {
        return;
    }
    let bars = gpui_kit::base::Theme::global(cx).scrollbar.clone();
    let wide = |s: ScrollbarThumbStyle| s.width(px(8. * scale)).inset(px(4. * scale));
    let styles = (bars.styles().clone())
        .track(|s| s.width(px(16. * scale)))
        .thumb(|s| {
            s.width(px(6. * scale))
                .inset(px(4. * scale))
                .min_length(px(48. * scale))
        })
        .thumb_hover(wide)
        .thumb_active(wide);
    gpui_kit::base::Theme::global_mut(cx).scrollbar = bars.with_styles(styles);
}

#[cfg(test)]
mod tests;
