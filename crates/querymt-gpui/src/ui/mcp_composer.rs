//! The composer's MCP pieces (`attach-session-mcp-servers`, spec
//! `desktop-mcp-servers`, design D10, task 6.6): the MCP section of the `+`
//! menu and the row of chips above the file strip.
//!
//! The task: choose which MCP servers a session has, and see at a glance
//! whether each one works. The servers are the user's saved ones and the
//! agent's connectors (its OAuth servers), in one list by name in the picker.
//! The `+` menu is where files are added, so the saved servers sit there as
//! checkable items, directly after "Attach files"; connectors are not listed
//! there (review of 6.7). "Add MCP server…" opens the picker of saved servers
//! and connectors (with "New server…" for the form); a connector the
//! session's profile already provides is shown there as attached, "from
//! profile": it cannot be detached, only turned off (task group 9). The list
//! itself is managed in Settings → Connectors, not from the menu. The chips
//! are the state: one per server of the selection, with
//! its state in words (pending, connecting, connected with its tool count,
//! unavailable with the agent's reason, disconnected, secrets unavailable,
//! deleted, attached by another client). A chip that can be put right says so
//! with a "Retry" (or "Edit" for secrets), and a chip the user owns has a
//! remove control. Servers another client attached have no remove control.
//!
//! Both surfaces that have a composer implement [`McpHost`]: the start page
//! (its selection is the next session's) and a session pane (the open
//! session's). The section and the chips are hidden when the agent cannot
//! replace servers and in the browser build, and disabled with their reason
//! for a session on another node, a read-only session and a disconnected
//! agent.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::{self, flat_btn};
use super::mcp_servers::{
    open_add_form, open_edit_dialog, open_picker, replace_prompt, request_selection,
};
use super::start::AttachmentHost;
use crate::session::open::SessionKey;
use crate::store::AgentsStore;
use crate::store::mcp_notice::SkippedKind;
use crate::store::mcp_session::{ChipState, McpAvailability, McpChip};
use crate::theme::Palette;

/// What a composer's MCP selection belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum McpTarget {
    /// The open session.
    Session(SessionKey),
    /// The next session, started from this agent's start page.
    Launch(String),
}

impl McpTarget {
    /// The agent the selection is sent to.
    pub(super) fn agent(&self) -> &str {
        match self {
            Self::Session(key) => key.agent.as_str(),
            Self::Launch(agent) => agent,
        }
    }

    /// The servers (ids) selected now: the session's, or the next one's.
    pub(super) fn selection(&self, store: &AgentsStore) -> Vec<String> {
        match self {
            Self::Session(key) => store.mcp_selection(key),
            Self::Launch(agent) => store.launch_mcp(agent),
        }
    }
}

/// A surface with a composer that attaches MCP servers: the start page, a
/// session pane. The menu and the chips read and change the selection through
/// the store; the host only says whose selection it is.
pub(super) trait McpHost: AttachmentHost {
    fn mcp_store(&self) -> &Entity<AgentsStore>;

    /// Whose selection the composer shows; `None` when there is nothing to
    /// attach to (no agent, no open session).
    fn mcp_target(&self, cx: &App) -> Option<McpTarget>;
}

// ---------------------------------------------------------------------------
// The `+` menu's section

/// One saved server in the menu. Connectors are not listed here (review of
/// 6.7): the "Add MCP server…" picker is where they are found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct MenuServer {
    pub(super) id: String,
    pub(super) name: String,
    pub(super) checked: bool,
}

/// What the `+` menu shows of MCP servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum McpSection {
    /// No MCP items at all.
    Hidden,
    /// The items, disabled with `reason` when there is one. The browser
    /// build never makes one (`menu_section`).
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "not used by the web build")
    )]
    Shown {
        reason: Option<&'static str>,
        servers: Vec<MenuServer>,
    },
}

/// The MCP entries of the menu, in order, directly after "Attach files"
/// (no separator, no group label, no "Manage" item: the review of task
/// 6.7). The menu is built from exactly these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum McpEntry {
    /// Why the items below are disabled.
    Reason(&'static str),
    Server {
        server: MenuServer,
        disabled: bool,
    },
    Add {
        disabled: bool,
    },
}

/// The entries of `section`. "Show tools" (the session tools sheet,
/// `session_tools::add_menu_entry`) follows them for a session target only;
/// it depends on the inventory method, not on replacing servers, so it is
/// not part of the section.
pub(super) fn entries(section: &McpSection) -> Vec<McpEntry> {
    let McpSection::Shown { reason, servers } = section else {
        return Vec::new();
    };
    let disabled = reason.is_some();
    let mut entries: Vec<McpEntry> = reason.map(McpEntry::Reason).into_iter().collect();
    entries.extend(servers.iter().map(|server| McpEntry::Server {
        server: server.clone(),
        disabled,
    }));
    entries.push(McpEntry::Add { disabled });
    entries
}

