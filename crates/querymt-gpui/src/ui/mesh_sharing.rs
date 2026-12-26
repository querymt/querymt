//! Peer sharing on the Mesh page: every peer row says what this machine
//! shares with the peer and what the peer shares back; the row opens (like a
//! provider in Settings) into the editor for this machine's side: No access,
//! Custom (sessions, files, providers and models) or Full, plus token limits
//! per provider and model. The peer's side is read-only.
//!
//! Grant edits are a draft saved with the revision they started from; a
//! change made elsewhere meanwhile is shown, never overwritten. Limits,
//! resets and "Stop sharing" write at once, against the latest revision.

use std::collections::{HashMap, HashSet};

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::{Icon, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::ButtonExt as _;
use super::mesh::short_peer;
use super::{QmtApp, kit};
use crate::store::mesh_access::{
    self as access, AccessError, GrantDraft, Incoming, ModelSelection, Outgoing, PeerAccess,
    PeerGrant, PeerQuota, PeerSharing, QuotaLimit, QuotaScope, QuotaWindow, ShareableProvider,
    TokenUnit, Write,
};
use crate::theme::{Palette, palette};
use crate::util::now_ms;

mod machines;
mod models_modal;
mod providers;
mod quota;
mod state;
#[cfg(test)]
mod tests;

use machines::{full_warning, incoming_view};
#[cfg(test)]
use state::Hold;
pub(super) use state::SharingPage;
use state::{Op, PeerView, QuotaEdit};

fn mode_of(grant: &PeerGrant) -> &'static str {
    match grant {
        PeerGrant::None => "none",
        PeerGrant::Full => "full",
        PeerGrant::Custom { .. } => "custom",
    }
}

fn shared<'a>(grant: &'a PeerGrant, provider: &str) -> Option<&'a ModelSelection> {
    match grant {
        PeerGrant::Custom { providers, .. } => providers
            .iter()
            .find(|p| p.provider_id == provider)
            .map(|p| &p.models),
        _ => None,
    }
}

/// Where a limit is managed: in its provider's block when that block can
/// draw it (the provider is shared and offered here, and so is the model),
/// else under Saved limits. Each limit is in exactly one of the two.
fn in_provider_row(catalog: &[ShareableProvider], grant: &PeerGrant, scope: &QuotaScope) -> bool {
    let Some(selection) = shared(grant, &scope.provider_id) else {
        return false;
    };
    let Some(provider) = catalog.iter().find(|c| c.provider_id == scope.provider_id) else {
        return false;
    };
    match &scope.model_id {
        None => true,
        Some(model) => {
            provider.models.iter().any(|m| &m.model_id == model)
                && match selection {
                    ModelSelection::All => true,
                    ModelSelection::Selected { model_ids } => model_ids.contains(model),
                }
        }
    }
}

/// Width of the scope column (provider, or one of its models) of a
/// provider's limit lines, so every usage bar starts at the same x.
const SCOPE_W: f32 = 200.;
/// Height of the machine dialog (capped to the window).
const MODAL_H: f32 = 720.;
/// Width of the machine dialog.
const MODAL_W: f32 = 760.;

/// One chip per thing the saved grant lets the peer use here; the shell (and
/// Full access, which includes it) in the warning tone.
fn access_chips(grant: &PeerGrant, p: &Palette) -> Vec<Div> {
    match grant {
        PeerGrant::None => Vec::new(),
        PeerGrant::Full => vec![kit::icon_tone_chip(
            IconName::SquareTerminal,
            "Full access",
            p.warn,
        )],
        PeerGrant::Custom {
            sessions,
            filesystem,
            shell,
            providers,
        } => {
            let mut chips = Vec::new();
            if !providers.is_empty() {
                chips.push(kit::icon_chip(IconName::Boxes, "Models", p));
            }
            if *sessions {
                chips.push(kit::icon_chip(IconName::MessagesSquare, "Sessions", p));
            }
            if *filesystem {
                chips.push(kit::icon_chip(IconName::Folder, "Files", p));
            }
            if *shell {
                chips.push(kit::icon_tone_chip(
                    IconName::SquareTerminal,
                    "Shell",
                    p.warn,
                ));
            }
            chips
        }
    }
}

/// A limit's usage on one line (no full date: that is in its tooltip, with
/// the rest of the detail).
fn usage_text(key: &SharedString, q: &PeerQuota, p: &Palette) -> Stateful<Div> {
    let full = access::usage_line(q, now_ms());
    subtle_text(p)
        .id(kit::keyed("limit-usage", key.clone()))
        .min_w_0()
        .truncate()
        .child(access::short_usage_line(q, now_ms()))
        .tooltip(move |window, cx| kit::wrap_tip(full.clone()).build(window, cx))
}

