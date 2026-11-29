//! The composer's MCP pieces (`attach-session-mcp-servers`, spec
//! `desktop-mcp-servers`, design D10, task 6.6): the MCP section of the `+`
//! menu and the row of chips above the file strip.
//!
//! The task: choose which of the user's saved servers a session has, and see
//! at a glance whether each one works. The `+` menu is where files are added,
//! so the saved servers sit there as checkable items under their own label;
//! "Add MCP server…" opens the dialog, "Manage MCP servers…" opens the list in
//! Settings. The chips are the state: one per server of the selection, with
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
    open_add_dialog, open_add_dialog_for_launch, open_edit_dialog, request_selection,
};
use super::start::AttachmentHost;
use crate::session::open::SessionKey;
use crate::store::AgentsStore;
use crate::store::mcp_notice::SkippedKind;
use crate::store::mcp_session::{ChipState, McpAvailability, McpChip};
use crate::theme::Palette;

/// What a composer's MCP selection belongs to.
pub(super) enum McpTarget {
    /// The open session.
    Session(SessionKey),
    /// The next session, started from this agent's start page.
    Launch(String),
}

/// A surface with a composer that attaches MCP servers: the start page, a
/// session pane. The menu and the chips read and change the selection through
/// the store; the host only says whose selection it is.
pub(super) trait McpHost: AttachmentHost {
    fn mcp_store(&self) -> &Entity<AgentsStore>;

    /// Whose selection the composer shows; `None` when there is nothing to
    /// attach to (no agent, no open session).
    fn mcp_target(&self, cx: &App) -> Option<McpTarget>;

    /// "Manage MCP servers…": show the saved servers in Settings.
    fn manage_mcp(&mut self, cx: &mut Context<Self>);
}

// ---------------------------------------------------------------------------
// The `+` menu's section

/// One saved server in the menu.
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
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    Shown {
        reason: Option<&'static str>,
        servers: Vec<MenuServer>,
    },
}

/// The MCP entries of the menu, in order, after "Attach files". The menu is
/// built from exactly these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum McpEntry {
    Separator,
    /// The group's label.
    Group,
    /// Why the items below are disabled.
    Reason(&'static str),
    Server {
        server: MenuServer,
        disabled: bool,
    },
    Add {
        disabled: bool,
    },
    Manage {
        disabled: bool,
    },
}