/// The MCP section for `host`'s composer, read when the menu opens. The
/// browser has no credential store to keep servers in: no section.
#[cfg(target_family = "wasm")]
pub(super) fn menu_section<T: McpHost>(_: &T, _: &App) -> McpSection {
    McpSection::Hidden
}

#[cfg(not(target_family = "wasm"))]
pub(super) fn menu_section<T: McpHost>(host: &T, cx: &App) -> McpSection {
    let Some(target) = host.mcp_target(cx) else {
        return McpSection::Hidden;
    };
    let store = host.mcp_store().read(cx);
    let availability = match &target {
        McpTarget::Session(key) => store.mcp_availability(key, cx),
        McpTarget::Launch(agent) => store.launch_mcp_availability(agent),
    };
    let (selection, agent) = (target.selection(store), target.agent());
    let reason = match availability {
        McpAvailability::Hidden => return McpSection::Hidden,
        McpAvailability::Disabled(reason) => Some(reason),
        McpAvailability::Enabled => None,
    };
    McpSection::Shown {
        reason,
        servers: store
            .mcp_choices(agent)
            .into_iter()
            .filter(|c| c.connector.is_none())
            .map(|c| MenuServer {
                checked: selection.contains(&c.id),
                id: c.id,
                name: c.name,
            })
            .collect(),
    }
}

/// Add the MCP entries of `section` to `menu`.
pub(super) fn add_menu_entries<T: McpHost>(
    mut menu: gpui_kit::component::menu::PopupMenu,
    section: &McpSection,
    host: &WeakEntity<T>,
) -> gpui_kit::component::menu::PopupMenu {
    use gpui_kit::component::menu::PopupMenuItem;
    for entry in entries(section) {
        menu = match entry {
            McpEntry::Reason(reason) => menu.label(reason),
            McpEntry::Server { server, disabled } => {
                let host = host.clone();
                let id = server.id.clone();
                menu.item(
                    PopupMenuItem::new(server.name.clone())
                        .checked(server.checked)
                        .disabled(disabled)
                        .on_click(move |_, window, cx| {
                            let _ = host.update(cx, |host, cx| toggle(host, &id, window, cx));
                        }),
                )
            }
            McpEntry::Add { disabled } => {
                let host = host.clone();
                menu.item(
                    PopupMenuItem::new("Add MCP server…")
                        .icon(gpui_kit::component::Icon::new(IconName::Plus))
                        .disabled(disabled)
                        .on_click(move |_, window, cx| {
                            let _ = host.update(cx, |host, cx| add_server(host, window, cx));
                        }),
                )
            }
        };
    }
    menu
}

/// Check or uncheck saved server `id` for the composer's selection.
fn toggle<T: McpHost>(host: &mut T, id: &str, window: &mut Window, cx: &mut Context<T>) {
    let store = host.mcp_store().clone();
    match host.mcp_target(cx) {
        Some(McpTarget::Session(key)) => {
            let selection = store.read(cx).mcp_selection_toggled(&key, id);
            request_selection(store, key, selection, false, window, cx);
        }
        Some(McpTarget::Launch(_)) => store.update(cx, |s, cx| s.toggle_launch_mcp(id, cx)),
        None => {}
    }
}

/// "Add MCP server…": the picker of the saved servers and connectors, or
/// the form for a new one when there are none. Either attaches to the
/// composer's session, or selects for the next one.
fn add_server<T: McpHost>(host: &mut T, window: &mut Window, cx: &mut Context<T>) {
    let store = host.mcp_store().clone();
    let target = host.mcp_target(cx);
    let any = target
        .as_ref()
        .is_some_and(|target| !store.read(cx).mcp_choices(target.agent()).is_empty());
    match target {
        Some(target) if any => {
            open_picker(store, target, window, cx);
        }
        target => {
            open_add_form(store, target.as_ref(), window, cx);
        }
    }
}

// ---------------------------------------------------------------------------
// The chips

/// What the chip row shows.
struct ChipRow {
    chips: Vec<McpChip>,
    /// The agent's error for the last change.
    error: Option<String>,
    /// The waiting change would remove these servers of another client and
    /// waits for the user to agree.
    held: Option<Vec<String>>,
    /// Chips can be changed now.
    enabled: bool,
    /// What a [`ChipState::Pending`] chip waits for.
    pending: &'static str,
}