/// One setting of the machine dialog: its name on the left, its control on
/// the right.
fn setting_row(label: &'static str, control: impl IntoElement, p: &Palette) -> Div {
    titled_row(label, None, control, p)
}

/// [`setting_row`] with what the chosen value means after the name, dim, on
/// the same line; the machine named in it (`said.1`) in the accent.
fn titled_row(
    label: &'static str,
    said: Option<(String, &str)>,
    control: impl IntoElement,
    p: &Palette,
) -> Div {
    let said = said.map(|(text, name)| {
        let accent = gpui_kit::HighlightStyle {
            color: Some(p.accent),
            ..Default::default()
        };
        let runs: Vec<_> = if name.is_empty() {
            Vec::new()
        } else {
            text.match_indices(name)
                .map(|(at, m)| (at..at + m.len(), accent))
                .collect()
        };
        gpui_kit::StyledText::new(text).with_highlights(runs)
    });
    h_flex()
        .gap_3()
        .min_h(kit::rpx(32.))
        .child(
            h_flex()
                .flex_1()
                .min_w_0()
                .gap_2()
                .child(div().flex_none().text_sm().text_color(p.text).child(label))
                .children(said.map(|said| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_xs()
                        .text_color(p.dim)
                        .child(said)
                })),
        )
        .child(control)
}

/// What an access mode (`none`, `custom`, `full`) means: for the peer `name`
/// on `host` (`outgoing`), or for this machine on the peer.
fn access_said(mode: &str, name: &str, host: &str, outgoing: bool) -> String {
    match (mode, outgoing) {
        ("none", true) => format!("{name} can see this machine in the mesh, nothing more."),
        ("none", false) => format!("You can see {name} in the mesh, nothing more."),
        ("custom", true) => "Only the tools and models you choose below.".to_string(),
        ("custom", false) => format!("Only the tools and models {name} chose."),
        (_, true) => format!("Everything on {host}, the unsandboxed shell included."),
        (_, false) => format!("Everything on {name}, the unsandboxed shell included."),
    }
}

/// What a tools level lets `name` do: of the peer here (`outgoing`), or of
/// this machine on the peer.
fn tools_said(level: u8, name: &str, outgoing: bool) -> String {
    if outgoing {
        match level {
            0 => format!("{name} can only use the models you share below."),
            1 => format!("{name} can list, open, start and prompt sessions here."),
            2 => format!("{name} can run sessions and change files inside their workspace."),
            _ => format!(
                "{name} can run sessions, change workspace files, and use the unsandboxed shell."
            ),
        }
    } else {
        match level {
            0 => format!("You can only use the models {name} shares below."),
            1 => format!("You can list, open, start and prompt sessions on {name}."),
            2 => format!("You can run sessions and change files inside your workspace on {name}."),
            _ => format!(
                "You can run sessions, change workspace files, and use the unsandboxed shell on {name}."
            ),
        }
    }
}

/// How much of a limit is used: `used / limit` and a thin bar, the bar in
/// the warning tone once nothing is left. `no limit` without one.
fn usage_meter(quota: Option<&PeerQuota>, p: &Palette) -> Div {
    let Some((q, limit_tokens)) = quota.and_then(|q| match q.limit {
        QuotaLimit::Finite { limit_tokens, .. } => Some((q, limit_tokens)),
        QuotaLimit::Unlimited => None,
    }) else {
        return h_flex().text_xs().text_color(p.dim).child("no limit");
    };
    let used = q.usage.used();
    let share = if limit_tokens == 0 {
        1.
    } else {
        (used as f32 / limit_tokens as f32).clamp(0., 1.)
    };
    let tone = if q.exhausted() { p.warn } else { p.accent };
    h_flex()
        .gap_2()
        .child(div().text_xs().text_color(p.muted).child(format!(
            "{} / {}",
            access::short_tokens(used),
            q.limit.label()
        )))
        .child(
            div()
                .w(kit::rpx(64.))
                .h(kit::rpx(3.))
                .rounded_full()
                .bg(p.chip)
                .child(
                    div()
                        .h_full()
                        .w(kit::rpx(64. * share))
                        .rounded_full()
                        .bg(tone),
                ),
        )
}

fn subtle_text(p: &Palette) -> Div {
    div().text_xs().text_color(p.muted)
}
