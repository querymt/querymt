//! Mesh page: status summary, remote nodes, invites (create / copy / revoke).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::switch::Switch;
use gpui_kit::component::{Disableable as _, Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{Page, QmtApp, kit};
use crate::theme::{Palette, palette};
use crate::util::now_ms;

pub const INVITE_TTLS: [(&str, &str); 3] =
    [("1h", "1 hour"), ("24h", "24 hours"), ("168h", "7 days")];

pub use crate::util::short_peer;

/// A mesh switch of the bundled agent waiting for the user to confirm the
/// restart, because sessions of that agent are open (native only).
#[cfg(not(target_family = "wasm"))]
pub(super) struct MeshConfirm {
    pub agent: String,
    /// Mesh is on after the restart.
    pub on: bool,
    /// Open sessions that lose their live connection.
    pub sessions: usize,
}

fn epoch_ms(t: f64) -> f64 {
    if t > 1e12 { t } else { t * 1000. }
}

fn expires_label(t: f64) -> String {
    if t <= 0. {
        return "no expiry".into();
    }
    let secs = (epoch_ms(t) - now_ms()) / 1000.;
    if secs <= 0. {
        return "expired".into();
    }
    let secs = secs as u64;
    match secs {
        0..3600 => format!("expires in {}m", secs / 60),
        3600..172800 => format!("expires in {}h", secs / 3600),
        _ => format!("expires in {}d", secs / 86400),
    }
}

pub fn panel(p: &Palette) -> Div {
    v_flex()
        .rounded(px(14.))
        .bg(p.surface)
        .border_1()
        .border_color(p.border)
}

impl QmtApp {
    pub(super) fn render_mesh(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let p = *palette(cx);
        let store = self.store.read(cx);
        let agent = store.primary_agent();
        let agent_name = agent
            .as_deref()
            .and_then(|a| store.config(a))
            .map(|c| c.name.clone());
        let rt = agent.as_deref().and_then(|a| store.runtime(a));
        let refreshing = agent
            .as_deref()
            .is_some_and(|a| store.is_pending(a, "extras"));
        let mesh_feature = rt
            .and_then(|r| r.capabilities.as_ref())
            .and_then(|c| c.pointer("/features/mesh"))
            .and_then(|v| v.as_bool())
            .unwrap_or(false);
        let mesh = rt.and_then(|r| r.mesh.clone());
        let nodes = rt.map(|r| r.mesh_nodes.clone()).unwrap_or_default();
        let invites = rt.map(|r| r.mesh_invites.clone()).unwrap_or_default();
        let last_invite = rt.and_then(|r| r.last_invite.clone());
        let error = rt.and_then(|r| r.action_error.clone());
        let creating = agent
            .as_deref()
            .is_some_and(|a| store.is_pending(a, "invite"));
        let revoking: Vec<String> = invites
            .iter()
            .filter(|i| {
                agent
                    .as_deref()
                    .is_some_and(|a| store.is_pending(a, &format!("revoke:{}", i.id)))
            })
            .map(|i| i.id.clone())
            .collect();

        // The bundled agent's mesh argument: whether it may be switched here,
        // and whether its command line is the user's own (native only).
        #[cfg(not(target_family = "wasm"))]
        let (mesh_switch, mesh_custom) = (
            agent.as_deref().and_then(|a| store.mesh_switch_state(a)),
            agent
                .as_deref()
                .is_some_and(|a| store.mesh_switch_is_custom(a)),
        );
        #[cfg(target_family = "wasm")]
        let (mesh_switch, mesh_custom): (Option<bool>, bool) = (None, false);

        let show_remote = store.prefs.show_remote_sessions;
        let remote_peers = store.prefs.remote_session_peers.clone();
        let sharing = agent
            .as_deref()
            .is_some_and(|a| store.mesh_access_supported(a));
        let header = kit::page_header(
            "Mesh",
            agent_name.map(|name| kit::chip(format!("via {name}"), &p).into_any_element()),
            Some("Manage remote nodes and invites."),
            agent
                .clone()
                .filter(|_| mesh_feature && mesh_switch == Some(true))
                .and_then(|a| self.mesh_switch_button(a, false, &p, cx))
                .into_iter()
                .chain(agent.clone().map(|a| {
                    kit::loading_icon_button(
                        "mesh-refresh",
                        IconName::RefreshCw,
                        "Refresh mesh",
                        refreshing,
                        24.,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.store.update(cx, |s, cx| s.refresh_extras(&a, cx))
                    }))
                    .into_any_element()
                }))
                .collect(),
            &p,
        );

        let page = |body: Vec<AnyElement>| {
            kit::page(std::iter::once(header.into_any_element()).chain(body))
        };

        // A switch of the bundled agent takes the page over while its agent
        // restarts: it is not connected, so there is nothing else to show.
        if let Some(notice) = self.mesh_switch_notice(&p, cx) {
            return page(vec![notice]);
        }

        let Some(agent) = agent else {
            let empty = kit::card(&p)
                .p_6()
                .items_center()
                .gap_2()
                .child(kit::icon_tile(IconName::Network, false, &p))
                .child(div().font_semibold().child("No agent connected"))
                .child(
                    div()
                        .text_sm()
                        .text_color(p.muted)
                        .child("Mesh status comes from a connected agent."),
                )
                .child(
                    kit::button("mesh-agents")
                        .primary()
                        .label("Open Agents")
                        .on_click(cx.listener(|this, _, _, cx| this.go(Page::Agents, cx))),
                );
            return page(vec![empty.into_any_element()]);
        };
        if !mesh_feature {
            // The bundled agent can be restarted with `--mesh` from here; any
            // other agent runs the way its own command line says.
            let enable = (mesh_switch == Some(false))
                .then(|| self.mesh_switch_button(agent.clone(), true, &p, cx))
                .flatten();
            let desc = if enable.is_some() {
                "Turn mesh on to share sessions across machines. The agent restarts."
            } else if mesh_custom {
                "Mesh is set in this agent's command line. Change it on the Agents page."
            } else {
                "Start qmtcode with mesh support to share sessions across machines."
            };
            let empty = kit::card(&p)
                .p_6()
                .items_center()
                .gap_2()
                .child(kit::icon_tile(IconName::Network, false, &p))
                .child(
                    div()
                        .font_semibold()
                        .child("Mesh is not enabled on this agent"),
                )
                .child(div().text_sm().text_color(p.muted).child(desc))
                .children(enable);
            return page(vec![empty.into_any_element()]);
        }

        // ---- summary
        let enabled = mesh.as_ref().is_some_and(|m| m.enabled);
        let active_sessions: u64 = nodes.iter().map(|n| n.active_sessions).sum();
        let active_invites = invites.iter().filter(|i| i.status == "active").count();
        // Tiles on the card colour, set apart by gaps rather than borders.
        let cell = |label: &'static str, value: String, color: Hsla, mono: bool, _last: bool| {
            v_flex()
                .flex_1()
                .px_4()
                .py_3()
                .gap_0p5()
                .rounded(px(12.))
                .bg(p.card)
                .child(div().text_xs().text_color(p.muted).child(label))
                .child(
                    div()
                        .text_lg()
                        .font_semibold()
                        .text_color(color)
                        .when(mono, |el| el.font_family(kit::mono_family(cx)))
                        .child(value),
                )
        };
        let peer_id = mesh
            .as_ref()
            .and_then(|m| m.peer_id.clone())
            .unwrap_or_default();
        let relays = mesh.as_ref().map(|m| m.relays.clone()).unwrap_or_default();
        let meta = |label: &'static str, value: String| {
            h_flex()
                .gap_1p5()
                .child(div().font_semibold().text_color(p.muted).child(label))
                .child(div().font_family(kit::mono_family(cx)).child(value))
        };
        let summary = v_flex()
            .gap_2()
            .child(
                h_flex()
                    .gap_2()
                    .child(cell(
                        "Status",
                        if enabled {
                            "Enabled".into()
                        } else {
                            "Disabled".into()
                        },
                        if enabled { p.success } else { p.status_muted },
                        true,
                        false,
                    ))
                    .child(cell("Nodes", nodes.len().to_string(), p.text, false, false))
                    .child(cell(
                        "Active sessions",
                        active_sessions.to_string(),
                        p.text,
                        false,
                        false,
                    ))
                    .child(cell(
                        "Active invites",
                        active_invites.to_string(),
                        p.text,
                        false,
                        true,
                    )),
            )
            .child(
                h_flex()
                    .flex_wrap()
                    .gap_x_4()
                    .gap_y_1()
                    .px_4()
                    .py_2()
                    .rounded(px(12.))
                    .bg(p.card)
                    .text_xs()
                    .text_color(p.muted)
                    .child(
                        h_flex()
                            .gap_1()
                            .child(meta("Peer", short_peer(&peer_id)))
                            .when(!peer_id.is_empty(), |el| {
                                el.child(kit::copy_button(
                                    "copy-peer",
                                    peer_id.clone(),
                                    "Copy peer ID",
                                ))
                            }),
                    )
                    .when_some(mesh.as_ref().and_then(|m| m.hostname.clone()), |el, h| {
                        el.child(meta("Host", h))
                    })
                    .child(meta(
                        "Transport",
                        mesh.as_ref()
                            .and_then(|m| m.transport.clone())
                            .unwrap_or("—".into()),
                    ))
                    .child(meta(
                        "Known peers",
                        mesh.as_ref().map_or(0, |m| m.peers).to_string(),
                    ))
                    .children(relays.into_iter().take(2).map(|(url, ok)| {
                        let host = url
                            .trim_start_matches("https://")
                            .trim_end_matches(['/', '.'])
                            .to_string();
                        h_flex()
                            .gap_1p5()
                            .child(kit::dot(if ok { p.success } else { p.warn }).size(px(6.)))
                            .child(div().font_semibold().text_color(p.muted).child("Relay"))
                            .child(div().font_family(kit::mono_family(cx)).child(host))
                    })),
            );

        // ---- nodes
        // Listing remote sessions: on here, then per peer below.
        let remote_card = kit::card(&p).child(
            kit::card_row(true, &p)
                .child(kit::icon_tile(IconName::MessagesSquare, show_remote, &p))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .text_size(kit::rpx(13.4))
                                .font_semibold()
                                .child("Show remote sessions"),
                        )
                        .child(
                            div()
                                .mt(px(3.2))
                                .text_xs()
                                .text_color(p.muted)
                                .child(if show_remote {
                                    "Sessions of the peers you include below appear in Sessions."
                                } else {
                                    "List sessions owned by other machines in this mesh alongside local ones."
                                }),
                        ),
                )
                .child(
                    kit::switch("mesh-show-remote")
                        .checked(show_remote)
                        .on_click(cx.listener(|this, v: &bool, _, cx| {
                            let v = *v;
                            this.store
                                .update(cx, |s, cx| s.set_show_remote_sessions(v, cx));
                        })),
                ),
        );

        let nodes_list = if sharing {
            self.render_sharing_nodes(&agent, window, cx)
                .into_any_element()
        } else if nodes.is_empty() {
            kit::card(&p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("No remote nodes yet. Invite a peer to join this mesh.")
                .into_any_element()
        } else {
            kit::card(&p)
                .children(nodes.into_iter().enumerate().map(|(ix, n)| {
                    let (_, hover) = kit::subtle(&p);
                    let included = remote_peers.contains(&n.id);
                    let name = if n.label.is_empty() {
                        short_peer(&n.id)
                    } else {
                        n.label.clone()
                    };
                    let node_id = n.id.clone();
                    let include = h_flex().flex_none().gap_2().child(
                        Switch::new(kit::keyed("node-include", n.id.clone()))
                            .when(show_remote, |s| s.cursor_pointer())
                            .checked(included)
                            .small()
                            .label("Include")
                            .disabled(!show_remote)
                            .tooltip(if show_remote {
                                format!("Show sessions of {name} in Sessions")
                            } else {
                                "Turn on Show remote sessions first".to_string()
                            })
                            .on_click(cx.listener(move |this, v: &bool, _, cx| {
                                let v = *v;
                                this.store
                                    .update(cx, |s, cx| s.set_remote_session_peer(&node_id, v, cx));
                            })),
                    );
                    kit::card_row(ix == 0, &p)
                        .id(kit::keyed("node", n.id.clone()))
                        .hover(move |s| s.bg(hover))
                        .child(kit::identicon(&n.id, 22.))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(div().text_sm().font_semibold().child(
                                            if n.label.is_empty() {
                                                short_peer(&n.id)
                                            } else {
                                                n.label.clone()
                                            },
                                        ))
                                        .child(if n.active_sessions > 0 {
                                            kit::tone_chip(
                                                format!("{} active", n.active_sessions),
                                                p.success,
                                            )
                                        } else {
                                            kit::chip("idle", &p)
                                        })
                                        .children(
                                            n.capabilities.iter().map(|c| kit::chip(c.clone(), &p)),
                                        ),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .text_xs()
                                        .text_color(p.muted)
                                        .child(
                                            div()
                                                .font_family(kit::mono_family(cx))
                                                .child(short_peer(&n.id)),
                                        )
                                        .child(kit::copy_button(
                                            kit::keyed("copy-node", n.id.clone()),
                                            n.id.clone(),
                                            "Copy peer ID",
                                        ))
                                        .when(
                                            !n.transport.is_empty() && n.transport != "unknown",
                                            |el| el.child("·").child(n.transport.clone()),
                                        ),
                                ),
                        )
                        .child(include)
                }))
                .child(kit::card_mask(&p))
                .into_any_element()
        };
        // An agent without mesh access v1: say why there is nothing to set.
        let no_sharing = (!sharing).then(|| {
            h_flex()
                .gap_1p5()
                .px_1()
                .text_xs()
                .text_color(p.muted)
                .child(kit::icon(IconName::Info, 13., p.muted))
                .child(
                    "This agent can't choose what each peer may use. Per-peer sharing and usage \
                     limits need a QueryMT version with mesh access.",
                )
        });

        // ---- invites
        // The new link: copy it (with feedback), or expand it into a QR code
        // to scan on the other machine.
        let qr_open = self.invite_qr;
        let link_copied = self.copied.as_deref() == Some("mesh-invite-link");
        let created = last_invite.map(|url| {
            let a = agent.clone();
            let copy_url = url.clone();
            kit::card(&p)
                .bg(p.success.opacity(0.08))
                .child(
                    kit::card_row(true, &p)
                        .child(
                            div()
                                .flex_none()
                                .size(px(34.4))
                                .flex()
                                .items_center()
                                .justify_center()
                                .rounded(px(8.))
                                .bg(p.success.opacity(0.14))
                                .child(kit::icon(IconName::CircleCheck, 17., p.success)),
                        )
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .child(
                                    div()
                                        .text_size(kit::rpx(13.4))
                                        .font_semibold()
                                        .child("Invite created"),
                                )
                                .child(
                                    div()
                                        .mt(px(3.2))
                                        .text_xs()
                                        .font_family(kit::mono_family(cx))
                                        .text_color(p.muted)
                                        .truncate()
                                        .child(url.clone()),
                                ),
                        )
                        .child(
                            kit::flat_icon_btn("dismiss-invite", IconName::X, "Dismiss", &p)
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.invite_qr = false;
                                    this.store.update(cx, |s, cx| s.dismiss_invite(&a, cx))
                                })),
                        )
                        .child(
                            kit::flat_btn("copy-invite", true, true, &p)
                                .child(kit::icon(
                                    if link_copied {
                                        IconName::Check
                                    } else {
                                        IconName::Copy
                                    },
                                    14.,
                                    if link_copied { p.success } else { p.text },
                                ))
                                .child(if link_copied { "Copied" } else { "Copy link" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    cx.write_to_clipboard(ClipboardItem::new_string(
                                        copy_url.clone(),
                                    ));
                                    this.flash_copied("mesh-invite-link".into(), cx);
                                })),
                        )
                        .child(
                            // Last: it expands the card, the chevron says so.
                            kit::flat_btn("invite-qr", true, true, &p)
                                .child(kit::icon(IconName::QrCode, 14., p.text))
                                .child("QR code")
                                .child(kit::icon(
                                    if qr_open {
                                        IconName::ChevronUp
                                    } else {
                                        IconName::ChevronDown
                                    },
                                    14.,
                                    p.muted,
                                ))
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.invite_qr = !this.invite_qr;
                                    cx.notify();
                                })),
                        ),
                )
                .when(qr_open, |el| {
                    el.child(
                        v_flex()
                            .items_center()
                            .gap_2()
                            .pb_4()
                            .children(kit::qr_code(&url, 208.).map(|qr| {
                                div().p_2().rounded(px(10.)).bg(gpui_kit::white()).child(qr)
                            }))
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child("Scan on the machine that should join this mesh."),
                            ),
                    )
                })
        });
        let invites_list = if invites.is_empty() {
            kit::card(&p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("No active invites. Create one when another peer needs access.")
        } else {
            kit::card(&p)
                .children(invites.into_iter().enumerate().map(|(ix, i)| {
                    let a = agent.clone();
                    let id = i.id.clone();
                    // The agent lists invites that can still be used as "pending".
                    let active = matches!(i.status.as_str(), "pending" | "active");
                    let (_, hover) = kit::subtle(&p);
                    kit::card_row(ix == 0, &p)
                        .id(kit::keyed("invite", id.clone()))
                        .hover(move |s| s.bg(hover))
                        .child(kit::icon_tile(IconName::Ticket, active, &p))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap_0p5()
                                .child(
                                    h_flex()
                                        .gap_2()
                                        .child(
                                            div().text_sm().font_semibold().child(
                                                i.mesh_name
                                                    .clone()
                                                    .unwrap_or_else(|| "Mesh invite".into()),
                                            ),
                                        )
                                        .child(kit::tone_chip(
                                            i.status.clone(),
                                            if active { p.success } else { p.status_muted },
                                        )),
                                )
                                .child(
                                    h_flex()
                                        .gap_1p5()
                                        .text_xs()
                                        .text_color(p.muted)
                                        .child(
                                            div()
                                                .font_family(kit::mono_family(cx))
                                                .child(short_peer(&i.id)),
                                        )
                                        .child(kit::copy_button(
                                            kit::keyed("copy-invite-id", id.clone()),
                                            id.clone(),
                                            "Copy invite ID",
                                        ))
                                        .child("·")
                                        .child(if i.max_uses == 0 {
                                            "unlimited uses".to_string()
                                        } else {
                                            format!(
                                                "{} of {} uses left",
                                                i.uses_remaining, i.max_uses
                                            )
                                        })
                                        .child("·")
                                        .child(expires_label(i.expires_at))
                                        .when(i.created_at > 0., |el| el),
                                ),
                        )
                        .when(active, |el| {
                            let pending = revoking.contains(&id);
                            el.child(
                                kit::icon_button(
                                    kit::keyed("revoke", id.clone()),
                                    IconName::Trash,
                                    "Revoke invite",
                                )
                                .loading(pending)
                                .on_click(cx.listener(
                                    move |this, _, _, cx| {
                                        this.store.update(cx, |s, cx| s.revoke_invite(&a, &id, cx))
                                    },
                                )),
                            )
                        })
                }))
                .child(kit::card_mask(&p))
        };

        let error_banner = error.map(|err| {
            let a = agent.clone();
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
                    kit::icon_button("mesh-err", IconName::X, "Dismiss").on_click(cx.listener(
                        move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.clear_action_error(&a, cx))
                        },
                    )),
                )
        });

        let invites_header = kit::section_header(
            "Invites",
            "Access links for peers joining this mesh.",
            (!self.invite_form).then(|| {
                kit::flat_btn("new-invite", !creating, true, &p)
                    .child(kit::icon(IconName::Plus, 14., p.text))
                    .child("New invite")
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.invite_form = true;
                        cx.notify();
                    }))
                    .into_any_element()
            }),
            &p,
        );

        page(vec![
            summary.into_any_element(),
            v_flex()
                .gap_3()
                .child(kit::section_header(
                    "Remote sessions",
                    "Sessions owned by other machines in this mesh.",
                    None,
                    &p,
                ))
                .child(remote_card)
                .into_any_element(),
            v_flex()
                .gap_3()
                .child(kit::section_header(
                    "Nodes",
                    if sharing {
                        "Peers in this mesh and what you share with each other. Open one to choose what it may use here."
                    } else {
                        "Remote peers available through the selected agent."
                    },
                    None,
                    &p,
                ))
                .child(nodes_list)
                .children(no_sharing)
                .into_any_element(),
            v_flex()
                .gap_3()
                .child(invites_header)
                .children(error_banner)
                .children(created)
                .child(invites_list)
                .into_any_element(),
        ])
    }

    /// "Turn mesh on" / "Turn mesh off" for the bundled agent (native only:
    /// the browser starts no processes). `on`: what the click switches to.
    #[cfg(not(target_family = "wasm"))]
    fn mesh_switch_button(
        &self,
        agent: String,
        on: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let store = self.store.read(cx);
        if store.mesh_switch_state(&agent) != Some(!on) {
            return None;
        }
        let busy = store.mesh_restart().is_some();
        let click = cx
            .listener(move |this: &mut Self, _, _, cx| this.ask_mesh_switch(agent.clone(), on, cx));
        let button = if on {
            kit::accent_btn("mesh-enable", !busy, true, p).debug_selector(|| "mesh-enable".into())
        } else {
            kit::flat_btn("mesh-disable", !busy, true, p).debug_selector(|| "mesh-disable".into())
        };
        // Findable by id, for the film harness.
        #[cfg(test)]
        let button = {
            use gpui_kit::test::TestSupportExt as _;
            button.test_support()
        };
        Some(
            button
                .child(kit::icon(
                    IconName::Network,
                    14.,
                    if on { p.accent } else { p.text },
                ))
                .child(if on { "Turn mesh on" } else { "Turn mesh off" })
                .on_click(click)
                .into_any_element(),
        )
    }

    #[cfg(target_family = "wasm")]
    fn mesh_switch_button(
        &self,
        _agent: String,
        _on: bool,
        _p: &Palette,
        _cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        None
    }

    /// Switch mesh, asking first when sessions of that agent are open: the
    /// restart costs them their live connection.
    #[cfg(not(target_family = "wasm"))]
    fn ask_mesh_switch(&mut self, agent: String, on: bool, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        if store.mesh_restart().is_some() {
            return;
        }
        let sessions = store.open_session_count(&agent, cx);
        if sessions == 0 {
            self.store
                .update(cx, |s, cx| s.set_mesh_enabled(&agent, on, cx));
        } else {
            self.confirm_mesh = Some(MeshConfirm {
                agent,
                on,
                sessions,
            });
        }
        cx.notify();
    }

    /// The page while a mesh switch restarts the bundled agent, and after a
    /// restart that failed: the agent is not connected, so the page has
    /// nothing else to show.
    #[cfg(not(target_family = "wasm"))]
    fn mesh_switch_notice(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        let store = self.store.read(cx);
        let (restart, failure) = store.mesh_restart()?;
        let name = store
            .config(&restart.agent)
            .map_or_else(|| "The agent".to_string(), |c| c.name.clone());
        let on = restart.on;
        let agent = restart.agent.clone();
        let retry = agent.clone();
        let card = kit::card(p).p_6().items_center().gap_2();
        let Some(reason) = failure else {
            return Some(
                card.debug_selector(|| "mesh-switch-restarting".into())
                    .child(kit::spinner("mesh-switch-spinner", 22., p.accent))
                    .child(div().font_semibold().child(if on {
                        "Turning mesh on…"
                    } else {
                        "Turning mesh off…"
                    }))
                    .child(
                        div()
                            .text_sm()
                            .text_color(p.muted)
                            .child(format!("{name} is restarting.")),
                    )
                    .into_any_element(),
            );
        };
        let undo = on.then(|| {
            kit::accent_btn("mesh-switch-undo", true, true, p)
                .debug_selector(|| "mesh-switch-undo".into())
                .child("Start without mesh")
                .on_click(cx.listener(move |this, _, _, cx| {
                    this.store
                        .update(cx, |s, cx| s.set_mesh_enabled(&agent, false, cx));
                }))
        });
        Some(
            card.debug_selector(|| "mesh-switch-failed".into())
                .child(kit::icon_tile(IconName::CircleAlert, false, p))
                .child(
                    div()
                        .font_semibold()
                        .child(format!("{name} did not start again")),
                )
                .child(div().text_sm().text_color(p.muted).child(reason))
                .child(
                    h_flex()
                        .gap_2()
                        .children(undo)
                        .child(
                            kit::flat_btn("mesh-switch-retry", true, true, p)
                                .debug_selector(|| "mesh-switch-retry".into())
                                .child("Try again")
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.store.update(cx, |s, cx| s.connect(&retry, cx));
                                })),
                        )
                        .child(
                            kit::flat_btn("mesh-switch-dismiss", true, true, p)
                                .child("Dismiss")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.store.update(cx, |s, cx| s.dismiss_mesh_restart(cx));
                                })),
                        ),
                )
                .into_any_element(),
        )
    }

    #[cfg(target_family = "wasm")]
    fn mesh_switch_notice(&self, _p: &Palette, _cx: &mut Context<Self>) -> Option<AnyElement> {
        None
    }

    /// Whether the restart confirmation is open (a dialog over the page).
    pub(super) fn mesh_confirm_open(&self) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            self.confirm_mesh.is_some()
        }
        #[cfg(target_family = "wasm")]
        {
            false
        }
    }

    /// Escape, or an answer: the restart confirmation closes.
    pub(super) fn close_mesh_confirm(&mut self) -> bool {
        #[cfg(not(target_family = "wasm"))]
        {
            self.confirm_mesh.take().is_some()
        }
        #[cfg(target_family = "wasm")]
        {
            false
        }
    }

    #[cfg(all(test, not(target_family = "wasm")))]
    pub(super) fn confirm_mesh_for_test(&self) -> Option<(&str, bool, usize)> {
        self.confirm_mesh
            .as_ref()
            .map(|c| (c.agent.as_str(), c.on, c.sessions))
    }

    pub(super) fn create_invite(&mut self, agent: &str, cx: &mut Context<Self>) {
        let uses = self
            .invite_uses
            .read(cx)
            .value()
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|n| *n > 0);
        let ttl = self.invite_ttl;
        self.invite_form = false;
        self.invite_qr = false;
        self.store
            .update(cx, |s, cx| s.create_invite(agent, ttl, uses, None, cx));
        cx.notify();
    }
}

