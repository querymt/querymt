use super::*;

impl QmtApp {
    /// The Nodes list with sharing: online peers, then offline peers with
    /// a saved policy.
    pub(in crate::ui) fn render_sharing_nodes(
        &mut self,
        agent: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        // The dialog of a machine was closed: its row takes the focus back.
        let store = &self.store;
        self.mesh.sharing.restore_row_focus(
            |id, cx| {
                store
                    .read(cx)
                    .runtime(agent)
                    .is_some_and(|rt| access::peer_ids(rt).any(|(p, _)| p == id))
            },
            window,
            cx,
        );
        let p = *palette(cx);
        let Some(rt) = self.store.read(cx).runtime(agent) else {
            return div().into_any_element();
        };
        self.mesh.sharing.sync(agent, &rt.mesh_state.sharing);
        let rows: Vec<AnyElement> = access::peer_ids(rt)
            .enumerate()
            .map(|(ix, (id, online))| {
                let peer = PeerView::new(rt, id, online);
                let open = self.mesh.sharing.open.as_deref() == Some(id);
                super::super::mesh::findable_row(
                    || format!("machine-{}", peer.name),
                    self.peer_row(agent, &peer, ix == 0, open, &p, cx),
                )
            })
            .collect();
        if rows.is_empty() {
            self.mesh.sharing.edit = None;
            return super::super::mesh::no_machines(&p);
        }
        kit::card(&p)
            .children(rows)
            .child(kit::card_mask(&p))
            .into_any_element()
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn peer_row(
        &self,
        agent: &str,
        peer: &PeerView,
        first: bool,
        open: bool,
        p: &Palette,
        cx: &Context<Self>,
    ) -> Stateful<Div> {
        let (_, hover) = kit::subtle(p);
        let mono = kit::mono_family(cx);
        let access = peer.access();
        let unsaved = self.mesh.sharing.drafts.contains_key(peer.id);
        // Same wording and arrows as the two blocks of the open panel.
        let direction = |outgoing: bool, value: String| {
            h_flex()
                .gap_1()
                .min_w_0()
                .overflow_hidden()
                .child(kit::icon(direction_icon(outgoing), 12., p.dim))
                .child(
                    div()
                        .text_color(p.dim)
                        .child(direction_label(outgoing, &peer.name) + ":"),
                )
                .child(div().truncate().text_color(p.muted).child(value))
        };
        let summary = match access {
            Some(a) => h_flex()
                .gap_3()
                .min_w_0()
                .child(direction(true, access::grant_summary(&a.outgoing.grant)))
                .child(direction(
                    false,
                    access::incoming_summary(a.incoming.as_ref()),
                )),
            None if peer.error().is_some() => h_flex()
                .gap_1()
                .text_color(p.warn)
                .child(kit::icon(IconName::TriangleAlert, 12., p.warn))
                .child("Could not read sharing"),
            None => h_flex().text_color(p.dim).child("Checking sharing…"),
        };
        let id = peer.id.to_owned();
        let a = agent.to_string();
        let row_focus = self.mesh.sharing.row_focus(peer.id, cx);
        kit::card_row(first, p)
            .id(kit::keyed("peer", peer.id.to_owned()))
            .track_focus(&row_focus)
            .debug_selector({
                let id = peer.id.to_owned();
                move || format!("peer-row-{id}")
            })
            .cursor_pointer()
            .hover(move |s| s.bg(hover))
            .when(open, |el| el.bg(hover))
            .on_click(cx.listener(move |this, _, _, cx| {
                if this.mesh.sharing.open.as_deref() == Some(id.as_str()) {
                    this.mesh.sharing.open = None;
                } else {
                    this.mesh.sharing.open = Some(id.clone());
                    // Fresh state for the editor, the peer's side included.
                    this.store
                        .update(cx, |s, cx| s.load_peer_sharing(&a, &id, cx));
                }
                cx.notify();
            }))
            .child(
                div()
                    .when(!peer.online, |el| el.opacity(0.55))
                    .child(kit::identicon(peer.id, 22.)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_2()
                            .flex_wrap()
                            .child(div().text_sm().font_semibold().child(peer.name.clone()))
                            .child({
                                let (state, chip) = if !peer.online {
                                    ("offline", kit::icon_chip(IconName::WifiOff, "Offline", p))
                                } else if peer.active_sessions > 0 {
                                    (
                                        "active",
                                        kit::tone_chip(
                                            format!("{} active", peer.active_sessions),
                                            p.success,
                                        ),
                                    )
                                } else {
                                    ("idle", kit::chip("idle", p))
                                };
                                let id = peer.id.to_owned();
                                div()
                                    .debug_selector(move || format!("peer-{state}-{id}"))
                                    .child(chip)
                            })
                            // What the peer may use here (You → peer), led by
                            // the same arrow as that direction.
                            .children({
                                let chips = access
                                    .map(|a| access_chips(&a.outgoing.grant, p))
                                    .unwrap_or_default();
                                let limit = peer.limit_reached();
                                (!chips.is_empty() || limit).then(|| {
                                    let name = &peer.name;
                                    let mut tip = format!(
                                        "{}: what {name} may use on this machine.",
                                        direction_label(true, name)
                                    );
                                    if limit {
                                        tip.push_str(&format!(" {name} used up a limit you set."));
                                    }
                                    h_flex()
                                        .id(kit::keyed("peer-access-chips", peer.id.to_owned()))
                                        .gap_1()
                                        .child(kit::icon(direction_icon(true), 12., p.dim))
                                        .children(chips)
                                        .when(limit, |el| {
                                            el.child(kit::icon_tone_chip(
                                                IconName::Gauge,
                                                "Limit reached",
                                                p.warn,
                                            ))
                                        })
                                        .tooltip(move |window, cx| {
                                            kit::wrap_tip(tip.clone()).build(window, cx)
                                        })
                                })
                            })
                            .when(unsaved, |el| {
                                el.child(
                                    div()
                                        .debug_selector({
                                            let id = peer.id.to_owned();
                                            move || format!("peer-unsaved-{id}")
                                        })
                                        .child(kit::chip("Unsaved changes", p)),
                                )
                            }),
                    )
                    .child(
                        h_flex()
                            .gap_1p5()
                            .min_w_0()
                            .text_xs()
                            .text_color(p.muted)
                            // The title is the ID when no name is known.
                            .when(peer.name != short_peer(peer.id), |el| {
                                el.child(div().font_family(mono.clone()).child(short_peer(peer.id)))
                            })
                            .child(kit::copy_button(
                                kit::keyed("copy-node", peer.id.to_owned()),
                                peer.id.to_owned(),
                                "Copy peer ID",
                            ))
                            .child("·")
                            .child(div().flex_1().min_w_0().overflow_hidden().child(summary)),
                    ),
            )
            .child(
                div()
                    .size(px(28.))
                    .flex()
                    .flex_none()
                    .items_center()
                    .justify_center()
                    .child(kit::icon(IconName::ChevronRight, 15., p.muted)),
            )
    }

    /// The machine dialog: the opened machine in a centered modal over the
    /// page (no slide: it appears and disappears at once), with its `Show
    /// their sessions` setting and (for an agent that manages sharing) the
    /// editor of what each side may use. `None` while no row is open.
    pub(in crate::ui) fn render_machine_modal(
        &mut self,
        radii: Corners<Pixels>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        // Set again below if the editor is drawn.
        self.mesh.sharing.edit_drawn.set(false);
        // Owned: the editor below takes `&mut self`.
        let open = self.mesh.sharing.open.clone();
        let store = self.store.read(cx);
        let (Some(peer_id), Some(agent)) = (open, store.primary_agent_id()) else {
            self.mesh.sharing.edit = None;
            return None;
        };
        let p = *palette(cx);
        let rt = store.runtime(agent)?;
        let managed = store.mesh_access_supported(agent);
        let online = rt.mesh_state.mesh_nodes.iter().any(|n| n.id == peer_id);
        let peer = PeerView::new(rt, &peer_id, online);
        let hostname = rt
            .mesh_state
            .mesh
            .as_ref()
            .and_then(|m| m.hostname.as_deref())
            .unwrap_or("this machine");
        let show_remote = store.prefs().show_remote_sessions;
        let included = store.prefs().remote_session_peers.contains(&peer_id);
        let (divider, surface) = kit::subtle(&p);

        let sessions_label = "Their sessions in your list".to_string();
        let sessions_tip = format!("Sessions of {} appear in Sessions.", peer.name);

        let body = if managed {
            self.sharing_panel(agent, &peer, hostname, &p, window, cx)
                .border_t_0()
                .bg(gpui_kit::transparent_black())
                .into_any_element()
        } else {
            self.mesh.sharing.edit = None;
            div()
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("This agent can't choose what each machine may use.")
                .into_any_element()
        };
        if !self.mesh.sharing.edit_drawn.get() {
            self.mesh.sharing.edit = None;
        }
        // Pinned under the body, so unsaved changes are always in sight.
        let save_bar = managed
            .then(|| peer.access())
            .flatten()
            .and_then(|access| self.save_bar(agent, &peer, access, &p, cx));
        let include = peer_id.clone();
        let sessions_switch = || {
            div()
                .debug_selector(|| "machine-show-sessions".into())
                .child(
                    Switch::new("sheet-include")
                        .when(show_remote, |s| s.cursor_pointer())
                        .checked(included)
                        .small()
                        .disabled(!show_remote)
                        .on_click({
                            let include_id = include.clone();
                            cx.listener(move |this, v: &bool, _, cx| {
                                let v = *v;
                                this.store.update(cx, |s, cx| {
                                    s.set_remote_session_peer(&include_id, v, cx)
                                });
                            })
                        }),
                )
        };
        // Why the switch is off, when it is: said in every layout.
        let sessions_reason = || {
            (!show_remote).then(|| {
                div()
                    .debug_selector(|| "machine-sessions-disabled-reason".into())
                    .text_xs()
                    .text_color(p.muted)
                    .child("Turn on Show remote sessions first.")
            })
        };

        let sessions_row = h_flex()
            .id("machine-sessions-row")
            .flex_none()
            .gap_3()
            .px_4()
            .py_2p5()
            .border_b_1()
            .border_color(divider)
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().text_sm().child(sessions_label))
                    .children(sessions_reason()),
            )
            .child(sessions_switch())
            .tooltip(move |window, cx| kit::wrap_tip(sessions_tip.clone()).build(window, cx));
        let status = h_flex()
            .gap_1p5()
            .child(
                div()
                    .size(px(7.))
                    .rounded_full()
                    .bg(if online { p.success } else { p.dim }),
            )
            .child(if online { "online" } else { "offline" });

