//! The composer's MCP pieces (`attach-session-mcp-servers`, spec
//! `desktop-mcp-servers`, design D10, task 6.6): the MCP item of the `+`
//! menu and the row of chips above the file strip.
//!
//! The task: choose which MCP servers a session has, and see at a glance
//! whether each one works. The servers are the user's saved ones and the
//! agent's connectors (its OAuth servers), in one list by name in the "MCP
//! servers" dialog ([`super::mcp_servers::McpServerPicker`]). The `+` menu
//! stays short: one "MCP servers…" item, directly after "Attach files", opens
//! that dialog, where each server is checked to attach it and unchecked to
//! detach it, saved servers are edited and deleted, and "New server…" adds
//! one. A connector the session's profile already provides is shown there as
//! attached, "from profile": it cannot be detached, only turned off (task
//! group 9).
//!
//! Attached servers belong to the session, not to the message, so they are
//! not drawn between the prompt and the attachments: the composer's toolbar,
//! next to the model and Options, has one servers button
//! ([`servers_button`]): the MCP mark, the count, a warning dot when one has
//! a problem and a spinner while one connects, each server's state in words
//! in its tooltip (pending, connecting, connected with its tool count,
//! unavailable with the agent's reason, disconnected, secrets unavailable,
//! deleted, attached by another client). The error of the last change is a
//! problem too, and so is a change held because it removes another client's
//! servers, both also while no server is attached. It opens the "MCP
//! servers" dialog, which lists the same states, asks about the held change,
//! says why a change failed and holds Retry, Edit and detach.
//!
//! Both surfaces that have a composer implement [`McpHost`]: the start page
//! (its selection is the next session's) and a session pane (the open
//! session's). The item and the button are hidden when the agent cannot
//! replace servers and in the browser build, and disabled with their reason
//! for a session on another node, a read-only session and a disconnected
//! agent.

use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit;
use super::mcp_servers::{PENDING_IN_SESSION, open_picker};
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
// The `+` menu's item

/// The label of the `+` menu's item.
pub(super) const MENU_LABEL: &str = "MCP servers…";

/// What the `+` menu shows of MCP servers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum McpSection {
    /// No MCP item at all.
    Hidden,
    /// "MCP servers…", disabled with `reason` when there is one. The browser
    /// build never makes one (`menu_section`).
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "not used by the web build")
    )]
    Shown { reason: Option<&'static str> },
}

/// The MCP entries of the menu, in order, directly after "Attach files"
/// (no separator, no group label). The menu is built from exactly these.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum McpEntry {
    /// Why the item below is disabled.
    Reason(&'static str),
    /// "MCP servers…": the dialog of the servers.
    Servers { disabled: bool },
}

/// The entries of `section`, the whole MCP part of the `+` menu ("Show
/// tools" is in the command palette).
pub(super) fn entries(section: &McpSection) -> Vec<McpEntry> {
    let McpSection::Shown { reason } = section else {
        return Vec::new();
    };
    let mut entries: Vec<McpEntry> = reason.map(McpEntry::Reason).into_iter().collect();
    entries.push(McpEntry::Servers {
        disabled: reason.is_some(),
    });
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
    match availability {
        McpAvailability::Hidden => McpSection::Hidden,
        McpAvailability::Disabled(reason) => McpSection::Shown {
            reason: Some(reason),
        },
        McpAvailability::Enabled => McpSection::Shown { reason: None },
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
            McpEntry::Servers { disabled } => {
                let host = host.clone();
                menu.item(
                    PopupMenuItem::new(MENU_LABEL)
                        .icon(gpui_kit::component::Icon::empty().path(crate::MCP_ICON_PATH))
                        .disabled(disabled)
                        .on_click(move |_, window, cx| {
                            let _ = host.update(cx, |host, cx| open_servers(host, window, cx));
                        }),
                )
            }
        };
    }
    menu
}

/// "MCP servers…": the dialog of the saved servers and connectors for the
/// composer's session, or for the next one on the start page.
pub(super) fn open_servers<T: McpHost>(host: &mut T, window: &mut Window, cx: &mut Context<T>) {
    if let Some(target) = host.mcp_target(cx) {
        open_picker(host.mcp_store().clone(), target, window, cx);
    }
}