/// The mesh switch of the bundled agent on the page (native only: the
/// browser starts no agent processes).
#[cfg(all(test, not(target_family = "wasm")))]
mod tests {
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
    use serde_json::json;

    use super::{Page, QmtApp};
    use crate::store::mesh_toggle::MeshSwitch;
    use crate::store::{AgentsStore, Endpoint, automations::schedule_ui_fixture};

    /// The Mesh page of a connected local agent started with `command`, with
    /// a `qmtcode` bundled with the app, reporting mesh as `feature`.
    fn mesh_page(
        cx: &mut TestAppContext,
        command: &str,
        feature: bool,
    ) -> (AnyWindowHandle, Entity<QmtApp>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let command = command.to_owned();
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|_| {
                let mut store = schedule_ui_fixture();
                store.mesh_switch = MeshSwitch::new(true);
                store.configs[0].endpoint = Endpoint::Process { command };
                store.runtime_mut_for_test("test-agent").capabilities =
                    Some(json!({ "features": { "mesh": feature } }));
                store
            });
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| app.go(Page::Mesh, cx));
            window.render_frame(cx);
        })
        .unwrap();
        (handle, app)
    }

    fn command_of(cx: &TestAppContext, store: &Entity<AgentsStore>) -> String {
        store.read_with(cx, |s, _| match &s.configs[0].endpoint {
            Endpoint::Process { command } => command.clone(),
            other => panic!("a process agent, not {other:?}"),
        })
    }

    #[gpui_kit::test]
    fn mesh_off_offers_to_turn_it_on_and_restarts(cx: &mut TestAppContext) {
        let (handle, app) = mesh_page(cx, "qmtcode --acp", false);
        let store = cx.update(|cx| app.read(cx).store.clone());
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("mesh-disable").is_none());
        let enable = vcx.debug_bounds("mesh-enable").expect("Turn mesh on");
        vcx.simulate_click(enable.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(command_of(&vcx, &store), "qmtcode --acp --mesh");
        // No session is open: the restart happens without asking.
        assert!(app.read_with(&vcx, |app, _| app.confirm_mesh_for_test().is_none()));
        // The page belongs to the switch until the agent is back, whether it
        // is still connecting or failed to start.
        vcx.update(|window, cx| window.render_frame(cx));
        assert!(
            vcx.debug_bounds("mesh-switch-restarting").is_some()
                || vcx.debug_bounds("mesh-switch-failed").is_some(),
            "the page says the agent is restarting"
        );
        assert!(vcx.debug_bounds("mesh-enable").is_none());
    }

    #[gpui_kit::test]
    fn an_agent_that_cannot_start_with_mesh_can_go_back(cx: &mut TestAppContext) {
        let (handle, app) = mesh_page(cx, "qmtcode --acp --mesh", false);
        let store = cx.update(|cx| app.read(cx).store.clone());
        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").state =
                    crate::store::ConnState::Failed("unexpected argument '--mesh' found".into());
                s.set_mesh_restart_for_test("test-agent", true);
            })
        });
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        assert!(vcx.debug_bounds("mesh-switch-failed").is_some());
        let undo = vcx
            .debug_bounds("mesh-switch-undo")
            .expect("Start without mesh");
        vcx.simulate_click(undo.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(command_of(&vcx, &store), "qmtcode --acp");
    }

    #[gpui_kit::test]
    fn a_restart_that_failed_can_be_dismissed(cx: &mut TestAppContext) {
        let (handle, app) = mesh_page(cx, "qmtcode --acp", false);
        let store = cx.update(|cx| app.read(cx).store.clone());
        cx.update(|cx| {
            store.update(cx, |s, _| {
                s.runtime_mut_for_test("test-agent").state =
                    crate::store::ConnState::Failed("nothing to run".into());
                s.set_mesh_restart_for_test("test-agent", false);
            })
        });
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        // Mesh was switched off: there is nothing to undo, only to retry.
        assert!(vcx.debug_bounds("mesh-switch-undo").is_none());
        assert!(vcx.debug_bounds("mesh-switch-retry").is_some());
        assert!(store.read_with(&vcx, |s, _| s.mesh_restart().is_some()));
        cx.update(|cx| store.update(cx, |s, cx| s.dismiss_mesh_restart(cx)));
        assert!(store.read_with(cx, |s, _| s.mesh_restart().is_none()));
    }

    #[gpui_kit::test]
    fn mesh_on_offers_to_turn_it_off(cx: &mut TestAppContext) {
        let (handle, app) = mesh_page(cx, "qmtcode --acp --mesh", true);
        let store = cx.update(|cx| app.read(cx).store.clone());
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("mesh-enable").is_none());
        let disable = vcx.debug_bounds("mesh-disable").expect("Turn mesh off");
        vcx.simulate_click(disable.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(command_of(&vcx, &store), "qmtcode --acp");
    }

    #[gpui_kit::test]
    fn a_command_line_of_the_users_own_is_left_alone(cx: &mut TestAppContext) {
        let (handle, _app) = mesh_page(cx, "qmtcode --acp --mesh-join=qmt://mesh/join/T", false);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("mesh-enable").is_none());
        assert!(vcx.debug_bounds("mesh-disable").is_none());
    }

    #[gpui_kit::test]
    fn a_websocket_agent_has_nothing_to_switch(cx: &mut TestAppContext) {
        let (handle, app) = mesh_page(cx, "qmtcode --acp", false);
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                app.store.update(cx, |s, _| {
                    s.configs[0].endpoint = Endpoint::WebSocket {
                        address: "127.0.0.1:42069".into(),
                        secure: false,
                    };
                })
            })
        });
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        assert!(vcx.debug_bounds("mesh-enable").is_none());
    }

    #[gpui_kit::test]
    fn open_sessions_are_named_before_the_restart(cx: &mut TestAppContext) {
        let (handle, app) = mesh_page(cx, "qmtcode --acp", false);
        let store = cx.update(|cx| app.read(cx).store.clone());
        // A session open on that agent: the restart is confirmed first.
        let _session = cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.open(
                    crate::session::open::SessionRef {
                        key: crate::session::open::SessionKey::new("test-agent", "s1"),
                        cwd: "/w".into(),
                        title: "s1".into(),
                    },
                    cx,
                )
            })
        });
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        let enable = vcx.debug_bounds("mesh-enable").expect("Turn mesh on");
        vcx.simulate_click(enable.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(
            app.read_with(&vcx, |app, _| app
                .confirm_mesh_for_test()
                .map(|(agent, on, sessions)| (agent.to_owned(), on, sessions))),
            Some(("test-agent".to_owned(), true, 1))
        );
        assert_eq!(command_of(&vcx, &store), "qmtcode --acp");
        // Confirmed: the agent restarts with mesh on.
        vcx.update(|window, cx| window.render_frame(cx));
        let ok = vcx.debug_bounds("mesh-confirm-ok").expect("confirm");
        vcx.simulate_click(ok.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert!(app.read_with(&vcx, |app, _| app.confirm_mesh_for_test().is_none()));
        assert_eq!(command_of(&vcx, &store), "qmtcode --acp --mesh");
    }

    #[gpui_kit::test]
    fn cancelling_the_confirmation_changes_nothing(cx: &mut TestAppContext) {
        let (handle, app) = mesh_page(cx, "qmtcode --acp", false);
        let store = cx.update(|cx| app.read(cx).store.clone());
        cx.update(|cx| {
            app.update(cx, |app, cx| {
                app.confirm_mesh = Some(super::MeshConfirm {
                    agent: "test-agent".into(),
                    on: true,
                    sessions: 2,
                });
                cx.notify();
            })
        });
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.update(|window, cx| window.render_frame(cx));
        let cancel = vcx.debug_bounds("mesh-confirm-cancel").expect("cancel");
        vcx.simulate_click(cancel.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert!(app.read_with(&vcx, |app, _| app.confirm_mesh_for_test().is_none()));
        assert_eq!(command_of(&vcx, &store), "qmtcode --acp");
    }
}