        let name = peer.name;
        let header = h_flex()
            .flex_none()
            .gap_3()
            .px_4()
            .py_3()
            .border_b_1()
            .border_color(divider)
            .bg(surface.opacity(0.5))
            .child(kit::identicon(peer.id, 26.))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(div().font_semibold().truncate().child(name.clone()))
                    .child(
                        h_flex()
                            .gap_2()
                            .text_xs()
                            .text_color(p.muted)
                            .child(
                                div()
                                    .font_family(kit::mono_family(cx))
                                    .child(short_peer(peer.id)),
                            )
                            .child("·")
                            .child(status),
                    ),
            )
            .child(
                kit::flat_icon_btn("machine-modal-close", IconName::X, "Close", &p).on_click(
                    cx.listener(|this, _, _, cx| {
                        this.mesh.sharing.close_machine();
                        cx.notify();
                    }),
                ),
            );

        // As tall as its content, up to MODAL_H (or most of a smaller
        // window); past that the body scrolls between the fixed header and
        // save bar.
        let viewport = window.viewport_size().height;
        let max_h = viewport.min(px(MODAL_H / 0.92)) * 0.92;
        // Its top where a dialog of the full height would start, so it grows
        // downward (choosing Custom) without moving.
        let top = (viewport - max_h) / 2.;
        let card = v_flex()
            .debug_selector(|| "machine-dialog".into())
            .w(px(MODAL_W))
            .max_w(relative(0.94))
            .max_h(max_h)
            .overflow_hidden()
            .rounded(px(16.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .child(header)
            .child(sessions_row)
            .child(
                div()
                    .id("machine-modal-body")
                    // Its own height, shrinking (and scrolling) only when
                    // the card reaches its limit.
                    .flex_initial()
                    .min_h_0()
                    .overflow_y_scroll()
                    .child(body),
            )
            .children(save_bar.map(|bar| bar.flex_none()));
        Some(self.top_anchored(
            super::super::agents::modal_scrim("scrim-machine", radii, &p),
            card,
            top,
            cx,
        ))
    }
}