fn chip_row_of<T: McpHost>(host: &T, cx: &App) -> Option<ChipRow> {
    if cfg!(target_family = "wasm") {
        return None;
    }
    let target = host.mcp_target(cx)?;
    let store = host.mcp_store().read(cx);
    let row = match target {
        McpTarget::Session(key) => {
            let availability = store.mcp_availability(&key, cx);
            if availability == McpAvailability::Hidden {
                return None;
            }
            ChipRow {
                chips: store.mcp_chips(&key),
                error: store.mcp_error(&key).map(str::to_owned),
                held: store.mcp_held(&key).map(<[String]>::to_vec),
                enabled: availability == McpAvailability::Enabled,
                pending: "applies after the turn",
            }
        }
        McpTarget::Launch(agent) => {
            if store.launch_mcp_availability(&agent) == McpAvailability::Hidden {
                return None;
            }
            let chips = store
                .launch_mcp(&agent)
                .into_iter()
                .filter_map(|id| {
                    store.mcp_name(&agent, &id).map(|name| McpChip {
                        id: Some(id),
                        name,
                        state: ChipState::Pending,
                    })
                })
                .collect();
            ChipRow {
                chips,
                error: None,
                held: None,
                enabled: true,
                pending: "starts with the session",
            }
        }
    };
    (!row.chips.is_empty() || row.error.is_some() || row.held.is_some()).then_some(row)
}

/// The words a chip shows for its state.
pub(super) fn state_label(state: &ChipState, pending: &str) -> String {
    match state {
        ChipState::Pending => pending.to_owned(),
        ChipState::Connecting => "connecting…".into(),
        ChipState::Connected { tools: 1 } => "connected · 1 tool".into(),
        ChipState::Connected { tools } => format!("connected · {tools} tools"),
        ChipState::LeftOut => "tools left out by the agent's settings".into(),
        ChipState::Skipped {
            kind: SkippedKind::UnsupportedRemote,
            ..
        } => "not available for remote sessions".into(),
        ChipState::Skipped {
            error: Some(error), ..
        } => format!("unavailable: {error}"),
        ChipState::Skipped {
            kind: SkippedKind::ConnectFailed,
            error: None,
        } => "unavailable".into(),
        ChipState::Skipped { .. } => "needs sign-in".into(),
        ChipState::Disconnected => "disconnected".into(),
        ChipState::SecretsUnavailable(_) => "secrets unavailable".into(),
        ChipState::Missing => "deleted".into(),
        ChipState::Elsewhere => "attached by another client".into(),
        ChipState::Unconfirmed => "state unknown".into(),
    }
}

/// Whether the state is a problem the chip's text should stand out for.
fn is_problem(state: &ChipState) -> bool {
    matches!(
        state,
        ChipState::Skipped { .. }
            | ChipState::LeftOut
            | ChipState::Disconnected
            | ChipState::SecretsUnavailable(_)
            | ChipState::Missing
            | ChipState::Unconfirmed
    )
}

/// The row of MCP chips above the file strip, with the agent's error and a
/// change held for the user's agreement under it; `None` when there is
/// nothing to show.
pub(super) fn chip_row<T: McpHost>(
    host: &T,
    p: &Palette,
    cx: &mut Context<T>,
) -> Option<gpui_kit::Div> {
    let row = chip_row_of(host, cx)?;
    let ChipRow {
        chips,
        error,
        held,
        enabled,
        pending,
    } = row;
    let chips: Vec<AnyElement> = chips
        .into_iter()
        .map(|chip| render_chip(chip, enabled, pending, p, cx))
        .collect();
    Some(
        gpui_kit::component::v_flex()
            .gap_1()
            .px_1()
            .child(
                h_flex()
                    .flex_wrap()
                    .items_center()
                    .gap_1p5()
                    .children(chips),
            )
            .children(error.map(|error| {
                h_flex()
                    .id("mcp-error")
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(p.warn)
                    .child(kit::icon(IconName::CircleAlert, 13., p.warn))
                    .child(div().min_w_0().truncate().child(error))
                    .child(
                        kit::icon_button("mcp-error-dismiss", IconName::X, "Dismiss")
                            .xsmall()
                            .on_click(cx.listener(|this: &mut T, _, _, cx| {
                                dismiss_error(this, cx);
                            })),
                    )
            }))
            .children(held.map(|names| {
                let (_, body) = replace_prompt(&names);
                h_flex()
                    .id("mcp-held")
                    .debug_selector(|| "mcp-held".into())
                    .gap_1p5()
                    .items_center()
                    .text_xs()
                    .text_color(p.warn)
                    .child(kit::icon(IconName::CircleAlert, 13., p.warn))
                    .child(div().min_w_0().truncate().child(body))
                    .child(
                        flat_btn("mcp-held-replace", true, true, p)
                            .debug_selector(|| "mcp-held-replace".into())
                            .child("Replace")
                            .on_click(cx.listener(|this: &mut T, _, _, cx| {
                                answer_held(this, true, cx);
                            })),
                    )
                    .child(
                        flat_btn("mcp-held-keep", true, true, p)
                            .debug_selector(|| "mcp-held-keep".into())
                            .child("Keep theirs")
                            .on_click(cx.listener(|this: &mut T, _, _, cx| {
                                answer_held(this, false, cx);
                            })),
                    )
            })),
    )
}

