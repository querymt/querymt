//! The Usage data block, in setup (its own page) and in Settings > General:
//! one switch with an (i) for what it shares, and, when a local agent still runs under the
//! other setting, a button to restart it.
//!
//! The wording says what is sent, no more and no less: the update counter
//! keeps a few coarse fields, while the diagnostics are not anonymised (they
//! can carry file paths and agent commands).

use gpui_kit::assets::IconName;
use gpui_kit::component::{Disableable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::QmtApp;
use super::kit;
use super::settings::{settings_card, simple_row};
use crate::theme::Palette;

/// The details behind the (i): what is sent where, one short line each.
const SHARED: [(&str, &str); 3] = [
    (
        "Update checks",
        "query.mt counts them by channel, app version, platform and country. No IP address.",
    ),
    (
        "Diagnostics",
        "Traces, metrics and logs from this app and its local agents go to otel.query.mt. Not \
         anonymised: they can include file paths, commands and error messages. Turning this on \
         reaches this app's own diagnostics at the next start.",
    ),
    ("Not covered", "Remote agents follow their own settings."),
];

impl QmtApp {
    /// The switch and what it shares. `in_setup`: on the setup page, where
    /// the choice is only recorded when the user moves on (until then nothing
    /// is shared); in Settings it applies at once.
    pub(super) fn usage_data_controls(
        &self,
        in_setup: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let store = self.store.read(cx);
        let locked = store.telemetry_locked();
        let undecided = store.prefs().telemetry.is_none();
        let on = if locked {
            false
        } else if in_setup && undecided {
            !self.setup.usage_data_off
        } else {
            store.telemetry_enabled()
        };
        let restart_pending = store.telemetry_restart_pending();

        let switch = kit::switch("sw-usage-data")
            .checked(on)
            .disabled(locked)
            .on_click(cx.listener(move |this, v: &bool, _, cx| {
                this.set_usage_data(*v, in_setup, cx);
            }));
        let desc = if locked {
            "QMT_NO_TELEMETRY is set, so nothing is shared."
        } else {
            "Update counts and diagnostics. On by default."
        };
        // Details are one click away; the setup page has the room and shows
        // them, since the choice is made there.
        let details_open = in_setup || self.settings.usage_data_info_open;
        let info = div()
            .id("usage-data-info")
            .debug_selector(|| "usage-data-info".into())
            .flex_none()
            .p(kit::rpx(3.))
            .rounded(kit::rpx(6.))
            .cursor_pointer()
            .when(!in_setup, |el| {
                el.on_click(cx.listener(|this, _, _, cx| {
                    this.settings.usage_data_info_open = !this.settings.usage_data_info_open;
                    cx.notify();
                }))
            })
            .child(kit::icon(
                IconName::Info,
                15.,
                if details_open { p.accent } else { p.dim },
            ));
        let control = h_flex().gap_3().items_center().child(info).child(switch);
        let mut card = settings_card(p).child(
            div()
                .debug_selector(|| "usage-data-switch".into())
                .child(simple_row("Share usage data", desc, control, true, p)),
        );
        if restart_pending && !in_setup {
            card = card.child(self.usage_data_restart_row(p, cx));
        }
        let mut block = v_flex().gap_3().child(card);
        if details_open {
            block = block.child(
                v_flex()
                    .debug_selector(|| "usage-data-details".into())
                    .gap_2()
                    .px_1()
                    .children(SHARED.map(|(title, text)| {
                        v_flex()
                            .gap(kit::rpx(2.))
                            .child(
                                div()
                                    .text_size(kit::rpx(12.5))
                                    .font_semibold()
                                    .text_color(p.text)
                                    .child(title),
                            )
                            .child(
                                div()
                                    .text_size(kit::rpx(12.))
                                    .text_color(p.muted)
                                    .child(text),
                            )
                    })),
            );
        }
        block
    }

    /// Local agents started under the other setting keep it until restarted.
    fn usage_data_restart_row(&self, p: &Palette, cx: &mut Context<Self>) -> Div {
        let action: AnyElement = {
            #[cfg(not(target_family = "wasm"))]
            {
                kit::accent_btn("usage-data-restart", true, true, p)
                    .debug_selector(|| "usage-data-restart".into())
                    .child("Restart local agents")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.restart_local_agents(cx))
                    }))
                    .into_any_element()
            }
            #[cfg(target_family = "wasm")]
            {
                let _ = cx;
                div().into_any_element()
            }
        };
        div()
            .debug_selector(|| "usage-data-restart-row".into())
            .child(simple_row(
                "Local agents use the previous setting",
                "Restarting interrupts running turns.",
                action,
                false,
                p,
            ))
    }

    /// The switch was flipped. In setup the choice is held until the user
    /// moves on, unless it was made already (back on the page later).
    pub(super) fn set_usage_data(&mut self, on: bool, in_setup: bool, cx: &mut Context<Self>) {
        self.setup.usage_data_off = !on;
        let commit = !in_setup || !self.store.read(cx).telemetry_undecided();
        if commit {
            self.store.update(cx, |s, cx| s.set_telemetry(on, cx));
        }
        cx.notify();
    }

    /// Record the choice shown on the setup page, when it was not made yet.
    /// Called when the user leaves the page forward or leaves setup.
    pub(super) fn commit_usage_choice(&mut self, cx: &mut Context<Self>) {
        if self.store.read(cx).telemetry_undecided() {
            let on = !self.setup.usage_data_off;
            self.store.update(cx, |s, cx| s.set_telemetry(on, cx));
        }
    }
}