// ---------------------------------------------------------------------------
// The servers button

/// What the composer shows of the attached servers.
struct ChipRow {
    chips: Vec<McpChip>,
    /// Why the last change failed.
    error: Option<String>,
    /// The waiting change would remove servers of another client and waits
    /// for the user to agree.
    held: bool,
    /// What a [`ChipState::Pending`] server waits for.
    pending: &'static str,
    /// An open session's servers, not the next session's.
    session: bool,
}

fn chip_row_of<T: McpHost>(host: &T, cx: &App) -> Option<ChipRow> {
    if cfg!(target_family = "wasm") {
        return None;
    }
    let target = host.mcp_target(cx)?;
    let store = host.mcp_store().read(cx);
    let row = match target {
        McpTarget::Session(key) => {
            if store.mcp_availability(&key, cx) == McpAvailability::Hidden {
                return None;
            }
            let held = store.mcp_held(&key).is_some();
            ChipRow {
                chips: store.mcp_chips(&key),
                error: store.mcp_error(&key).map(|e| e.text.clone()),
                held,
                pending: if held {
                    "waits for your answer"
                } else {
                    PENDING_IN_SESSION
                },
                session: true,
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
                held: false,
                pending: "starts with the session",
                session: false,
            }
        }
    };
    (!row.chips.is_empty() || row.error.is_some() || row.held).then_some(row)
}

/// The words for a server's state, as the servers button's tooltip and the
/// "MCP servers" dialog show it.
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
        ChipState::Elsewhere => "added by another app".into(),
        ChipState::Unconfirmed => "state unknown".into(),
    }
}

/// Whether the state is a problem the text should stand out for.
pub(super) fn is_problem(state: &ChipState) -> bool {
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

/// What the servers button says about all its servers at once.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Overall {
    /// Nothing to say: connected, or waiting for the next session.
    Quiet,
    /// One is connecting, or waits for the turn to end.
    Busy,
    /// One has a problem (the dialog says which).
    Problem,
}

pub(super) fn overall(chips: &[McpChip], session: bool) -> Overall {
    if chips.iter().any(|c| is_problem(&c.state)) {
        Overall::Problem
    } else if session
        && chips
            .iter()
            .any(|c| matches!(c.state, ChipState::Connecting | ChipState::Pending))
    {
        Overall::Busy
    } else {
        Overall::Quiet
    }
}

/// Free room in the toolbar that is enough for "Waiting for you".
pub(super) const WAITING_WORDS: Rems = rems(7.);

/// The composer's MCP servers button, in its toolbar: the MCP mark and how
/// many servers are attached (or selected for the next session), with a
/// warning dot when one has a problem and a spinner while one connects; the
/// tooltip names each with its state. A change that waits for the user's
/// answer and a last change that failed are problems too, named first; with
/// `words` the first also says "Waiting for you". A click opens the "MCP
/// servers" dialog. `None` while there is nothing of that: the `+` menu adds
/// the first.
pub(super) fn servers_button<T: McpHost>(
    host: &T,
    id: &'static str,
    words: bool,
    p: &Palette,
    cx: &mut Context<T>,
) -> Option<AnyElement> {
    let row = chip_row_of(host, cx)?;
    let count = row.chips.len();
    let state = if row.held || row.error.is_some() {
        Overall::Problem
    } else {
        overall(&row.chips, row.session)
    };
    let states = row
        .chips
        .iter()
        .map(|c| format!("{}: {}", c.name, state_label(&c.state, row.pending)));
    let held = row
        .held
        .then(|| "A change is waiting for your answer".into());
    let tip = held
        .into_iter()
        .chain(row.error)
        .chain(states)
        .collect::<Vec<_>>()
        .join("\n");
    let tip = format!("MCP servers ({count})\n{tip}",);
    let colour = if state == Overall::Problem {
        p.warn
    } else {
        p.muted
    };
    Some(
        super::start::toolbar_button(id, p)
            .test_support()
            .debug_selector(|| "mcp-servers-button".into())
            .child(kit::mcp_icon(14., colour))
            .child(div().text_color(colour).child(count.to_string()))
            .when(state == Overall::Busy, |el| {
                el.child(kit::spinner(
                    SharedString::from(format!("{id}-busy")),
                    11.,
                    p.muted,
                ))
            })
            .when(state == Overall::Problem, |el| {
                el.child(
                    div()
                        .flex_none()
                        .size(kit::rpx(6.))
                        .rounded_full()
                        .bg(p.warn),
                )
            })
            .when(words && row.held, |el| {
                el.child(
                    div()
                        .debug_selector(|| "mcp-waiting".into())
                        .text_color(p.warn)
                        .child("Waiting for you"),
                )
            })
            .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
            .on_click(cx.listener(|this: &mut T, _, window, cx| open_servers(this, window, cx)))
            .into_any_element(),
    )
}