/// The user's answer to a change held because it removes servers of
/// another client: send it (`replace`), or drop it.
fn answer_held<T: McpHost>(host: &mut T, replace: bool, cx: &mut Context<T>) {
    if let Some(McpTarget::Session(key)) = host.mcp_target(cx) {
        host.mcp_store().update(cx, |s, cx| {
            if replace {
                s.confirm_held_mcp(&key, cx);
            } else {
                s.drop_held_mcp(&key, cx);
            }
        });
    }
}

fn render_chip<T: McpHost>(
    chip: McpChip,
    enabled: bool,
    pending: &'static str,
    p: &Palette,
    cx: &mut Context<T>,
) -> AnyElement {
    let label = state_label(&chip.state, pending);
    let tone = if is_problem(&chip.state) {
        p.warn
    } else {
        p.muted
    };
    let name = chip.name.clone();
    let retryable = enabled && chip.retryable();
    let editable = enabled && matches!(chip.state, ChipState::SecretsUnavailable(_));
    let removable = enabled && chip.removable();
    let selector = format!("mcp-chip-{name}");
    let tip = label.clone();
    h_flex()
        .id(kit::keyed("mcp-chip", name.clone()))
        .debug_selector(move || selector)
        .gap_1p5()
        .items_center()
        .pl_2()
        .pr_1()
        .py_0p5()
        .rounded_lg()
        .bg(p.card)
        .text_xs()
        .child(kit::icon(IconName::Plug, 13., p.muted))
        .child(
            div()
                .max_w_40()
                .truncate()
                .font_medium()
                .child(name.clone()),
        )
        .child(
            div()
                .id(kit::keyed("mcp-chip-state", name.clone()))
                .max_w_72()
                .truncate()
                .text_color(tone)
                .child(label)
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx)),
        )
        .when(retryable, |el| {
            let selector = format!("mcp-chip-retry-{name}");
            el.child(
                flat_btn(kit::keyed("mcp-chip-retry", name.clone()), true, true, p)
                    .debug_selector(move || selector)
                    .child("Retry")
                    .on_click(cx.listener(|this: &mut T, _, window, cx| {
                        retry(this, window, cx);
                    })),
            )
        })
        .when(editable, |el| {
            let (id, selector) = (chip.id.clone(), format!("mcp-chip-edit-{name}"));
            el.child(
                flat_btn(kit::keyed("mcp-chip-edit", name.clone()), true, true, p)
                    .debug_selector(move || selector)
                    .child("Edit…")
                    .on_click(cx.listener(move |this: &mut T, _, window, cx| {
                        if let Some(id) = id.clone() {
                            edit(this, id, window, cx);
                        }
                    })),
            )
        })
        .when(removable, |el| {
            let (id, selector) = (chip.id.clone(), format!("mcp-chip-remove-{name}"));
            el.child(
                kit::icon_button(
                    kit::keyed("mcp-chip-remove", name.clone()),
                    IconName::X,
                    format!("Detach {name}"),
                )
                .xsmall()
                .debug_selector(move || selector)
                .on_click(cx.listener(move |this: &mut T, _, window, cx| {
                    if let Some(id) = id.clone() {
                        toggle(this, &id, window, cx);
                    }
                })),
            )
        })
        .into_any_element()
}

/// A chip's "Retry": the session's list, sent again.
fn retry<T: McpHost>(host: &mut T, window: &mut Window, cx: &mut Context<T>) {
    if let Some(McpTarget::Session(key)) = host.mcp_target(cx) {
        let store = host.mcp_store().clone();
        let selection = store.read(cx).mcp_selection(&key);
        request_selection(store, key, selection, true, window, cx);
    }
}

