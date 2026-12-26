//! The details sheet of an agent: connection, runtime, capabilities and a log
//! summary.

use gpui_kit::assets::IconName;
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use crate::store::agent_log::{Level, clock};
use crate::store::{AgentConfig, ConnState, Endpoint, MeshStatus};
use crate::theme::Palette;
use crate::ui::QmtApp;
use crate::ui::kit;

/// The log of an agent, summed up: the sheet opens the full log elsewhere.
struct LogSummary {
    total: usize,
    errors: usize,
    warnings: usize,
    last: Option<(f64, String)>,
}

/// What the store says about the agent, read once per render.
struct DetailsView {
    config: AgentConfig,
    state: ConnState,
    sessions: usize,
    open: usize,
    control: Option<u64>,
    transports: Vec<String>,
    features: Vec<String>,
    methods: usize,
    log: LogSummary,
    mesh: Option<MeshStatus>,
    pid: Option<u32>,
    title: Option<String>,
    version: Option<String>,
}

impl DetailsView {
    fn read(id: &str, store: &crate::store::AgentsStore) -> Option<Self> {
        let config = store.config(id).cloned()?;
        let rt = store.runtime(id);
        let log = rt.map_or(
            LogSummary {
                total: 0,
                errors: 0,
                warnings: 0,
                last: None,
            },
            |r| {
                let entries = r.connection.log.entries();
                let count = |level| entries.iter().filter(|e| e.level == level).count();
                LogSummary {
                    total: entries.len(),
                    errors: count(Level::Error),
                    warnings: count(Level::Warn),
                    last: entries.back().map(|e| (e.at_ms, e.text.clone())),
                }
            },
        );
        Some(Self {
            state: store.state(id),
            sessions: rt.map_or(0, |r| r.catalog.sessions.len()),
            open: rt.map_or(0, |r| {
                r.catalog
                    .sessions
                    .iter()
                    .filter(|s| s.users_own() && s.open)
                    .count()
            }),
            control: rt.and_then(|r| r.control_version()),
            transports: rt
                .map(|r| r.capability_flags("transport"))
                .unwrap_or_default(),
            features: rt
                .map(|r| r.capability_flags("features"))
                .unwrap_or_default(),
            methods: rt.map_or(0, |r| r.method_count()),
            log,
            mesh: rt.and_then(|r| r.mesh_state.mesh.clone()),
            pid: rt.and_then(|r| r.connection.pid),
            title: rt.and_then(|r| r.connection.agent_title.clone()),
            version: rt.and_then(|r| r.connection.agent_version.clone()),
            config,
        })
    }
}

