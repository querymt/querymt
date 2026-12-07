//! Mesh page: status summary, remote nodes, invites (create / copy / revoke).

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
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

pub(super) fn expires_label(t: f64) -> String {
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

/// An element the film harness can find by id (test builds only).
#[cfg(test)]
pub(super) fn findable(el: Stateful<Div>) -> AnyElement {
    use gpui_kit::test::TestSupportExt as _;
    el.test_support().into_any_element()
}

#[cfg(not(test))]
pub(super) fn findable(el: Stateful<Div>) -> AnyElement {
    el.into_any_element()
}

/// A kit button, found by the film harness through a wrapper with `id`.
#[cfg(test)]
pub(super) fn findable_button(id: &'static str, button: impl IntoElement) -> AnyElement {
    use gpui_kit::test::TestSupportExt as _;
    div().id(id).test_support().child(button).into_any_element()
}

#[cfg(not(test))]
pub(super) fn findable_button(_id: &'static str, button: impl IntoElement) -> AnyElement {
    button.into_any_element()
}

/// A row the film harness can find by a name taken from the data (test
/// builds only).
#[cfg(test)]
pub(super) fn findable_row(id: String, row: Stateful<Div>) -> AnyElement {
    use gpui_kit::test::TestSupportExt as _;
    div()
        .id(SharedString::from(id))
        .test_support()
        .child(row)
        .into_any_element()
}

#[cfg(not(test))]
pub(super) fn findable_row(_id: String, row: Stateful<Div>) -> AnyElement {
    row.into_any_element()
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
        let error = rt.and_then(|r| r.action_error.clone());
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
        let sharing = agent
            .as_deref()
            .is_some_and(|a| store.mesh_access_supported(a));
        let header = kit::page_header(
            "Mesh",
            agent_name.map(|name| kit::chip(format!("via {name}"), &p).into_any_element()),
            Some("Machines that share sessions and models with this one."),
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

        // ---- mesh off: start one, or join one
        if !mesh_feature {
            // The bundled agent can be restarted with `--mesh` from here; any
            // other agent runs the way its own command line says.
            if mesh_switch != Some(false) {
                let desc = if mesh_custom {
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
                    .child(div().text_sm().text_color(p.muted).child(desc));
                return page(vec![empty.into_any_element()]);
            }
            let choice = |icon: IconName, title: &'static str, desc: &'static str, action| {
                kit::card(&p)
                    .flex_1()
                    .p_5()
                    .gap_3()
                    .items_start()
                    .child(kit::icon_tile(icon, false, &p))
                    .child(
                        v_flex()
                            .gap_1()
                            .child(div().font_semibold().child(title))
                            .child(div().text_sm().text_color(p.muted).child(desc)),
                    )
                    .child(div().flex_1())
                    .child(action)
            };
            let start = self
                .mesh_switch_button(agent.clone(), true, &p, cx)
                .unwrap_or_else(|| div().into_any_element());
            let join = findable(
                kit::flat_btn("mesh-join-open", true, false, &p)
                    .child(kit::icon(IconName::Ticket, 14., p.text))
                    .child("Join a mesh")
                    .on_click(cx.listener(|this, _, _, cx| this.open_join_dialog(cx))),
            );
            let choices = h_flex()
                .gap_3()
                .items_stretch()
                .child(choice(
                    IconName::Network,
                    "Start a mesh",
                    "Make this machine the first in a new mesh, then invite your other machines.",
                    start,
                ))
                .child(choice(
                    IconName::Ticket,
                    "Join a mesh",
                    "Someone sent you an invite link: paste it to join their mesh.",
                    join,
                ));
            return page(vec![
                div()
                    .text_sm()
                    .text_color(p.muted)
                    .child("A mesh lets your machines share sessions and models. The agent restarts when mesh is turned on.")
                    .into_any_element(),
                choices.into_any_element(),
            ]);
        }

        // ---- mesh on: this machine, then its machines
        let enabled = mesh.as_ref().is_some_and(|m| m.enabled);
        let peer_id = mesh
            .as_ref()
            .and_then(|m| m.peer_id.clone())
            .unwrap_or_default();
        let relays = mesh.as_ref().map(|m| m.relays.clone()).unwrap_or_default();
        let hostname = mesh
            .as_ref()
            .and_then(|m| m.hostname.clone())
            .unwrap_or_else(|| "This machine".into());
        let machines = nodes.len();
        let details_open = self.mesh_details;
        let meta = |label: &'static str, value: String| {
            h_flex()
                .gap_1p5()
                .child(div().font_semibold().text_color(p.muted).child(label))
                .child(div().font_family(kit::mono_family(cx)).child(value))
        };
        let details = h_flex()
            .flex_wrap()
            .gap_x_4()
            .gap_y_1()
            .px(px(14.4))
            .pb_3()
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
            .children(relays.into_iter().take(3).map(|(url, ok)| {
                let host = url
                    .trim_start_matches("https://")
                    .trim_end_matches(['/', '.'])
                    .to_string();
                h_flex()
                    .gap_1p5()
                    .child(kit::dot(if ok { p.success } else { p.warn }).size(px(6.)))
                    .child(div().font_semibold().text_color(p.muted).child("Relay"))
                    .child(div().font_family(kit::mono_family(cx)).child(host))
                    .child(if ok { "reachable" } else { "unreachable" })
            }));
        let (divider, hover) = kit::subtle(&p);
        let status = kit::card(&p)
            .child(
                kit::card_row(true, &p)
                    .child(kit::icon_tile(IconName::Network, enabled, &p))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().text_sm().font_semibold().child(hostname.clone()))
                                    .child(if enabled {
                                        kit::tone_chip("Online", p.success)
                                    } else {
                                        kit::icon_chip(IconName::WifiOff, "Offline", &p)
                                    }),
                            )
                            .child(div().text_xs().text_color(p.muted).truncate().child(
                                match machines {
                                    0 => "No other machine yet".to_string(),
                                    1 => "1 machine in this mesh".to_string(),
                                    n => format!("{n} machines in this mesh"),
                                },
                            )),
                    )
                    .child(findable(
                        kit::flat_btn("mesh-invite-open", true, true, &p)
                            .flex_none()
                            .child(kit::icon(IconName::Plus, 14., p.text))
                            .child("Invite machine")
                            .on_click(cx.listener({
                                let agent = agent.clone();
                                move |this, _, _, cx| this.open_invite_dialog(&agent, cx)
                            })),
                    ))
                    .child(findable(
                        kit::flat_btn("mesh-join-open", true, true, &p)
                            .flex_none()
                            .child(kit::icon(IconName::Ticket, 14., p.text))
                            .child("Join with invite")
                            .on_click(cx.listener(|this, _, _, cx| this.open_join_dialog(cx))),
                    )),
            )
            .child(
                h_flex()
                    .id("mesh-details-toggle")
                    .cursor_pointer()
                    .gap_1()
                    .px(px(14.4))
                    .py_2()
                    .border_t_1()
                    .border_color(divider)
                    .text_xs()
                    .text_color(p.muted)
                    .hover(move |s| s.bg(hover))
                    .child("Connection details")
                    .child(kit::icon(
                        if details_open {
                            IconName::ChevronUp
                        } else {
                            IconName::ChevronDown
                        },
                        13.,
                        p.muted,
                    ))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.mesh_details = !this.mesh_details;
                        cx.notify();
                    })),
            )
            .when(details_open, |el| el.child(details))
            .child(kit::card_mask(&p));

        // ---- machines
        let remote_switch = kit::switch("mesh-show-remote")
            .checked(show_remote)
            .small()
            .label("Show remote sessions")
            .on_click(cx.listener(|this, v: &bool, _, cx| {
                let v = *v;
                this.store
                    .update(cx, |s, cx| s.set_show_remote_sessions(v, cx));
            }))
            .into_any_element();
        let nodes_list = if sharing {
            self.render_sharing_nodes(&agent, window, cx)
                .into_any_element()
        } else {
            self.render_plain_nodes(nodes, &p, cx).into_any_element()
        };
        let no_sharing = (!sharing).then(|| {
            h_flex()
                .gap_1p5()
                .px_1()
                .text_xs()
                .text_color(p.muted)
                .child(kit::icon(IconName::Info, 13., p.muted))
                .child(
                    "This agent can't choose what each machine may use. That needs a QueryMT \
                     version with mesh access.",
                )
        });

        // ---- pending invites: only those that can still be used
        let pending: Vec<_> = invites
            .into_iter()
            .filter(|i| matches!(i.status.as_str(), "pending" | "active"))
            .collect();
        let invites_list = (!pending.is_empty()).then(|| {
            kit::card(&p).children(pending.into_iter().enumerate().map(|(ix, i)| {
                let a = agent.clone();
                let id = i.id.clone();
                let busy = revoking.contains(&id);
                kit::card_row(ix == 0, &p)
                    .child(kit::icon_tile(IconName::Ticket, true, &p))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                div().text_sm().font_semibold().child(
                                    i.mesh_name.clone().unwrap_or_else(|| "Mesh invite".into()),
                                ),
                            )
                            .child(div().text_xs().text_color(p.muted).child(format!(
                                "{} · {}",
                                match (i.max_uses, i.uses_remaining) {
                                    (0, _) => "unlimited uses".to_string(),
                                    (1, _) => "single use".to_string(),
                                    (m, r) => format!("{r} of {m} uses left"),
                                },
                                expires_label(i.expires_at)
                            ))),
                    )
                    .child(
                        kit::icon_button(
                            kit::keyed("revoke", id.clone()),
                            IconName::Trash,
                            "Revoke invite",
                        )
                        .loading(busy)
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store.update(cx, |s, cx| s.revoke_invite(&a, &id, cx))
                        })),
                    )
            }))
        });

        let error_banner = error.filter(|_| !self.invite_form).map(|err| {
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

        let mut body = vec![status.into_any_element()];
        body.extend(error_banner.map(IntoElement::into_any_element));
        body.push(
            v_flex()
                .gap_3()
                .child(kit::section_header(
                    "Machines",
                    "Open one to choose what it may use here.",
                    Some(remote_switch),
                    &p,
                ))
                .child(nodes_list)
                .children(no_sharing)
                .into_any_element(),
        );
        if let Some(list) = invites_list {
            body.push(
                v_flex()
                    .gap_3()
                    .child(kit::section_header(
                        "Pending invites",
                        "Links that have not been used yet.",
                        None,
                        &p,
                    ))
                    .child(list)
                    .into_any_element(),
            );
        }
        page(body)
    }

    /// The machines of an agent that cannot manage sharing: a name, its
    /// state, and a sheet with the one setting there is.
    fn render_plain_nodes(
        &mut self,
        nodes: Vec<crate::store::MeshNode>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if nodes.is_empty() {
            return kit::card(p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("No machine has joined yet. Invite one, or join another mesh with an invite link.")
                .into_any_element();
        }
        let (_, hover) = kit::subtle(p);
        kit::card(p)
            .children(nodes.into_iter().enumerate().map(|(ix, n)| {
                let id = n.id.clone();
                let name = if n.label.is_empty() {
                    short_peer(&n.id)
                } else {
                    n.label.clone()
                };
                kit::card_row(ix == 0, p)
                    .id(kit::keyed("node", n.id.clone()))
                    .cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.sharing.toggle_sheet(&id);
                        cx.notify();
                    }))
                    .child(kit::identicon(&n.id, 22.))
                    .child(
                        v_flex()
                            .flex_1()
                            .min_w_0()
                            .gap_0p5()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .child(div().text_sm().font_semibold().child(name))
                                    .child(if n.active_sessions > 0 {
                                        kit::tone_chip(
                                            format!("{} active", n.active_sessions),
                                            p.success,
                                        )
                                    } else {
                                        kit::chip("idle", p)
                                    }),
                            )
                            .child(
                                div()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child(n.capabilities.join(", ")),
                            ),
                    )
                    .child(kit::icon(IconName::ChevronRight, 15., p.muted))
            }))
            .child(kit::card_mask(p))
            .into_any_element()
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
            kit::accent_btn("mesh-start", !busy, false, p).debug_selector(|| "mesh-start".into())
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
                .child(if on { "Start a mesh" } else { "Turn mesh off" })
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

    /// Open the Invite dialog (an invite from before is forgotten, so the
    /// dialog starts on its form).
    pub(super) fn open_invite_dialog(&mut self, agent: &str, cx: &mut Context<Self>) {
        self.store.update(cx, |s, cx| s.dismiss_invite(agent, cx));
        self.invite_form = true;
        cx.notify();
    }

    /// Create a single-use invite named after this machine; the dialog then
    /// shows the link.
    pub(super) fn create_invite(&mut self, agent: &str, cx: &mut Context<Self>) {
        let ttl = self.invite_ttl;
        let name = self
            .store
            .read(cx)
            .runtime(agent)
            .and_then(|rt| rt.mesh.as_ref())
            .and_then(|m| m.hostname.clone());
        self.store
            .update(cx, |s, cx| s.create_invite(agent, ttl, Some(1), name, cx));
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
        let enable = vcx.debug_bounds("mesh-start").expect("Turn mesh on");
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
        assert!(vcx.debug_bounds("mesh-start").is_none());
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
        assert!(vcx.debug_bounds("mesh-start").is_none());
        let disable = vcx.debug_bounds("mesh-disable").expect("Turn mesh off");
        vcx.simulate_click(disable.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert_eq!(command_of(&vcx, &store), "qmtcode --acp");
    }

    #[gpui_kit::test]
    fn a_command_line_of_the_users_own_is_left_alone(cx: &mut TestAppContext) {
        let (handle, _app) = mesh_page(cx, "qmtcode --acp --mesh-join=qmt://mesh/join/T", false);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("mesh-start").is_none());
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
        assert!(vcx.debug_bounds("mesh-start").is_none());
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
        let enable = vcx.debug_bounds("mesh-start").expect("Turn mesh on");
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
