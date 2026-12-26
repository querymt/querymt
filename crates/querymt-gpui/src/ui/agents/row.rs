//! One agent row of the Agents page: avatar, title, meta line, stats and the
//! start/stop, auto-start and menu controls.

use gpui_kit::assets::IconName;
use gpui_kit::component::menu::{DropdownMenu as _, PopupMenuItem};
use gpui_kit::component::{Icon, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::STATS_W;
use crate::store::{AgentConfig, ConnState};
use crate::theme::Palette;
use crate::ui::QmtApp;
use crate::ui::kit;

/// What the store says about one agent, read once per row.
struct RowView {
    state: ConnState,
    sessions: usize,
    running: usize,
    models: usize,
    version: Option<String>,
    host: Option<String>,
    peers: Option<u64>,
    is_primary: bool,
    has_issue: bool,
    live: bool,
    connected: bool,
    status: Hsla,
    websocket: bool,
}

impl RowView {
    fn read(c: &AgentConfig, store: &crate::store::AgentsStore, p: &Palette) -> Self {
        let state = store.state(&c.id);
        let rt = store.runtime(&c.id);
        let count = |keep: fn(&crate::store::SessionSummary) -> bool| {
            rt.map_or(0, |r| r.catalog.sessions.iter().filter(|s| keep(s)).count())
        };
        Self {
            sessions: count(|s| s.users_own() && s.open),
            running: count(|s| s.users_own() && s.running()),
            models: rt.map_or(0, |r| r.models_state.models.len()),
            version: rt.and_then(|r| r.connection.agent_version.clone()),
            host: rt.and_then(|r| r.mesh_state.mesh.as_ref()?.hostname.clone()),
            peers: rt.and_then(|r| r.mesh_state.mesh.as_ref().map(|m| m.peers)),
            is_primary: store.primary_agent().as_deref() == Some(c.id.as_str()),
            has_issue: store.needs_attention(&c.id).is_some(),
            live: matches!(state, ConnState::Connected | ConnState::Connecting),
            connected: state == ConnState::Connected,
            status: kit::status_color(&state, p),
            websocket: c.is_websocket(),
            state,
        }
    }
}

impl QmtApp {
    pub(super) fn agent_row(
        &self,
        c: &AgentConfig,
        first: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let v = RowView::read(c, self.store.read(cx), p);
        let (_, subtle_surface) = kit::subtle(p);
        let name_id = c.id.clone();
        kit::card_row(first, p)
            // Little room: the counts and the buttons go below the name.
            .flex_wrap()
            .id(kit::keyed("agent-row", c.id.clone()))
            .cursor_pointer()
            .hover(move |el| el.bg(subtle_surface))
            .on_click(cx.listener(move |this, _, _, cx| {
                this.agents.details = Some(name_id.clone());
                cx.notify();
            }))
            .child(row_avatar(&v, p))
            .child(
                v_flex()
                    .flex_1()
                    .min_w(kit::rpx(100.))
                    .child(row_title(c, &v, p))
                    .child(row_meta(c, &v, p, cx))
                    .when_some(row_failure(&v), |el, reason| {
                        el.child(
                            div()
                                .mt(kit::rpx(3.2))
                                .text_xs()
                                .text_color(p.warn)
                                .truncate()
                                .child(reason),
                        )
                    }),
            )
            .child(row_stats(&v, p, cx))
            .child(
                h_flex()
                    .flex_none()
                    .gap_2()
                    .pl_2()
                    // Slot kept for host-managed agents too, for alignment.
                    .child(row_auto_start(c, &v, p).map_or_else(
                        || div().flex_none().size(kit::rpx(24.)).into_any_element(),
                        IntoElement::into_any_element,
                    ))
                    .child(row_start_stop(c, &v, p, cx))
                    .child(
                        div()
                            .id(kit::keyed("agent-menu-wrap", c.id.clone()))
                            // A little apart from start/stop.
                            .ml_1()
                            .on_click(|_, _, cx| cx.stop_propagation())
                            .child(self.row_menu(c, &v, cx)),
                    ),
            )
    }

    /// The row's action menu: everything but start/stop and auto-start.
    fn row_menu(&self, c: &AgentConfig, v: &RowView, cx: &mut Context<Self>) -> impl IntoElement {
        let app = cx.entity().downgrade();
        let store_h = self.store.clone();
        let (id, config) = (c.id.clone(), c.clone());
        let host_managed = c.host_managed;
        let auto_on = c.auto_start;
        let (live, websocket) = (v.live, v.websocket);
        let developer = self.store.read(cx).prefs().developer_mode;
        kit::icon_button(
            kit::keyed("agent-menu", c.id.clone()),
            IconName::Ellipsis,
            "Agent actions",
        )
        // Same square as the start/stop button beside it.
        .size(kit::rpx(32.))
        .px_0()
        .dropdown_menu_with_anchor(Anchor::TopRight, move |menu, _, _| {
            let (a1, a2, a3, a4) = (app.clone(), app.clone(), app.clone(), store_h.clone());
            let (i1, i3, i4) = (id.clone(), id.clone(), id.clone());
            let (a5, i5) = (store_h.clone(), id.clone());
            let (a6, i6) = (app.clone(), id.clone());
            let (a7, i7) = (app.clone(), id.clone());
            let config = config.clone();
            menu.item(
                PopupMenuItem::new("Details")
                    .icon(Icon::new(IconName::Info))
                    .on_click(move |_, _, cx| {
                        let _ = a1.update(cx, |this, cx| {
                            this.agents.details = Some(i1.clone());
                            cx.notify();
                        });
                    }),
            )
            .item(
                PopupMenuItem::new("Logs…")
                    .icon(Icon::new(IconName::ScrollText))
                    .on_click(move |_, window, cx| {
                        let _ = a6.update(cx, |this, cx| this.open_agent_logs(&i6, window, cx));
                    }),
            )
            .when(developer, |m| {
                m.item(
                    PopupMenuItem::new("Debug events…")
                        .icon(Icon::new(IconName::Bug))
                        .on_click(move |_, window, cx| {
                            let _ = a7.update(cx, |this, cx| {
                                this.open_debug_events(&i7, None, window, cx)
                            });
                        }),
                )
            })
            .when(live, |m| {
                m.item(
                    PopupMenuItem::new(if websocket { "Reconnect" } else { "Restart" })
                        .icon(Icon::new(IconName::RotateCcw))
                        .on_click(move |_, _, cx| a4.update(cx, |s, cx| s.connect(&i4, cx))),
                )
            })
            .when(!host_managed, |m| {
                m.item(
                    PopupMenuItem::new(if auto_on {
                        "Disable auto-start"
                    } else {
                        "Enable auto-start"
                    })
                    .icon(Icon::new(if auto_on {
                        IconName::PowerOff
                    } else {
                        IconName::Power
                    }))
                    .on_click(move |_, _, cx| a5.update(cx, |s, cx| s.toggle_auto_start(&i5, cx))),
                )
                .item(
                    PopupMenuItem::new("Edit…")
                        .icon(Icon::new(IconName::Pencil))
                        .on_click(move |_, window, cx| {
                            let _ = a2
                                .update(cx, |this, cx| this.open_edit_dialog(&config, window, cx));
                        }),
                )
                .separator()
                .item(
                    PopupMenuItem::new("Delete…")
                        .icon(Icon::new(IconName::Trash))
                        .danger()
                        .on_click(move |_, _, cx| {
                            let _ = a3.update(cx, |this, cx| {
                                this.agents.confirm_delete = Some(i3.clone());
                                cx.notify();
                            });
                        }),
                )
            })
        })
    }
}

/// Object icon with the connection state in its corner.
fn row_avatar(v: &RowView, p: &Palette) -> impl IntoElement {
    kit::icon_tile(
        if v.websocket {
            IconName::Globe
        } else {
            IconName::Terminal
        },
        v.connected,
        p,
    )
    .child(
        div()
            .absolute()
            .right(kit::rpx(-3.))
            .bottom(kit::rpx(-3.))
            .size(kit::rpx(12.))
            .rounded_full()
            .bg(p.card)
            .flex()
            .items_center()
            .justify_center()
            .child(kit::dot(v.status)),
    )
}

fn row_title(c: &AgentConfig, v: &RowView, p: &Palette) -> impl IntoElement {
    h_flex()
        .gap_2()
        .min_w_0()
        .child(
            div()
                .text_size(kit::rpx(13.4))
                .font_semibold()
                .truncate()
                .child(c.name.clone()),
        )
        .child(kit::tone_chip(kit::state_label(&v.state), v.status))
        .when(v.is_primary && v.connected, |el| {
            el.child(kit::tone_chip("default", p.accent))
        })
        .when(c.host_managed, |el| el.child(kit::chip("host managed", p)))
        .when(v.has_issue, |el| {
            el.child(kit::icon_tone_chip(
                IconName::TriangleAlert,
                "Issue",
                p.warn,
            ))
        })
}

fn row_meta(c: &AgentConfig, v: &RowView, p: &Palette, cx: &App) -> impl IntoElement {
    h_flex()
        .mt(kit::rpx(3.2))
        .gap_1p5()
        .min_w_0()
        .text_xs()
        .text_color(p.muted)
        .child(
            div()
                .font_family(kit::mono_family(cx))
                .truncate()
                .child(c.endpoint_label()),
        )
        .when_some(v.host.clone(), |el, h| {
            el.child("·").child(format!("on {h}"))
        })
        .when_some(v.version.clone(), |el, ver| {
            el.child("·").child(
                div()
                    .font_family(kit::mono_family(cx))
                    .child(format!("v{ver}")),
            )
        })
}

/// Why the connection failed, shown under the meta line.
fn row_failure(v: &RowView) -> Option<String> {
    match &v.state {
        ConnState::Failed(reason) => Some(reason.clone()),
        _ => None,
    }
}

/// Fixed width whether or not the agent is connected, so the action icons of
/// every row line up.
fn row_stats(v: &RowView, p: &Palette, cx: &App) -> impl IntoElement {
    let stat = |value: String, label: &'static str, color: Hsla| {
        v_flex()
            .w(kit::rpx(60.))
            .items_end()
            .child(
                div()
                    .font_family(kit::mono_family(cx))
                    .text_sm()
                    .font_semibold()
                    .text_color(color)
                    .child(value),
            )
            .child(div().text_xs().text_color(p.muted).child(label))
    };
    h_flex()
        .flex_none()
        .w(kit::rpx(STATS_W))
        .justify_end()
        .gap_1()
        .when(v.connected, |el| {
            el.child(stat(v.sessions.to_string(), "open", p.text))
                .child(stat(
                    v.running.to_string(),
                    "running",
                    if v.running > 0 { p.success } else { p.text },
                ))
                .child(stat(v.models.to_string(), "models", p.text))
                .when_some(v.peers, |el, n| {
                    el.child(stat(n.to_string(), "peers", p.text))
                })
        })
}