/// The entries of `section`. "Show tools" (group 7, the session tools
/// sheet) is added after `Manage`, for a session target only.
pub(super) fn entries(section: &McpSection) -> Vec<McpEntry> {
    let McpSection::Shown { reason, servers } = section else {
        return Vec::new();
    };
    let disabled = reason.is_some();
    let mut entries = vec![McpEntry::Separator, McpEntry::Group];
    entries.extend(reason.map(McpEntry::Reason));
    entries.extend(servers.iter().map(|server| McpEntry::Server {
        server: server.clone(),
        disabled,
    }));
    entries.push(McpEntry::Add { disabled });
    entries.push(McpEntry::Manage { disabled });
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
    let (availability, selection) = match &target {
        McpTarget::Session(key) => (store.mcp_availability(key, cx), store.mcp_selection(key)),
        McpTarget::Launch(agent) => (
            store.launch_mcp_availability(agent),
            store.launch_mcp().to_vec(),
        ),
    };
    let reason = match availability {
        McpAvailability::Hidden => return McpSection::Hidden,
        McpAvailability::Disabled(reason) => Some(reason),
        McpAvailability::Enabled => None,
    };
    McpSection::Shown {
        reason,
        servers: store
            .saved_mcp_servers()
            .iter()
            .map(|s| MenuServer {
                checked: selection.contains(&s.id),
                id: s.id.clone(),
                name: s.name.clone(),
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
            McpEntry::Separator => menu.separator(),
            McpEntry::Group => menu.label("MCP servers"),
            McpEntry::Reason(reason) => menu.label(reason),
            McpEntry::Server { server, disabled } => {
                let host = host.clone();
                let id = server.id.clone();
                menu.item(
                    PopupMenuItem::new(server.name)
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
            McpEntry::Manage { disabled } => {
                let host = host.clone();
                menu.item(
                    PopupMenuItem::new("Manage MCP servers…")
                        .disabled(disabled)
                        .on_click(move |_, _, cx| {
                            let _ = host.update(cx, |host, cx| host.manage_mcp(cx));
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

/// "Add MCP server…": the dialog attaches what it saves to the composer's
/// session, or selects it for the next one.
fn add_server<T: McpHost>(host: &mut T, window: &mut Window, cx: &mut Context<T>) {
    let store = host.mcp_store().clone();
    match host.mcp_target(cx) {
        Some(McpTarget::Session(key)) => {
            open_add_dialog(store, Some(key), window, cx);
        }
        Some(McpTarget::Launch(_)) => {
            open_add_dialog_for_launch(store, window, cx);
        }
        None => {
            open_add_dialog(store, None, window, cx);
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
                enabled: availability == McpAvailability::Enabled,
                pending: "applies after the turn",
            }
        }
        McpTarget::Launch(agent) => {
            if store.launch_mcp_availability(&agent) == McpAvailability::Hidden {
                return None;
            }
            let chips = store
                .launch_mcp()
                .iter()
                .filter_map(|id| store.saved_mcp_servers().iter().find(|s| &s.id == id))
                .map(|s| McpChip {
                    id: Some(s.id.clone()),
                    name: s.name.clone(),
                    state: ChipState::Pending,
                })
                .collect();
            ChipRow {
                chips,
                error: None,
                enabled: true,
                pending: "starts with the session",
            }
        }
    };
    (!row.chips.is_empty() || row.error.is_some()).then_some(row)
}

/// The words a chip shows for its state.
pub(super) fn state_label(state: &ChipState, pending: &str) -> String {
    match state {
        ChipState::Pending => pending.to_owned(),
        ChipState::Connecting => "connecting…".into(),
        ChipState::Connected { tools: 1 } => "connected · 1 tool".into(),
        ChipState::Connected { tools } => format!("connected · {tools} tools"),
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
            | ChipState::Disconnected
            | ChipState::SecretsUnavailable(_)
            | ChipState::Missing
            | ChipState::Unconfirmed
    )
}

/// The row of MCP chips above the file strip, with the agent's error under
/// it; `None` when there is nothing to show.
pub(super) fn chip_row<T: McpHost>(
    host: &T,
    p: &Palette,
    cx: &mut Context<T>,
) -> Option<gpui_kit::Div> {
    let row = chip_row_of(host, cx)?;
    let ChipRow {
        chips,
        error,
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
            })),
    )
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
mod tests {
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
    struct Setup {
        /// The agent reports `features.session_mcp_replace`.
        feature: bool,
        read_only: bool,
        remote: bool,
        connected: bool,
    }

    impl Setup {
        fn works() -> Self {
            Self {
                feature: true,
                read_only: false,
                remote: false,
                connected: true,
            }
        }
    }

    struct Rig {
        handle: gpui_kit::AnyWindowHandle,
        app: gpui_kit::Entity<QmtApp>,
        store: gpui_kit::Entity<AgentsStore>,
        rpc: Rc<RpcClient>,
        requests: async_channel::Receiver<String>,
        docs: String,
        key: SessionKey,
    }

    /// The main window on session `s` with saved server `docs` attached.
    fn rig(cx: &mut gpui_kit::TestAppContext, setup: Setup) -> Rig {
        testing::install_mock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let rt = store.runtime_mut_for_test("test-agent");
        rt.capabilities = Some(json!({
            "methods": ["querymt/session/tools"],
            "features": { "session_mcp_replace": setup.feature },
        }));
        if !setup.connected {
            rt.state = ConnState::Idle;
        }
        if setup.remote {
            rt.sessions = vec![SessionSummary {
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
        fn sent(&self) -> Vec<Value> {
            std::iter::from_fn(|| self.requests.try_recv().ok())
                .map(|r| serde_json::from_str(&r).unwrap())
                .collect()
        }

        /// The agent reports `rows` for the session.
        fn report(&self, cx: &mut gpui_kit::TestAppContext, rows: Value) {
            cx.update(|cx| {
                self.store
                    .update(cx, |s, cx| s.request_tools(&self.key, cx).detach())
            });
            cx.run_until_parked();
            let read = self
                .sent()
                .into_iter()
                .find(|r| r["method"] == "querymt/session/tools")
                .expect("the inventory is read");
            let inventory =
                json!({ "sessionId": "s", "tools": [], "leftOut": [], "servers": rows });
            self.rpc
                .handle(&json!({ "id": read["id"], "result": inventory }).to_string());
            cx.run_until_parked();
        }

        /// Show the session and draw a frame.
        fn show(&self, cx: &mut gpui_kit::TestAppContext) {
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
                McpEntry::Server { disabled, .. }
                | McpEntry::Add { disabled }
                | McpEntry::Manage { disabled } => *disabled,
                _ => true,
            }),
            "every item is disabled: {listed:?}"
        );
        assert!(
            matches!(&listed[2], McpEntry::Reason(_)),
            "the reason sits under the label"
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

        // Where it works: enabled, the attached server checked, then the two
        // actions (and, in group 7, "Show tools").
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
                McpEntry::Separator,
                McpEntry::Group,
                McpEntry::Server {
                    server: docs,
                    disabled: false
                },
                McpEntry::Add { disabled: false },
                McpEntry::Manage { disabled: false },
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