fn edit<T: McpHost>(host: &mut T, id: String, window: &mut Window, cx: &mut Context<T>) {
    open_edit_dialog(host.mcp_store().clone(), id, window, cx);
}

fn dismiss_error<T: McpHost>(host: &mut T, cx: &mut Context<T>) {
    if let Some(McpTarget::Session(key)) = host.mcp_target(cx) {
        host.mcp_store()
            .update(cx, |s, cx| s.dismiss_mcp_error(&key, cx));
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::rc::Rc;

    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::{Value, json};

    use super::{McpEntry, McpSection, MenuServer, entries, menu_section, state_label};
    use crate::rpc::RpcClient;
    use crate::session::open::SessionKey;
    use crate::store::mcp_secrets::testing;
    use crate::store::mcp_servers::McpForm;
    use crate::store::mcp_session::{
        ChipState, REASON_DISCONNECTED, REASON_READ_ONLY, REASON_REMOTE,
    };
    use crate::store::{AgentsStore, ConnState, RemoteOwner, SessionSummary};
    use crate::ui::{Page, QmtApp};

    /// What the agent and the session are like.
    pub(crate) struct Setup {
        /// The agent reports `features.session_mcp_replace`.
        pub(crate) feature: bool,
        pub(crate) read_only: bool,
        pub(crate) remote: bool,
        pub(crate) connected: bool,
    }

    impl Setup {
        pub(crate) fn works() -> Self {
            Self {
                feature: true,
                read_only: false,
                remote: false,
                connected: true,
            }
        }
    }

    pub(crate) struct Rig {
        pub(crate) handle: gpui_kit::AnyWindowHandle,
        pub(crate) app: gpui_kit::Entity<QmtApp>,
        pub(crate) store: gpui_kit::Entity<AgentsStore>,
        pub(crate) rpc: Rc<RpcClient>,
        requests: async_channel::Receiver<String>,
        pub(crate) docs: String,
        pub(crate) key: SessionKey,
    }

    /// The main window on session `s` with saved server `docs` attached.
    pub(crate) fn rig(cx: &mut gpui_kit::TestAppContext, setup: Setup) -> Rig {
        testing::install_mock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let rt = store.runtime_mut_for_test("test-agent");
        rt.connection.capabilities = Some(json!({
            "methods": ["querymt/session/tools"],
            "features": { "session_mcp_replace": setup.feature },
        }));
        if !setup.connected {
            rt.connection.state = ConnState::Idle;
        }
        if setup.remote {
            rt.catalog.sessions = vec![SessionSummary {
                agent_id: "test-agent".into(),
                id: "s".into(),
                remote: Some(RemoteOwner {
                    node_id: "peer-a-id".into(),
                    label: Some("peer-a".into()),
                    connected: true,
                }),
                ..Default::default()
            }];
        }
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let mut view = crate::session::SessionView::new("test-agent", "s", "/w", "S");
        if setup.read_only {
            view.access = Some(crate::session::SessionAccess {
                reason: None,
                owner_session_id: None,
            });
        }
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|cx| {
                let mut store = store;
                store.install_main_for_test(view, cx);
                store
            });
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        let store = cx.update(|cx| app.read(cx).store.clone());
        let key = SessionKey::new("test-agent", "s");
        let saving = cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.save_mcp_server(
                    None,
                    McpForm {
                        name: "docs".into(),
                        command: "/usr/local/bin/docs-mcp".into(),
                        ..McpForm::default()
                    },
                    cx,
                )
            })
        });
        cx.run_until_parked();
        let docs = futures::executor::block_on(saving).expect("saved");
        cx.update(|cx| store.update(cx, |s, cx| s.attach_for_test(&key, vec![docs.clone()], cx)));
        Rig {
            handle,
            app,
            store,
            rpc,
            requests,
            docs,
            key,
        }
    }

    impl Rig {
        pub(crate) fn sent(&self) -> Vec<Value> {
            std::iter::from_fn(|| self.requests.try_recv().ok())
                .map(|r| serde_json::from_str(&r).unwrap())
                .collect()
        }

        /// The agent reports `rows` for the session.
        fn report(&self, cx: &mut gpui_kit::TestAppContext, rows: Value) {
            self.report_tools(cx, rows, json!([]), json!([]));
        }

        /// The agent reports `rows`, the offered `tools` and the `left_out` ones.
        fn report_tools(
            &self,
            cx: &mut gpui_kit::TestAppContext,
            rows: Value,
            tools: Value,
            left_out: Value,
        ) {
            cx.update(|cx| {
                self.store
                    .update(cx, |s, cx| s.request_tools(&self.key, cx).detach())
            });
            cx.run_until_parked();
            let read = self
                .sent()
                .into_iter()
                .find(|r| r["method"] == "_querymt/session/tools")
                .expect("the inventory is read");
            let inventory =
                json!({ "sessionId": "s", "tools": tools, "leftOut": left_out, "servers": rows });
            self.rpc
                .handle(&json!({ "id": read["id"], "result": inventory }).to_string());
            cx.run_until_parked();
        }

        /// Show the session and draw a frame.
        pub(crate) fn show(&self, cx: &mut gpui_kit::TestAppContext) {
            cx.update_window(self.handle, |_, window, cx| {
                self.app.update(cx, |app, cx| app.go(Page::Session, cx));
                window.render_frame(cx);
            })
            .unwrap();
        }

        /// The session pane's section and the start page's.
        fn sections(&self, cx: &mut gpui_kit::TestAppContext) -> (McpSection, McpSection) {
            cx.update(|cx| {
                let app = self.app.read(cx);
                (menu_section(app.pane.read(cx), cx), menu_section(app, cx))
            })
        }

        fn chips(&self, cx: &mut gpui_kit::TestAppContext) -> Vec<(String, ChipState)> {
            cx.update(|cx| {
                self.store
                    .read(cx)
                    .mcp_chips(&self.key)
                    .into_iter()
                    .map(|c| (c.name, c.state))
                    .collect()
            })
        }
    }

    /// The agent lists OAuth server `linear` with a URL (a connector).
    pub(crate) fn list_linear(
        store: &gpui_kit::Entity<AgentsStore>,
        cx: &mut gpui_kit::TestAppContext,
        signed_in: bool,
    ) {
        cx.update(|cx| {
            store.update(cx, |s, cx| {
                s.runtime_mut_for_test("test-agent").auth_state.mcp_servers =
                    vec![crate::store::ProviderAuth {
                        provider: "mcp:linear".into(),
                        display_name: "MCP: linear".into(),
                        oauth_status: Some(
                            if signed_in {
                                "connected"
                            } else {
                                "not_authenticated"
                            }
                            .into(),
                        ),
                        supports_oauth: true,
                        mcp_url: Some("https://mcp.linear.app/mcp".into()),
                        ..Default::default()
                    }];
                s.sync_mcp_snapshots(cx);
            })
        });
    }

    fn servers_of(section: &McpSection) -> Vec<(String, bool)> {
        match section {
            McpSection::Shown { servers, .. } => servers
                .iter()
                .map(|s| (s.name.clone(), s.checked))
                .collect(),
            McpSection::Hidden => panic!("the section is shown"),
        }
    }

    /// Spec "Connector in the picker" (menu half): a connector is not in the
    /// session's `+` menu nor in the start page's, whether the app attached
    /// it, the agent provides it, or it is only listed; saved servers are.
    #[gpui_kit::test]
    fn connectors_stay_out_of_the_menu(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        list_linear(&rig.store, cx, true);
        let (session, start) = rig.sections(cx);
        assert_eq!(servers_of(&session), [("docs".into(), true)]);
        assert_eq!(servers_of(&start), [("docs".into(), false)]);

        // Also when the session's profile provides it.
        rig.report(
            cx,
            json!([{ "name": "linear", "origin": "agent", "status": "connected", "toolCount": 2 }]),
        );
        let (session, _) = rig.sections(cx);
        assert_eq!(servers_of(&session), [("docs".into(), true)]);
        // The picker learns it from the same inventory.
        let profile = cx.update(|cx| rig.store.read(cx).mcp_profile_servers(&rig.key));
        assert_eq!(profile, ["linear"]);
    }

    /// Spec "Sign in after attaching": the agent skipped attached connector
    /// `linear` for a missing login; once signed in, the notice offers to use
    /// it in this session (the list again), not a new session.
    #[gpui_kit::test]
    fn sign_in_after_attaching(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        list_linear(&rig.store, cx, false);
        let linear = crate::store::mcp_servers::connector_id("linear");
        cx.update(|cx| {
            rig.store.update(cx, |s, cx| {
                s.attach_for_test(&rig.key, vec![rig.docs.clone(), linear.clone()], cx);
                s.notify_for_test(
                    "test-agent",
                    "_querymt/session/mcpAuthRequired",
                    json!({ "version": 1, "session_id": "s", "server_name": "linear",
                            "provider_id": "mcp:linear", "kind": "auth_required" }),
                    cx,
                );
            })
        });
        rig.show(cx);
        let _ = rig.sent();
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(vcx.debug_bounds("mcp-notice-signin-linear").is_some());
        assert!(vcx.debug_bounds("mcp-notice-use-linear").is_none());

        list_linear(&rig.store, cx, true);
        rig.show(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        let use_it = vcx
            .debug_bounds("mcp-notice-use-linear")
            .expect("Use in this session");
        vcx.simulate_click(use_it.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        let resume = rig
            .sent()
            .into_iter()
            .find(|r| r["method"] == "session/resume")
            .expect("the list is sent again");
        let names: Vec<&str> = resume["params"]["mcpServers"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["name"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["docs", "linear"]);
    }

    /// Spec "Agent without support": "Attach files" stays, no MCP items and
    /// no chips, on the session's composer and the start page's.
    #[gpui_kit::test]
    fn agent_without_support(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(
            cx,
            Setup {
                feature: false,
                ..Setup::works()
            },
        );
        let (session, start) = rig.sections(cx);
        assert_eq!(
            (&session, &start),
            (&McpSection::Hidden, &McpSection::Hidden)
        );
        assert!(
            entries(&session).is_empty(),
            "the menu is Attach files alone"
        );
        rig.show(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(
            vcx.debug_bounds("mcp-chip-docs").is_none(),
            "no chips either"
        );
        // The menu still opens.
        let plus = vcx.debug_bounds("composer-attach").expect("the + button");
        vcx.simulate_click(plus.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
    }

    /// "Add MCP server…" opens the picker of the saved servers, and the form
    /// directly when nothing is saved.
    #[gpui_kit::test]
    fn add_opens_the_picker_or_the_form(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        let rig = rig(cx, Setup::works());
        rig.show(cx);
        let add = |rig: &Rig, cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(rig.handle, |_, window, cx| {
                let pane = rig.app.read(cx).pane.clone();
                pane.update(cx, |pane, cx| super::add_server(pane, window, cx));
                window.render_frame(cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        add(&rig, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(vcx.debug_bounds("mcp-pick-docs").is_some(), "the picker");
        assert!(vcx.debug_bounds("mcp-form-submit").is_none());
        vcx.update(|window, cx| window.close_dialog(cx));

        let deleting = cx.update(|cx| {
            rig.store
                .update(cx, |s, cx| s.delete_mcp_server(rig.docs.clone(), cx))
        });
        cx.run_until_parked();
        futures::executor::block_on(deleting).expect("deleted");
        add(&rig, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(
            vcx.debug_bounds("mcp-form-submit").is_some(),
            "nothing saved: the form"
        );
    }

    /// Spec "Read-only session" (and the other disabled cases): the items are
    /// shown, disabled, with the reason.
    #[gpui_kit::test]
    fn read_only_session(cx: &mut gpui_kit::TestAppContext) {
        let reason_of = |section: &McpSection| match section {
            McpSection::Shown { reason, .. } => *reason,
            McpSection::Hidden => panic!("the items are shown, disabled"),
        };
        let ro = rig(
            cx,
            Setup {
                read_only: true,
                ..Setup::works()
            },
        );
        let (session, _) = ro.sections(cx);
        assert_eq!(reason_of(&session), Some(REASON_READ_ONLY));
        let listed = entries(&session);
        assert!(listed.contains(&McpEntry::Reason(REASON_READ_ONLY)));
        assert!(
            listed.iter().all(|e| match e {
                McpEntry::Server { disabled, .. } | McpEntry::Add { disabled } => *disabled,
                McpEntry::Reason(_) => true,
            }),
            "every item is disabled: {listed:?}"
        );
        assert!(
            matches!(&listed[0], McpEntry::Reason(_)),
            "the reason comes first, right after Attach files"
        );

        // Another node's session, and an agent that is not connected.
        let remote = rig(
            cx,
            Setup {
                remote: true,
                ..Setup::works()
            },
        );
        assert_eq!(reason_of(&remote.sections(cx).0), Some(REASON_REMOTE));
        let offline = rig(
            cx,
            Setup {
                connected: false,
                ..Setup::works()
            },
        );
        assert_eq!(
            reason_of(&offline.sections(cx).0),
            Some(REASON_DISCONNECTED)
        );

        // Spec "Menu items follow Attach files": where it works, enabled, the
        // attached server checked, then "Add MCP server…"; no separator, no
        // label, no "Manage" ("Show tools" is added by `session_tools`).
        let ok = rig(cx, Setup::works());
        let (session, _) = ok.sections(cx);
        let docs = MenuServer {
            id: ok.docs.clone(),
            name: "docs".into(),
            checked: true,
        };
        assert_eq!(
            entries(&session),
            [
                McpEntry::Server {
                    server: docs,
                    disabled: false
                },
                McpEntry::Add { disabled: false },
            ]
        );

        // The start page offers the same saved servers, checked from its own
        // selection (the next session's), not the open session's.
        let launch = |ok: &Rig, cx: &mut gpui_kit::TestAppContext| match ok.sections(cx).1 {
            McpSection::Shown {
                reason: None,
                servers,
            } => servers.iter().map(|s| s.checked).collect::<Vec<_>>(),
            other => panic!("the start page offers the servers: {other:?}"),
        };
        assert_eq!(launch(&ok, cx), [false]);
        cx.update(|cx| {
            ok.store
                .update(cx, |s, cx| s.toggle_launch_mcp(&ok.docs, cx))
        });
        assert_eq!(launch(&ok, cx), [true]);
        assert!(
            matches!(&ok.sections(cx).0, McpSection::Shown { servers, .. } if servers[0].checked),
            "the session's own selection is unchanged"
        );
    }

    /// Spec "A server whose tools the agent leaves out says so": all tools
    /// of a connected server denied and none offered; with one offered, or
    /// only shadowed, the tool count stays.
    #[gpui_kit::test]
    fn chip_for_tools_left_out(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        let docs =
            json!([{ "name": "docs", "origin": "client", "status": "connected", "toolCount": 2 }]);
        let source = json!({ "kind": "mcp", "server": "docs" });
        let denied =
            |name: &str, reason: &str| json!({ "name": name, "source": source, "reason": reason });

        rig.report_tools(
            cx,
            docs.clone(),
            json!([]),
            json!([denied("search", "denied"), denied("fetch", "denied")]),
        );
        let chips = rig.chips(cx);
        assert_eq!(chips, [("docs".into(), ChipState::LeftOut)]);
        assert_eq!(
            state_label(&chips[0].1, ""),
            "tools left out by the agent's settings"
        );

        // One tool is offered: the count, as before.
        rig.report_tools(
            cx,
            docs.clone(),
            json!([{ "name": "search", "description": "", "source": source }]),
            json!([denied("fetch", "denied")]),
        );
        assert_eq!(
            rig.chips(cx),
            [("docs".into(), ChipState::Connected { tools: 2 })]
        );

        // Shadowed by another source is not the agent's setting.
        rig.report_tools(
            cx,
            docs,
            json!([]),
            json!([denied("search", "shadowed"), denied("fetch", "shadowed")]),
        );
        assert_eq!(
            rig.chips(cx),
            [("docs".into(), ChipState::Connected { tools: 2 })]
        );
    }

    /// Spec "Connected server chip": the chip shows the agent's state and
    /// its tool count, with a remove control and no retry.
    #[gpui_kit::test]
    fn connected_server_chip(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        rig.report(
            cx,
            json!([{ "name": "docs", "origin": "client", "status": "connected", "toolCount": 4 }]),
        );
        rig.show(cx);
        let chips = rig.chips(cx);
        assert_eq!(chips, [("docs".into(), ChipState::Connected { tools: 4 })]);
        assert_eq!(state_label(&chips[0].1, ""), "connected · 4 tools");
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(
            vcx.debug_bounds("mcp-chip-docs").is_some(),
            "the chip is drawn"
        );
        assert!(vcx.debug_bounds("mcp-chip-remove-docs").is_some());
        assert!(
            vcx.debug_bounds("mcp-chip-retry-docs").is_none(),
            "nothing to retry"
        );
    }

    /// Spec "Skipped server chip" and "Retry a skipped server": the chip
    /// carries the agent's error and a retry that sends the list again.
    #[gpui_kit::test]
    fn skipped_server_chip(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        rig.report(
            cx,
            json!([{ "name": "docs", "origin": "client", "status": "skipped", "toolCount": 0,
                     "skipKind": "connect_failed", "error": "exited with status 1" }]),
        );
        rig.show(cx);
        let chips = rig.chips(cx);
        assert_eq!(
            state_label(&chips[0].1, ""),
            "unavailable: exited with status 1"
        );
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        let retry = vcx
            .debug_bounds("mcp-chip-retry-docs")
            .expect("a skipped chip offers a retry");
        vcx.simulate_click(retry.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        let resume = rig
            .sent()
            .into_iter()
            .find(|r| r["method"] == "session/resume")
            .expect("the list is sent again");
        let servers = resume["params"]["mcpServers"].as_array().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["name"], "docs");
        assert_eq!(rig.chips(cx)[0].1, ChipState::Connecting);
    }
}