/// The visible start/stop (connect/disconnect) button.
fn row_start_stop(
    c: &AgentConfig,
    v: &RowView,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> impl IntoElement {
    let toggle_id = c.id.clone();
    let (live, websocket) = (v.live, v.websocket);
    kit::flat_icon_btn(
        kit::keyed("toggle", c.id.clone()),
        if live {
            IconName::Square
        } else {
            IconName::Play
        },
        match (live, websocket) {
            (true, true) => "Disconnect",
            (true, false) => "Stop",
            (false, true) => "Connect",
            (false, false) => "Start",
        },
        p,
    )
    .on_click(cx.listener(move |this, _, _, cx| {
        cx.stop_propagation();
        this.store.update(cx, |s, cx| {
            if live {
                s.disconnect(&toggle_id, cx)
            } else {
                s.connect(&toggle_id, cx)
            }
        })
    }))
}

/// Auto-start state at a glance; it is changed from the menu.
fn row_auto_start(c: &AgentConfig, v: &RowView, p: &Palette) -> Option<impl IntoElement> {
    (!c.host_managed).then(|| {
        let on = c.auto_start;
        let tip = match (on, v.websocket) {
            (true, true) => "Auto-start on: connects when the app starts",
            (true, false) => "Auto-start on: starts when the app starts",
            (false, _) => "Auto-start off",
        };
        div()
            .id(kit::keyed("auto-state", c.id.clone()))
            .flex_none()
            .size(kit::rpx(24.))
            .flex()
            .items_center()
            .justify_center()
            .child(kit::icon(
                if on {
                    IconName::Power
                } else {
                    IconName::PowerOff
                },
                15.,
                if on { p.success } else { p.dim },
            ))
            .tooltip(move |window, cx| kit::wrap_tip(tip).build(window, cx))
    })
}