/// Arrow of a direction: up-right for what goes out to the peer, down-left
/// for what comes in from it.
pub(super) fn direction_icon(outgoing: bool) -> IconName {
    if outgoing {
        IconName::ArrowUpRight
    } else {
        IconName::ArrowDownLeft
    }
}

/// "You → peer" or "peer → you", the same in the row and the open panel.
pub(super) fn direction_label(outgoing: bool, name: &str) -> String {
    if outgoing {
        format!("You → {name}")
    } else {
        format!("{name} → you")
    }
}

/// The peer's side: what it lets this machine use. Read-only.
pub(super) fn incoming_view(peer: &PeerView, access: &PeerAccess, p: &Palette) -> Div {
    let name = peer.name.clone();
    let tip = format!("What {name} lets you use on it. Set on {name}; read-only here.");
    let title = h_flex()
        .id(SharedString::from(format!("incoming-title-{}", peer.id)))
        .gap_3()
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .font_semibold()
                .child(format!("What {name} lets you use")),
        )
        .child(div().text_xs().text_color(p.dim).child("read-only"))
        .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx));
    // A read-only value where the outgoing side has a control.
    let value = |text: String| {
        div()
            .flex_none()
            .px_2p5()
            .text_sm()
            .text_color(p.muted)
            .child(text)
    };
    let note = |text: String| subtle_text(p).child(text);
    let body = match &access.incoming {
        Some(Incoming::Granted { effective, quotas }) => {
            let full = effective.mode == access::AccessMode::Full;
            let level: u8 = match (effective.sessions, effective.filesystem, effective.shell) {
                (true, true, true) => 3,
                (true, true, false) => 2,
                (true, false, _) => 1,
                _ => 0,
            };
            const LEVELS: [&str; 4] = [
                "Models only",
                "Sessions",
                "Sessions and files",
                "Sessions, files and shell",
            ];
            let providers = effective.providers.iter().map(|pg| {
                let pid = pg.provider_id.clone();
                let quota = |model: Option<&str>| {
                    quotas.iter().find(|q| {
                        q.scope.provider_id == pid && q.scope.model_id.as_deref() == model
                    })
                };
                let model_limits: Vec<&PeerQuota> = quotas
                    .iter()
                    .filter(|q| {
                        q.scope.provider_id == pid
                            && q.scope.model_id.is_some()
                            && q.limit != QuotaLimit::Unlimited
                    })
                    .collect();
                let models_label = match &pg.models {
                    ModelSelection::All => "All models".to_string(),
                    ModelSelection::Selected { model_ids } => {
                        let n = model_ids.len();
                        format!("{n} model{}", if n == 1 { "" } else { "s" })
                    }
                };
                let models_tip = match &pg.models {
                    ModelSelection::All => None,
                    ModelSelection::Selected { model_ids } => Some(model_ids.join(", ")),
                };
                v_flex()
                    .rounded(px(10.))
                    .overflow_hidden()
                    .border_1()
                    .border_color(p.border)
                    .bg(p.card)
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("incoming-{}-{pid}", peer.id)))
                            .gap_2()
                            .px_3()
                            .py_2()
                            .child(kit::provider_icon(&pid, 16., p.text))
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_sm()
                                    .font_semibold()
                                    .child(pid.clone()),
                            )
                            .child(
                                div()
                                    .flex_none()
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child(models_label),
                            )
                            .child(div().flex_1())
                            .child(usage_meter(quota(None), p))
                            .when_some(models_tip, |el, tip| {
                                el.tooltip(move |window, cx| {
                                    kit::wrap_tip(tip.clone()).build(window, cx)
                                })
                            }),
                    )
                    // A model with a limit of its own: one dim line each.
                    .children(model_limits.into_iter().map(|q| {
                        h_flex()
                            .gap_2()
                            .px_3()
                            .py_1p5()
                            .border_t_1()
                            .border_color(kit::subtle(p).0)
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .pl(px(24.))
                                    .text_xs()
                                    .text_color(p.muted)
                                    .child(q.scope.model_id.clone().unwrap_or_default()),
                            )
                            .child(usage_meter(Some(q), p))
                    }))
            });
            v_flex()
                .gap_1()
                .child(titled_row(
                    "Access",
                    Some((
                        access_said(if full { "full" } else { "custom" }, &name, &name, false),
                        &name,
                    )),
                    value(if full { "Full access" } else { "Custom" }.into()),
                    p,
                ))
                .when(!full, |el| {
                    el.child(titled_row(
                        "Tools",
                        Some((tools_said(level, &name, false), &name)),
                        value(LEVELS[level as usize].into()),
                        p,
                    ))
                    .child(setting_row(
                        "Models",
                        if effective.providers.is_empty() {
                            value("None".into())
                        } else {
                            div()
                        },
                        p,
                    ))
                    .child(v_flex().gap_2().children(providers))
                })
        }
        Some(Incoming::Denied) => v_flex().child(note(format!(
            "Nothing. {name} has not shared anything with this machine."
        ))),
        Some(Incoming::Unavailable) | None => v_flex().child(note(if peer.online {
            format!("Could not ask {name} right now.")
        } else {
            format!("Unknown while {name} is offline.")
        })),
        Some(Incoming::Incompatible) => v_flex().child(note(format!(
            "{name} runs an older QueryMT that cannot report what it shares."
        ))),
    };
    v_flex().gap_2().child(title).child(body)
}

/// Full, said plainly, naming who may use what so it cannot be read as
/// being about the other direction.
pub(super) fn full_warning(name: &str, hostname: &str, p: &Palette) -> AnyElement {
    h_flex()
        .debug_selector(|| "full-warning".into())
        .items_start()
        .gap_1p5()
        .px_3()
        .py_2()
        .rounded(px(10.))
        .bg(p.warn.opacity(0.08))
        .border_1()
        .border_color(p.warn.opacity(0.3))
        .text_sm()
        // The icon keeps its size and sits on the first line.
        .child(
            div()
                .flex_none()
                .pt(px(2.))
                .child(kit::icon(IconName::ShieldAlert, 15., p.warn)),
        )
        // Text in a flex row only wraps in a box that may shrink.
        .child(div().flex_1().min_w_0().whitespace_normal().child(format!(
            "Full: {name} may use everything on {hostname}, including the unsandboxed shell, \
             with no limits."
        )))
        .into_any_element()
}