impl QmtApp {
    pub(super) fn render_details(
        &self,
        id: &str,
        scrim: Stateful<Div>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(v) = DetailsView::read(id, self.store.read(cx)) else {
            return div().into_any_element();
        };
        let developer = self.store.read(cx).prefs().developer_mode;
        let panel = v_flex()
            .id("details-panel")
            // Centred like the other modals; tall content scrolls in the body.
            .w(kit::rpx(600.))
            .max_w(relative(0.92))
            .h(relative(0.86))
            .max_h(kit::rpx(900.))
            .rounded(kit::rpx(16.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(details_header(&v, p, cx))
            .child(
                details_body(&v, developer, p, cx)
                    .map(|el| self.smooth_scroll.region("agent-details", el)),
            );

        scrim
            .flex()
            .items_center()
            .justify_center()
            .on_click(cx.listener(|this, _, _, cx| {
                this.agents.details = None;
                cx.notify();
            }))
            .child(panel)
            .into_any_element()
    }
}

fn details_header(v: &DetailsView, p: &Palette, cx: &mut Context<QmtApp>) -> impl IntoElement {
    let c = &v.config;
    let refresh_id = c.id.clone();
    h_flex()
        .gap_3()
        .p_4()
        .border_b_1()
        .border_color(p.border)
        .child(kit::dot(kit::status_color(&v.state, p)))
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .child(
                    div()
                        .text_lg()
                        .font_semibold()
                        .truncate()
                        .child(c.name.clone()),
                )
                .child(div().text_xs().text_color(p.dim).child(c.transport_label())),
        )
        .child(
            kit::icon_button(
                "details-refresh",
                IconName::RefreshCw,
                "Refresh capabilities",
            )
            .on_click(cx.listener(move |this, _, _, cx| {
                this.store.update(cx, |s, cx| s.refresh(&refresh_id, cx))
            })),
        )
        .child(
            kit::icon_button("details-close", IconName::X, "Close").on_click(cx.listener(
                |this, _, _, cx| {
                    this.agents.details = None;
                    cx.notify();
                },
            )),
        )
}

/// The scrolling body: stats, a failure notice and the three sections.
fn details_body(
    v: &DetailsView,
    developer: bool,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> Stateful<Div> {
    v_flex()
        .id("details-body")
        .flex_1()
        .min_h_0()
        .overflow_y_scroll()
        .p_4()
        .gap_3()
        .child(details_stats(v, p))
        .when_some(
            match &v.state {
                ConnState::Failed(r) => Some(r.clone()),
                _ => None,
            },
            |el, reason| {
                el.child(
                    h_flex()
                        .gap_2()
                        .p_3()
                        .rounded(kit::rpx(10.))
                        .bg(p.warn.opacity(0.1))
                        .text_sm()
                        .child(kit::icon(IconName::TriangleAlert, 15., p.warn))
                        .child(div().flex_1().min_w_0().child(reason)),
                )
            },
        )
        .child(details_section(
            "Runtime",
            "How this app reaches the agent.",
            p,
        ))
        .child(details_runtime(v, p, cx))
        .child(details_section(
            "Capabilities",
            "Transports and product features reported by the agent.",
            p,
        ))
        .child(details_capabilities(v, p, cx))
        .child(details_section(
            "Log",
            "What the agent and this app reported.",
            p,
        ))
        .child(details_log(v, developer, p, cx))
}

fn details_stats(v: &DetailsView, p: &Palette) -> impl IntoElement {
    let tone = |ok: bool| if ok { p.success } else { p.status_muted };
    h_flex()
        .gap_2()
        .child(kit::stat_card(
            "Connection",
            kit::state_label(&v.state),
            kit::status_color(&v.state, p),
            p,
        ))
        .child(kit::stat_card(
            "Sessions",
            format!("{} / {}", v.open, v.sessions),
            p.text,
            p,
        ))
        .child(kit::stat_card(
            "Control API",
            v.control.map_or("—".into(), |c| format!("v{c}")),
            tone(v.control.is_some()),
            p,
        ))
}

fn details_section(title: &'static str, desc: &'static str, p: &Palette) -> impl IntoElement {
    v_flex()
        .pt_2()
        .child(div().font_semibold().child(title))
        .child(div().text_xs().text_color(p.dim).child(desc))
}

/// One label/value line of a section.
fn details_row(
    label: &'static str,
    value: String,
    mono: bool,
    p: &Palette,
    cx: &App,
) -> impl IntoElement {
    h_flex()
        .gap_4()
        .py_1p5()
        .child(
            div()
                .w(kit::rpx(120.))
                .flex_none()
                .text_sm()
                .text_color(p.dim)
                .child(label),
        )
        .child(
            div()
                .flex_1()
                .min_w_0()
                .text_sm()
                .truncate()
                .when(mono, |el| el.font_family(kit::mono_family(cx)))
                .child(value),
        )
}

fn details_runtime(v: &DetailsView, p: &Palette, cx: &App) -> impl IntoElement {
    let c = &v.config;
    let row = |label, value, mono| details_row(label, value, mono, p, cx);
    v_flex()
        .child(row("Endpoint", c.endpoint_label(), true))
        .when(c.is_websocket(), |el| {
            el.child(row(
                "ACP URL",
                match &c.endpoint {
                    Endpoint::WebSocket { address, secure } => {
                        format!("{}://{address}/acp/ws", if *secure { "wss" } else { "ws" })
                    }
                    _ => String::new(),
                },
                true,
            ))
        })
        .when_some(v.pid, |el, pid| {
            el.child(row("Process ID", pid.to_string(), true))
        })
        .child(row("Agent", v.title.clone().unwrap_or("—".into()), false))
        .child(row(
            "Version",
            v.version.clone().unwrap_or("—".into()),
            true,
        ))
        .child(row(
            "Auto-start",
            if c.auto_start {
                "On".into()
            } else {
                "Off".into()
            },
            false,
        ))
        .when_some(v.mesh.clone(), |el, m| {
            el.child(row("Mesh host", m.hostname.unwrap_or("—".into()), false))
                .child(row(
                    "Mesh peers",
                    format!("{} via {}", m.peers, m.transport.unwrap_or("?".into())),
                    false,
                ))
        })
}

fn details_capabilities(v: &DetailsView, p: &Palette, cx: &App) -> AnyElement {
    if v.control.is_none() {
        return div()
            .text_sm()
            .text_color(p.dim)
            .child("Not loaded. Connect the agent to read its capabilities.")
            .into_any_element();
    }
    let chips = |items: &[String]| {
        h_flex()
            .flex_wrap()
            .gap_1()
            .children(items.iter().map(|t| kit::chip(t.clone(), p)))
    };
    let labelled = |label: &'static str, items: &[String]| {
        h_flex()
            .gap_3()
            .items_start()
            .child(
                div()
                    .w(kit::rpx(120.))
                    .flex_none()
                    .text_sm()
                    .text_color(p.dim)
                    .child(label),
            )
            .child(chips(items))
    };
    v_flex()
        .gap_2()
        .child(labelled("Transport", &v.transports))
        .child(labelled("Features", &v.features))
        .child(details_row("Methods", v.methods.to_string(), false, p, cx))
        .into_any_element()
}

/// Counts of the log lines and its last line, with the buttons that open the
/// full log (and the raw events in developer mode).
fn details_log(
    v: &DetailsView,
    developer: bool,
    p: &Palette,
    cx: &mut Context<QmtApp>,
) -> impl IntoElement {
    let LogSummary {
        total,
        errors,
        warnings,
        last,
    } = &v.log;
    let (total, errors, warnings) = (*total, *errors, *warnings);
    let mut counts = vec![format!(
        "{} {}",
        kit::short_num(total as u64),
        if total == 1 { "line" } else { "lines" }
    )];
    if errors > 0 {
        counts.push(format!(
            "{errors} {}",
            if errors == 1 { "error" } else { "errors" }
        ));
    }
    if warnings > 0 {
        counts.push(format!(
            "{warnings} {}",
            if warnings == 1 { "warning" } else { "warnings" }
        ));
    }
    let open_id = v.config.id.clone();
    let events_id = v.config.id.clone();
    h_flex()
        .gap_3()
        .child(
            v_flex()
                .flex_1()
                .min_w_0()
                .gap_0p5()
                .child(
                    div()
                        .text_sm()
                        .text_color(if errors > 0 { p.danger } else { p.text })
                        .child(counts.join(" · ")),
                )
                .child(
                    div()
                        .text_xs()
                        .font_family(kit::mono_family(cx))
                        .text_color(p.dim)
                        .truncate()
                        .child(last.as_ref().map_or_else(
                            || "No log lines yet.".to_string(),
                            |(at_ms, text)| format!("{} {text}", clock(*at_ms)),
                        )),
                ),
        )
        .child(
            kit::flat_btn("details-open-logs", true, true, p)
                .debug_selector(|| "details-open-logs".into())
                .child(kit::icon(IconName::ScrollText, 14., p.text))
                .child("Open logs…")
                .on_click(cx.listener(move |this, _, window, cx| {
                    this.open_agent_logs(&open_id, window, cx)
                })),
        )
        .when(developer, |el| {
            el.child(
                kit::flat_btn("details-open-events", true, true, p)
                    .debug_selector(|| "details-open-events".into())
                    .child(kit::icon(IconName::Bug, 14., p.text))
                    .child("Debug events…")
                    .on_click(cx.listener(move |this, _, window, cx| {
                        this.open_debug_events(&events_id, None, window, cx)
                    })),
            )
        })
}