#[cfg(test)]
pub(crate) mod tests {
    use std::rc::Rc;

    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::{Value, json};

    use super::{McpEntry, McpSection, entries, menu_section, state_label};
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
        let store = cx.update(|cx| {
            cx.new(|cx| {
                let mut store = store;
                store.install_main_for_test(view, cx);
                store
            })
        });
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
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

        /// Answer the resume with `answer`, then the read after it with `rows`.
        fn settle(&self, cx: &mut gpui_kit::TestAppContext, mut answer: Value, rows: Value) {
            let sent = self.sent();
            let resume = sent.iter().find(|r| r["method"] == "session/resume");
            answer["id"] = resume.expect("a resume")["id"].clone();
            self.rpc.handle(&answer.to_string());
            cx.run_until_parked();
            let sent = self.sent();
            let read = sent
                .iter()
                .find(|r| r["method"] == "_querymt/session/tools");
            let inventory =
                json!({ "sessionId": "s", "tools": [], "leftOut": [], "servers": rows });
            self.rpc.handle(
                &json!({ "id": read.expect("a read")["id"], "result": inventory }).to_string(),
            );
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

    /// The `+` menu lists no server, saved or connector, however many there
    /// are: one "MCP servers…" item, on the session's composer and the start
    /// page's.
    #[gpui_kit::test]
    fn servers_stay_out_of_the_menu(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        list_linear(&rig.store, cx, true);
        let (session, start) = rig.sections(cx);
        let one_item = [McpEntry::Servers { disabled: false }];
        assert_eq!(entries(&session), one_item);
        assert_eq!(entries(&start), one_item);

        // Also when the session's profile provides a connector.
        rig.report(
            cx,
            json!([{ "name": "linear", "origin": "agent", "status": "connected", "toolCount": 2 }]),
        );
        let (session, _) = rig.sections(cx);
        assert_eq!(entries(&session), one_item);
        // The dialog learns it from the same inventory.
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

    /// Spec "Agent without support": "Attach files" stays, no MCP items and no
    /// servers button, on the session's composer and the start page's.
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
            vcx.debug_bounds("mcp-servers-button").is_none(),
            "no servers button either"
        );
        // The menu still opens.
        let plus = vcx.debug_bounds("composer-attach").expect("the + button");
        vcx.simulate_click(plus.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
    }

    /// "MCP servers…" opens the dialog of the servers, with the saved ones
    /// listed; with nothing saved it still opens, saying so, with "New
    /// server…" (the form is not opened in its place).
    #[gpui_kit::test]
    fn menu_item_opens_the_servers_dialog(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        let rig = rig(cx, Setup::works());
        rig.show(cx);
        let open = |rig: &Rig, cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(rig.handle, |_, window, cx| {
                let pane = rig.app.read(cx).pane.clone();
                pane.update(cx, |pane, cx| super::open_servers(pane, window, cx));
                window.render_frame(cx);
            })
            .unwrap();
            cx.run_until_parked();
        };
        open(&rig, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(vcx.debug_bounds("mcp-pick-docs").is_some(), "the dialog");
        assert!(vcx.debug_bounds("mcp-form-submit").is_none());
        vcx.update(|window, cx| window.close_dialog(cx));
        vcx.run_until_parked();

        // Detached, then deleted: nothing is left to list (an attached one
        // would stay as a "deleted" row, `servers_known_only_to_the_session`).
        cx.update(|cx| {
            rig.store
                .update(cx, |s, cx| s.attach_for_test(&rig.key, Vec::new(), cx))
        });
        let deleting = cx.update(|cx| {
            rig.store
                .update(cx, |s, cx| s.delete_mcp_server(rig.docs.clone(), cx))
        });
        cx.run_until_parked();
        futures::executor::block_on(deleting).expect("deleted");
        open(&rig, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(
            vcx.debug_bounds("mcp-picker-empty").is_some(),
            "nothing saved: the dialog says so"
        );
        assert!(vcx.debug_bounds("mcp-picker-new").is_some());
        assert!(vcx.debug_bounds("mcp-form-submit").is_none());
    }

    /// Spec "Read-only session" (and the other disabled cases): the item is
    /// shown, disabled, with the reason.
    #[gpui_kit::test]
    fn read_only_session(cx: &mut gpui_kit::TestAppContext) {
        let reason_of = |section: &McpSection| match section {
            McpSection::Shown { reason } => *reason,
            McpSection::Hidden => panic!("the item is shown, disabled"),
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
        assert_eq!(
            entries(&session),
            [
                McpEntry::Reason(REASON_READ_ONLY),
                McpEntry::Servers { disabled: true },
            ],
            "the reason first, right after Attach files, then the disabled item"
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

        // Where it works: the one item, enabled; no separator, no label, no
        // "Show tools" (the palette has it). The start page has it
        // too, for the next session.
        let ok = rig(cx, Setup::works());
        let (session, start) = ok.sections(cx);
        assert_eq!(entries(&session), [McpEntry::Servers { disabled: false }]);
        assert_eq!(entries(&start), [McpEntry::Servers { disabled: false }]);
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

    /// Open the "MCP servers" dialog from the composer's servers button.
    fn open_from_the_button(rig: &Rig, cx: &mut gpui_kit::TestAppContext) {
        rig.show(cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        let button = vcx
            .debug_bounds("mcp-servers-button")
            .expect("the toolbar's servers button");
        vcx.simulate_click(button.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|window, cx| window.render_frame(cx));
    }

    /// Spec "Connected server chip", now the servers button: attached servers
    /// are one toolbar button (no chip row above the attachments), quiet when
    /// connected; the dialog it opens shows the agent's state and tool
    /// count, with no retry.
    #[gpui_kit::test]
    fn connected_server_chip(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        rig.report(
            cx,
            json!([{ "name": "docs", "origin": "client", "status": "connected", "toolCount": 4 }]),
        );
        let chips = rig.chips(cx);
        assert_eq!(chips, [("docs".into(), ChipState::Connected { tools: 4 })]);
        assert_eq!(state_label(&chips[0].1, ""), "connected · 4 tools");
        let all = cx.update(|cx| rig.store.read(cx).mcp_chips(&rig.key));
        assert_eq!(super::overall(&all, true), super::Overall::Quiet);
        open_from_the_button(&rig, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(
            vcx.debug_bounds("mcp-pick-docs").is_some(),
            "the button opens the dialog"
        );
        assert!(
            vcx.debug_bounds("mcp-pick-retry-docs").is_none(),
            "nothing to retry"
        );
    }

    /// Spec "Skipped server chip" and "Retry a skipped server": the button
    /// shows a problem; in the dialog, the row carries the agent's error and
    /// a Retry that sends the list again.
    #[gpui_kit::test]
    fn skipped_server_chip(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        rig.report(
            cx,
            json!([{ "name": "docs", "origin": "client", "status": "skipped", "toolCount": 0,
                     "skipKind": "connect_failed", "error": "exited with status 1" }]),
        );
        let chips = rig.chips(cx);
        assert_eq!(
            state_label(&chips[0].1, ""),
            "unavailable: exited with status 1"
        );
        let all = cx.update(|cx| rig.store.read(cx).mcp_chips(&rig.key));
        assert_eq!(super::overall(&all, true), super::Overall::Problem);
        open_from_the_button(&rig, cx);
        let _ = rig.sent();
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        let retry = vcx
            .debug_bounds("mcp-pick-retry-docs")
            .expect("a skipped server offers a retry");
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
        // Retry is not a click on the row: docs is still attached.
        vcx.update(|_, cx| {
            assert_eq!(
                rig.store.read(cx).mcp_selection(&rig.key),
                std::slice::from_ref(&rig.docs)
            )
        });
    }

    fn refusal() -> Value {
        json!({ "error": { "code": -32600, "message": "Invalid request",
            "data": { "message": "MCP servers can only change while the session is idle" } } })
    }

    /// The agent refuses to attach the session's first server: no row in the
    /// composer, but the servers button, though nothing is attached. Its
    /// dialog says why until it is dismissed, or until a change works.
    #[gpui_kit::test]
    fn refused_change_is_on_the_button_and_in_the_dialog(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        let toggle = |cx: &mut gpui_kit::TestAppContext| {
            cx.update(|cx| {
                rig.store
                    .update(cx, |s, cx| s.toggle_session_mcp(&rig.key, &rig.docs, cx))
            });
            cx.run_until_parked();
        };
        let shown = |cx: &mut gpui_kit::TestAppContext, id: &'static str| {
            rig.show(cx);
            let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
            vcx.debug_bounds(id)
        };
        cx.update(|cx| {
            rig.store
                .update(cx, |s, cx| s.attach_for_test(&rig.key, vec![], cx))
        });
        rig.report(cx, json!([]));
        assert!(shown(cx, "mcp-servers-button").is_none());

        toggle(cx);
        rig.settle(cx, refusal(), json!([]));
        assert!(rig.chips(cx).is_empty());
        assert!(shown(cx, "mcp-error").is_none(), "no row in the composer");
        open_from_the_button(&rig, cx);
        assert!(shown(cx, "mcp-error").is_some(), "the dialog says why");
        let dismiss = shown(cx, "mcp-error-dismiss").expect("Dismiss");
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        vcx.simulate_click(dismiss.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert!(shown(cx, "mcp-error").is_none());
        assert!(shown(cx, "mcp-servers-button").is_none());

        let _ = rig.sent();
        toggle(cx);
        rig.settle(cx, refusal(), json!([]));
        assert!(shown(cx, "mcp-error").is_some());
        toggle(cx);
        rig.settle(
            cx,
            json!({ "result": {} }),
            json!([{ "name": "docs", "origin": "client", "status": "connected", "toolCount": 4 }]),
        );
        assert!(shown(cx, "mcp-error").is_none(), "a change that works");
        assert!(shown(cx, "mcp-servers-button").is_some());
    }

    /// A change that would remove another client's server waits for the user:
    /// no row in the composer, but the servers button and its dialog, which
    /// then shows only the question, an error behind it. Closing is no
    /// answer, the keyboard starts on the harmless one, and the list is back
    /// after an answer.
    #[gpui_kit::test]
    fn held_change_is_asked_in_the_dialog(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::WindowExt as _;
        let rig = rig(cx, Setup::works());
        let shown = |cx: &mut gpui_kit::TestAppContext, id: &'static str| {
            rig.show(cx);
            let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
            vcx.debug_bounds(id)
        };
        let click = |cx: &mut gpui_kit::TestAppContext, id: &'static str| {
            let at = shown(cx, id).expect(id).center();
            let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
            vcx.simulate_click(at, gpui_kit::Modifiers::none());
            vcx.run_until_parked();
        };
        let press = |cx: &mut gpui_kit::TestAppContext, keys: &'static str| {
            rig.show(cx);
            let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
            vcx.simulate_keystrokes(keys);
            vcx.run_until_parked();
        };
        let dialog = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(rig.handle, |_, window, cx| window.has_active_dialog(cx))
                .unwrap()
        };
        let search = json!([{ "name": "search", "origin": "client", "status": "connected", "toolCount": 2 }]);
        cx.update(|cx| {
            rig.store
                .update(cx, |s, cx| s.attach_for_test(&rig.key, vec![], cx))
        });
        rig.report(cx, json!([]));
        cx.update(|cx| {
            rig.store
                .update(cx, |s, cx| s.toggle_session_mcp(&rig.key, &rig.docs, cx))
        });
        cx.run_until_parked();
        rig.settle(cx, refusal(), search);

        // "Try again" makes the refused change once more: it now asks.
        open_from_the_button(&rig, cx);
        assert!(shown(cx, "mcp-pick-docs").is_some());
        click(cx, "mcp-error-again");
        assert!(rig.sent().is_empty(), "asks first");
        assert!(shown(cx, "mcp-change").is_some());
        assert!(shown(cx, "mcp-error").is_none(), "tried again");
        for id in ["mcp-pick-docs", "mcp-picker-new", "mcp-picker-done"] {
            assert!(shown(cx, id).is_none(), "{id} while it asks");
        }
        let change = cx.update(|cx| rig.store.read(cx).mcp_held_change(&rig.key));
        let change = change.expect("a held change");
        assert_eq!(change.elsewhere, ["search"]);
        assert_eq!(change.added, ["docs"]);
        assert!(change.removed.is_empty() && change.kept.is_empty());

        press(cx, "escape");
        assert!(!dialog(cx));
        assert!(rig.sent().is_empty(), "closing is not an answer");
        let _ = shown(cx, "mcp-waiting");
        assert!(shown(cx, "mcp-waiting").is_some(), "the button says so");
        let resize = |cx: &mut gpui_kit::TestAppContext, width: f32| {
            let vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
            vcx.simulate_resize(gpui_kit::size(gpui_kit::px(width), gpui_kit::px(800.)));
            vcx.run_until_parked();
            let _ = shown(cx, "mcp-waiting");
        };
        resize(cx, 330.);
        assert!(shown(cx, "mcp-servers-button").is_some());
        assert!(shown(cx, "mcp-waiting").is_none(), "no room: only the dot");
        resize(cx, 1280.);
        assert!(shown(cx, "mcp-waiting").is_some(), "room again");
        open_from_the_button(&rig, cx);
        assert!(shown(cx, "mcp-change").is_some(), "it still waits");

        press(cx, "enter");
        assert!(shown(cx, "mcp-change").is_none(), "Discard my change");
        assert!(rig.sent().is_empty(), "sends nothing");
        assert!(
            dialog(cx) && shown(cx, "mcp-pick-docs").is_some(),
            "the list"
        );

        // The search has the keyboard again: Enter picks `docs`.
        press(cx, "enter");
        assert!(
            shown(cx, "mcp-change").is_some(),
            "asked in the open dialog"
        );
        press(cx, "shift-tab enter");
        assert!(shown(cx, "mcp-change").is_none(), "Remove search");
        let sent = rig.sent();
        let resume = sent.iter().find(|r| r["method"] == "session/resume");
        let servers = &resume.expect("a resume")["params"]["mcpServers"];
        assert_eq!(servers.as_array().unwrap().len(), 1);
        assert_eq!(servers[0]["name"], "docs");
        press(cx, "escape");
        assert!(!dialog(cx), "the keyboard still closes the dialog");
    }

    /// A server another client attached and a deleted saved server have no
    /// row of their own in the saved list: the dialog still lists them from
    /// the session, the first locked, the second one click from detached.
    #[test]
    fn servers_known_only_to_the_session() {
        use crate::store::mcp_session::McpChip;
        let chips = [
            McpChip {
                id: None,
                name: "search".into(),
                state: ChipState::Elsewhere,
            },
            McpChip {
                id: Some("mcp-gone".into()),
                name: "gone".into(),
                state: ChipState::Missing,
            },
        ];
        let rows = crate::ui::mcp_servers::chip_only_rows(&chips, &[], "");
        assert_eq!(
            rows.iter()
                .map(|r| (r.name.as_str(), r.attached, r.locked, r.saved))
                .collect::<Vec<_>>(),
            [("search", true, true, false), ("gone", true, false, false)]
        );
        assert_eq!(rows[1].id, "mcp-gone", "detaching uses its id");
        assert!(crate::ui::mcp_servers::chip_only_rows(&chips, &[], "zzz").is_empty());
    }
}
