//! The tools sheet of an open session (openspec `attach-session-mcp-servers`,
//! `desktop-session-tools`, design D10, task 7.1).
//!
//! The task: see which tools the agent can actually use in this session,
//! where each comes from, and why a tool that should be there is not. The
//! sheet lists what `querymt/session/tools` offers, grouped by source
//! (built-in, provider, one group per MCP server with its origin and tool
//! count), and keeps the tools that are left out in a section that is
//! collapsed until the user opens it, each with its reason. A server that
//! was skipped or lost its connection is listed with its state and no tools.
//!
//! The sheet owns no inventory: it draws [`AgentsStore::tools`], which the
//! store reloads on `querymt/session/toolsChanged` and after an attached
//! server change is applied, and re-draws when the store notifies. A failed
//! read shows its error and a Retry instead of an empty list.
//!
//! Where it is offered: the `+` menu of a session's composer and the command
//! palette, only when the session's agent lists `querymt/session/tools` and
//! the session is not hosted on another node ([`AgentsStore::offers_tools`]).

use std::sync::Arc;

use gpui_kit::assets::IconName;
use gpui_kit::component::button::ButtonVariants as _;
use gpui_kit::component::{Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::{self, flat_btn};
use super::mcp_composer::state_label;
use crate::session::open::SessionKey;
use crate::store::AgentsStore;
use crate::store::mcp_notice::SkippedKind;
use crate::store::mcp_session::ChipState;
use crate::store::mcp_tools::{
    InventoryServer, LeftOutReason, LeftOutTool, Origin, SourceKind, Status, ToolInventory,
    ToolSource, ToolsState,
};
use crate::theme::{Palette, palette};

// ---------------------------------------------------------------------------
// What the sheet shows, as plain data

/// One offered tool.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct ToolRow {
    pub(super) name: String,
    pub(super) description: String,
}

/// What a group's header says besides its name.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum GroupState {
    /// The tools are offered; the header shows their count.
    Offered,
    /// A server that is skipped or disconnected: the words, no tools.
    Problem(String),
}

/// One source of tools: built-in, provider, or an MCP server.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Group {
    /// Stable id (`builtin`, `provider`, `other`, `server:<name>`).
    pub(super) id: String,
    pub(super) title: String,
    /// For a server: who supplied it.
    pub(super) origin: Option<Origin>,
    pub(super) state: GroupState,
    /// The offered tools of the source, in the order the model gets them.
    pub(super) tools: Vec<ToolRow>,
}

impl Group {
    /// "12 tools" for an offered group, the state for a problem.
    pub(super) fn summary(&self) -> String {
        match &self.state {
            GroupState::Offered => match self.tools.len() {
                1 => "1 tool".into(),
                n => format!("{n} tools"),
            },
            GroupState::Problem(text) => text.clone(),
        }
    }

    /// "agent" / "attached" for a server group.
    pub(super) fn origin_label(&self) -> Option<&'static str> {
        self.origin.map(|origin| match origin {
            Origin::Agent => "agent",
            Origin::Client => "attached",
        })
    }
}

/// One tool in the "Not available" section.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct LeftOutRow {
    pub(super) name: String,
    /// The source that provides it ("built-in", "provider", or the server).
    pub(super) from: String,
    /// "denied by the tool settings" or "hidden by …".
    pub(super) reason: String,
}

fn server_group(server: &InventoryServer, tools: Vec<ToolRow>) -> Group {
    let state = match server.status {
        Status::Connected => GroupState::Offered,
        Status::Skipped => GroupState::Problem(state_label(
            &ChipState::Skipped {
                kind: server.skip_kind.unwrap_or(SkippedKind::AuthRequired),
                error: server.error.clone(),
            },
            "",
        )),
        Status::Disconnected => GroupState::Problem("disconnected".into()),
    };
    // A server that is not connected offers nothing, whatever it listed.
    let tools = if state == GroupState::Offered {
        tools
    } else {
        Vec::new()
    };
    Group {
        id: format!("server:{}", server.name),
        title: server.name.clone(),
        origin: Some(server.origin),
        state,
        tools,
    }
}

/// The groups of `inventory`: built-in, provider and other tools first (a
/// group only when it has tools), then one group per MCP server in the
/// session's server order, also a server that offers nothing.
pub(super) fn groups(inventory: &ToolInventory) -> Vec<Group> {
    let mut builtin = Vec::new();
    let mut provider = Vec::new();
    let mut other = Vec::new();
    let mut by_server: Vec<(String, Vec<ToolRow>)> = inventory
        .servers
        .iter()
        .map(|s| (s.name.clone(), Vec::new()))
        .collect();
    let mut strangers: Vec<(String, Vec<ToolRow>)> = Vec::new();
    for tool in &inventory.tools {
        let row = ToolRow {
            name: tool.name.clone(),
            description: tool.description.clone(),
        };
        match (tool.source.kind, tool.source.server.as_deref()) {
            (SourceKind::Builtin, _) => builtin.push(row),
            (SourceKind::Provider, _) => provider.push(row),
            (SourceKind::Mcp, Some(server)) => {
                let list = by_server
                    .iter_mut()
                    .chain(strangers.iter_mut())
                    .find(|(name, _)| name == server);
                match list {
                    Some((_, rows)) => rows.push(row),
                    // A tool of a server the inventory has no row for.
                    None => strangers.push((server.to_owned(), vec![row])),
                }
            }
            (SourceKind::Mcp, None) | (SourceKind::Other, _) => other.push(row),
        }
    }
    let plain = |id: &str, title: &str, tools: Vec<ToolRow>| {
        (!tools.is_empty()).then(|| Group {
            id: id.into(),
            title: title.into(),
            origin: None,
            state: GroupState::Offered,
            tools,
        })
    };
    let mut groups: Vec<Group> = [
        plain("builtin", "Built-in", builtin),
        plain("provider", "Provider", provider),
        plain("other", "Other", other),
    ]
    .into_iter()
    .flatten()
    .collect();
    for (server, (_, tools)) in inventory.servers.iter().zip(by_server) {
        groups.push(server_group(server, tools));
    }
    for (name, tools) in strangers {
        groups.push(Group {
            id: format!("server:{name}"),
            title: name,
            origin: None,
            state: GroupState::Offered,
            tools,
        });
    }
    groups
}

fn source_label(source: &ToolSource) -> String {
    match (source.kind, source.server.as_deref()) {
        (SourceKind::Builtin, _) => "built-in".into(),
        (SourceKind::Provider, _) => "provider".into(),
        (SourceKind::Mcp, Some(server)) => server.to_owned(),
        _ => "other".into(),
    }
}

fn left_out_row(tool: &LeftOutTool) -> LeftOutRow {
    let reason = match tool.reason {
        LeftOutReason::Denied => "denied by the tool settings".to_owned(),
        LeftOutReason::Shadowed => match &tool.shadowed_by {
            Some(ToolSource {
                kind: SourceKind::Builtin,
                ..
            }) => "hidden by the built-in tool of the same name".to_owned(),
            Some(ToolSource {
                kind: SourceKind::Provider,
                ..
            }) => "hidden by the provider tool of the same name".to_owned(),
            Some(ToolSource {
                kind: SourceKind::Mcp,
                server: Some(server),
            }) => format!("hidden by the tool of the same name from “{server}”"),
            _ => "hidden by another tool of the same name".to_owned(),
        },
    };
    LeftOutRow {
        name: tool.name.clone(),
        from: source_label(&tool.source),
        reason,
    }
}

/// The rows of the "Not available" section, in the agent's order.
pub(super) fn left_out_rows(inventory: &ToolInventory) -> Vec<LeftOutRow> {
    inventory.left_out.iter().map(left_out_row).collect()
}

// ---------------------------------------------------------------------------
// The sheet

/// What the body of the sheet shows right now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Body {
    /// The first read is running.
    Loading,
    /// The agent cannot be asked (not connected, or it does not list the
    /// method any more).
    Unavailable,
    /// The read failed; the text is the agent's or the connection's.
    Failed(String),
    /// An inventory, possibly while a newer read runs.
    Inventory {
        groups: Vec<Group>,
        left_out: Vec<LeftOutRow>,
        refreshing: bool,
    },
}

/// The tools sheet of one session.
pub(crate) struct SessionTools {
    store: Entity<AgentsStore>,
    key: SessionKey,
    /// The "Not available" section is open.
    left_out_open: bool,
    _store_changed: Subscription,
}

impl SessionTools {
    fn new(store: Entity<AgentsStore>, key: SessionKey, cx: &mut Context<Self>) -> Self {
        let _store_changed = cx.observe(&store, |_, _, cx| cx.notify());
        Self {
            store,
            key,
            left_out_open: false,
            _store_changed,
        }
    }

    /// What the body shows, from the store's cached inventory.
    pub(super) fn body(&self, cx: &App) -> Body {
        let store = self.store.read(cx);
        let state = store.tools(&self.key);
        if let Some(inventory) = state.inventory() {
            let inventory: &Arc<ToolInventory> = inventory;
            return Body::Inventory {
                groups: groups(inventory),
                left_out: left_out_rows(inventory),
                refreshing: state.is_loading(),
            };
        }
        match state {
            ToolsState::Failed { error, .. } => Body::Failed(error.clone()),
            ToolsState::Loading { .. } => Body::Loading,
            _ if store.can_read_tools(&self.key) => Body::Loading,
            _ => Body::Unavailable,
        }
    }

    fn reload(&mut self, cx: &mut Context<Self>) {
        let key = self.key.clone();
        self.store
            .update(cx, |store, cx| store.request_tools(&key, cx).detach());
    }

    fn toggle_left_out(&mut self, cx: &mut Context<Self>) {
        self.left_out_open = !self.left_out_open;
        cx.notify();
    }
}

fn group_header(group: &Group, p: &Palette) -> Div {
    let problem = matches!(group.state, GroupState::Problem(_));
    h_flex()
        .gap_2()
        .items_center()
        .child(
            div()
                .min_w_0()
                .truncate()
                .text_sm()
                .font_semibold()
                .child(group.title.clone()),
        )
        .children(group.origin_label().map(|origin| {
            div()
                .flex_none()
                .px_1p5()
                .rounded_md()
                .bg(p.card)
                .text_xs()
                .text_color(p.muted)
                .child(origin)
        }))
        .child(
            div()
                .flex_1()
                .min_w_0()
                .truncate()
                .text_xs()
                .text_right()
                .text_color(if problem { p.warn } else { p.muted })
                .child(group.summary()),
        )
}

/// One line per tool: its name. The description is only in the tooltip, so
/// a long inventory stays scannable (the review of task 6.7).
fn tool_row(group: &str, tool: &ToolRow, p: &Palette) -> Stateful<Div> {
    let tip: SharedString = tool.description.clone().into();
    let selector = format!("tools-tool-{group}/{}", tool.name);
    let tip_selector = format!("tools-tip-{group}/{}", tool.name);
    let hover = p.card_hover;
    div()
        .id(kit::keyed("tools-tool", format!("{group}/{}", tool.name)))
        .debug_selector(move || selector)
        .px_2()
        .py_0p5()
        .rounded_md()
        .hover(move |s| s.bg(hover))
        .text_sm()
        .truncate()
        .child(tool.name.clone())
        .when(!tool.description.trim().is_empty(), |el| {
            el.tooltip(move |window, cx| {
                let (tip, tip_selector) = (tip.clone(), tip_selector.clone());
                // `kit::wrap_tip`, with a selector the tests look for.
                gpui_kit::component::tooltip::Tooltip::element(move |_, _| {
                    let tip_selector = tip_selector.clone();
                    div()
                        .debug_selector(move || tip_selector)
                        .max_w(px(kit::TOOLTIP_MAX_W))
                        .child(tip.clone())
                })
                .build(window, cx)
            })
        })
}

fn group_view(group: &Group, p: &Palette) -> Stateful<Div> {
    let selector = format!("tools-group-{}", group.id);
    v_flex()
        .id(kit::keyed("tools-group", group.id.clone()))
        .debug_selector(move || selector)
        .gap_1()
        .child(
            div()
                .px_2()
                .pt_2()
                .pb_1()
                .border_b_1()
                .border_color(p.border)
                .child(group_header(group, p)),
        )
        .children(group.tools.iter().map(|tool| tool_row(&group.id, tool, p)))
}

fn left_out_view(
    rows: &[LeftOutRow],
    open: bool,
    p: &Palette,
    cx: &mut Context<SessionTools>,
) -> Div {
    // A kit button, so Tab reaches it and Enter / Space open the section.
    let toggle = kit::button("tools-left-out-toggle")
        .ghost()
        .small()
        .debug_selector(|| "tools-left-out-toggle".to_string())
        .icon(if open {
            IconName::ChevronDown
        } else {
            IconName::ChevronRight
        })
        .label(format!("Not available ({})", rows.len()))
        .on_click(cx.listener(|this, _, _, cx| this.toggle_left_out(cx)));
    v_flex()
        .gap_1()
        .child(div().flex().justify_start().child(toggle))
        .when(open, |el| {
            el.child(
                v_flex()
                    .id("tools-left-out-list")
                    .debug_selector(|| "tools-left-out-list".to_string())
                    .children(rows.iter().map(|row| {
                        v_flex()
                            .id(kit::keyed(
                                "tools-left-out",
                                format!("{}/{}", row.from, row.name),
                            ))
                            .gap_0p5()
                            .px_2()
                            .py_1()
                            .child(
                                h_flex()
                                    .gap_2()
                                    .items_center()
                                    .child(
                                        div()
                                            .min_w_0()
                                            .truncate()
                                            .text_sm()
                                            .child(row.name.clone()),
                                    )
                                    .child(
                                        div()
                                            .flex_none()
                                            .text_xs()
                                            .text_color(p.muted)
                                            .child(format!("from {}", row.from)),
                                    ),
                            )
                            .child(div().text_xs().text_color(p.warn).child(row.reason.clone()))
                    })),
            )
        })
}

fn note(text: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .px_2()
        .py_3()
        .text_sm()
        .text_color(p.muted)
        .child(text.into())
}

impl Render for SessionTools {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *palette(cx);
        let retry = |label: &'static str, cx: &mut Context<Self>| {
            flat_btn("tools-retry", true, false, &p)
                .debug_selector(|| "tools-retry".to_string())
                .child(label)
                .on_click(cx.listener(|this, _, _, cx| this.reload(cx)))
        };
        let body = match self.body(cx) {
            Body::Loading => h_flex()
                .gap_2()
                .items_center()
                .px_2()
                .py_3()
                .child(kit::spinner("tools-loading", 14., p.muted))
                .child(div().text_sm().text_color(p.muted).child("Loading tools…"))
                .into_any_element(),
            Body::Unavailable => v_flex()
                .gap_2()
                .child(note(
                    "The tools cannot be read while the agent is not connected.",
                    &p,
                ))
                .child(div().px_2().child(retry("Try again", cx)))
                .into_any_element(),
            Body::Failed(error) => v_flex()
                .gap_2()
                .child(
                    div()
                        .id("tools-error")
                        .debug_selector(|| "tools-error".to_string())
                        .px_2()
                        .py_3()
                        .text_sm()
                        .text_color(p.warn)
                        .child(format!("The tools could not be read: {error}")),
                )
                .child(div().px_2().child(retry("Retry", cx)))
                .into_any_element(),
            Body::Inventory {
                groups,
                left_out,
                refreshing,
            } => v_flex()
                .gap_2()
                .when(refreshing, |el| {
                    el.child(
                        div()
                            .px_2()
                            .text_xs()
                            .text_color(p.muted)
                            .child("Updating…"),
                    )
                })
                .when(groups.is_empty(), |el| {
                    el.child(note("This session offers no tools.", &p))
                })
                .children(groups.iter().map(|group| group_view(group, &p)))
                .when(!left_out.is_empty(), |el| {
                    el.child(left_out_view(&left_out, self.left_out_open, &p, cx))
                })
                .into_any_element(),
        };
        div()
            .id("session-tools")
            .size_full()
            .overflow_y_scroll()
            .child(body)
    }
}

/// Open the tools sheet of session `key` and read its inventory.
pub(crate) fn open_tools_sheet(
    store: Entity<AgentsStore>,
    key: SessionKey,
    window: &mut Window,
    cx: &mut App,
) -> Entity<SessionTools> {
    store.update(cx, |store, cx| store.request_tools(&key, cx).detach());
    let view = cx.new(|cx| SessionTools::new(store, key, cx));
    window.open_sheet(cx, {
        let view = view.clone();
        move |sheet, _, _| sheet.title("Tools").size(px(440.)).child(view.clone())
    });
    view
}

// ---------------------------------------------------------------------------
// Where it is offered

/// The session whose tools the host's composer menu or the palette can show.
pub(super) fn offered_for<T: super::mcp_composer::McpHost>(
    host: &T,
    cx: &App,
) -> Option<SessionKey> {
    match host.mcp_target(cx)? {
        super::mcp_composer::McpTarget::Session(key) => {
            host.mcp_store().read(cx).offers_tools(&key).then_some(key)
        }
        super::mcp_composer::McpTarget::Launch(_) => None,
    }
}

/// "Show tools" at the end of the `+` menu, after the MCP entries (or
/// directly after "Attach files"), without a separator.
pub(super) fn add_menu_entry<T: super::mcp_composer::McpHost>(
    menu: gpui_kit::component::menu::PopupMenu,
    host: &WeakEntity<T>,
    cx: &App,
) -> gpui_kit::component::menu::PopupMenu {
    use gpui_kit::component::menu::PopupMenuItem;
    let Some((store, key)) = host
        .read_with(cx, |host, cx| {
            offered_for(host, cx).map(|key| (host.mcp_store().clone(), key))
        })
        .ok()
        .flatten()
    else {
        return menu;
    };
    menu.item(
        PopupMenuItem::new("Show tools")
            .icon(gpui_kit::component::Icon::new(IconName::Wrench))
            .on_click(move |_, window, cx| {
                open_tools_sheet(store.clone(), key.clone(), window, cx);
            }),
    )
}

#[cfg(test)]
mod tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::{Value, json};

    use super::{
        Body, GroupState, SessionTools, groups, left_out_rows, offered_for, open_tools_sheet,
    };
    use crate::store::mcp_notice::SkippedKind;
    use crate::store::mcp_tools::{Origin, ToolInventory};
    use crate::ui::mcp_composer::tests::{Rig, Setup, rig};

    fn inventory(value: Value) -> ToolInventory {
        serde_json::from_value(value).expect("an inventory")
    }

    fn tool(name: &str, source: Value) -> Value {
        json!({ "name": name, "description": format!("{name} does a thing"), "source": source })
    }

    fn builtin(name: &str) -> Value {
        tool(name, json!({ "kind": "builtin" }))
    }

    fn mcp(name: &str, server: &str) -> Value {
        tool(name, json!({ "kind": "mcp", "server": server }))
    }

    /// Open the sheet for the rig's session and let the first read go out.
    fn open(rig: &Rig, cx: &mut gpui_kit::TestAppContext) -> gpui_kit::Entity<SessionTools> {
        let store = rig.store.clone();
        let key = rig.key.clone();
        let view = cx
            .update_window(rig.handle, |_, window, cx| {
                let view = open_tools_sheet(store, key, window, cx);
                window.render_frame(cx);
                view
            })
            .unwrap();
        cx.run_until_parked();
        view
    }

    /// The requests of `method` sent since the last look.
    fn requests(rig: &Rig, method: &str) -> Vec<Value> {
        rig.sent()
            .into_iter()
            .filter(|r| r["method"] == method)
            .collect()
    }

    /// Answer the inventory read `request` with `inventory`.
    fn answer(rig: &Rig, cx: &mut gpui_kit::TestAppContext, request: &Value, inventory: Value) {
        let mut body = json!({ "sessionId": "s", "tools": [], "leftOut": [], "servers": [] });
        for (field, value) in inventory.as_object().expect("an object") {
            body[field] = value.clone();
        }
        rig.rpc
            .handle(&json!({ "id": request["id"], "result": body }).to_string());
        cx.run_until_parked();
    }

    fn body(view: &gpui_kit::Entity<SessionTools>, cx: &mut gpui_kit::TestAppContext) -> Body {
        view.read_with(cx, |view, cx| view.body(cx))
    }

    fn draw(rig: &Rig, cx: &mut gpui_kit::TestAppContext) {
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }

    fn inventory_groups(body: Body) -> Vec<super::Group> {
        match body {
            Body::Inventory { groups, .. } => groups,
            other => panic!("an inventory is shown: {other:?}"),
        }
    }

    /// Spec "Open the tools view": the app calls `querymt/session/tools` for
    /// the session and shows the result. The `+` menu and the palette offer
    /// it for the pane's session (the palette's own test is in keys.rs).
    #[gpui_kit::test]
    fn open_the_tools_view(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        rig.show(cx);
        let offered = cx.update(|cx| offered_for(rig.app.read(cx).pane.read(cx), cx));
        assert_eq!(offered, Some(rig.key.clone()), "the menu offers it");
        // The start page has no session to show.
        assert_eq!(
            cx.update(|cx| offered_for(rig.app.read(cx), cx)),
            None,
            "not on the start page's menu"
        );

        let view = open(&rig, cx);
        let reads = requests(&rig, "_querymt/session/tools");
        assert_eq!(reads.len(), 1, "one read");
        assert_eq!(reads[0]["params"]["sessionId"], "s");
        assert_eq!(body(&view, cx), Body::Loading);

        answer(
            &rig,
            cx,
            &reads[0],
            json!({ "tools": [builtin("read_file")] }),
        );
        draw(&rig, cx);
        let shown = inventory_groups(body(&view, cx));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].title, "Built-in");
        assert_eq!(shown[0].tools[0].name, "read_file");
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(
            vcx.debug_bounds("tools-group-builtin").is_some(),
            "the group is drawn in the sheet"
        );
    }

    /// Spec "Description on hover": a tool is one line with its name; the
    /// description is not drawn in the list, only in the tooltip.
    #[gpui_kit::test]
    fn description_on_hover(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        rig.show(cx);
        let _view = open(&rig, cx);
        let reads = requests(&rig, "_querymt/session/tools");
        let long = "Search the docs. ".repeat(20);
        let mut search = mcp("search", "docs");
        search["description"] = json!(long);
        answer(
            &rig,
            cx,
            &reads[0],
            json!({ "tools": [search, mcp("fetch", "docs")] }),
        );
        draw(&rig, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        let row = vcx
            .debug_bounds("tools-tool-server:docs/search")
            .expect("the tool's row");
        let next = vcx
            .debug_bounds("tools-tool-server:docs/fetch")
            .expect("the next row");
        // One line: the long description does not make the row taller than
        // the row of a tool with a short one.
        assert_eq!(row.size.height, next.size.height, "rows are one line");
        assert!(
            row.size.height < gpui_kit::px(32.),
            "no description under the name: {:?}",
            row.size
        );
        assert!(
            vcx.debug_bounds("tools-tip-server:docs/search").is_none(),
            "no tooltip before hovering"
        );

        vcx.simulate_mouse_move(row.center(), None, gpui_kit::Modifiers::none());
        vcx.executor()
            .advance_clock(std::time::Duration::from_secs(2));
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("tools-tip-server:docs/search").is_some(),
            "the description shows in a tooltip on hover"
        );
    }

    /// Spec "Agent without inventory": not offered when the agent does not
    /// list `querymt/session/tools`.
    #[gpui_kit::test]
    fn agent_without_inventory(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        cx.update(|cx| {
            rig.store.update(cx, |store, _| {
                store
                    .runtime_mut_for_test("test-agent")
                    .connection
                    .capabilities =
                    Some(json!({ "methods": [], "features": { "session_mcp_replace": true } }));
            })
        });
        rig.show(cx);
        assert_eq!(
            cx.update(|cx| offered_for(rig.app.read(cx).pane.read(cx), cx)),
            None
        );
    }

    /// Spec "Tools view for a session on another node".
    #[gpui_kit::test]
    fn tools_view_for_a_session_on_another_node(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(
            cx,
            Setup {
                remote: true,
                ..Setup::works()
            },
        );
        rig.show(cx);
        assert_eq!(
            cx.update(|cx| offered_for(rig.app.read(cx).pane.read(cx), cx)),
            None
        );
    }

    /// Spec "Groups with counts": 12 built-in tools and 3 tools of attached
    /// server `docs`.
    #[gpui_kit::test]
    fn groups_with_counts(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        let view = open(&rig, cx);
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        let builtins: Vec<Value> = (0..12).map(|n| builtin(&format!("builtin_{n}"))).collect();
        let docs: Vec<Value> = ["search", "fetch", "index"]
            .iter()
            .map(|n| mcp(n, "docs"))
            .collect();
        let tools = [builtins, docs].concat();
        answer(
            &rig,
            cx,
            &read,
            json!({
                "tools": tools,
                "servers": [{ "name": "docs", "origin": "client", "status": "connected", "toolCount": 3 }],
            }),
        );
        draw(&rig, cx);
        let shown = inventory_groups(body(&view, cx));
        assert_eq!(shown.len(), 2);
        assert_eq!(
            (shown[0].title.as_str(), shown[0].summary()),
            ("Built-in", "12 tools".into())
        );
        assert_eq!(shown[0].origin_label(), None);
        assert_eq!(
            (shown[1].title.as_str(), shown[1].summary()),
            ("docs", "3 tools".into())
        );
        assert_eq!(shown[1].origin_label(), Some("attached"));
        assert_eq!(shown[1].tools[0].description, "search does a thing");
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(vcx.debug_bounds("tools-group-builtin").is_some());
        assert!(vcx.debug_bounds("tools-group-server:docs").is_some());
    }

    /// An agent's own server says so, and a single tool is "1 tool".
    #[test]
    fn origin_and_singular() {
        let inv = inventory(json!({
            "tools": [mcp("lookup", "fs")],
            "servers": [{ "name": "fs", "origin": "agent", "status": "connected", "toolCount": 1 }],
        }));
        let shown = groups(&inv);
        assert_eq!(shown[0].origin, Some(Origin::Agent));
        assert_eq!(shown[0].origin_label(), Some("agent"));
        assert_eq!(shown[0].summary(), "1 tool");
    }

    /// Spec "Skipped server in the list": `linear` is skipped for a missing
    /// login: "needs sign-in" and no tools.
    #[gpui_kit::test]
    fn skipped_server_in_the_list(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        let view = open(&rig, cx);
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        answer(
            &rig,
            cx,
            &read,
            json!({ "servers": [{ "name": "linear", "origin": "agent", "status": "skipped",
                                   "toolCount": 0, "skipKind": "auth_required" }] }),
        );
        let shown = inventory_groups(body(&view, cx));
        assert_eq!(shown.len(), 1);
        assert_eq!(shown[0].title, "linear");
        assert_eq!(shown[0].state, GroupState::Problem("needs sign-in".into()));
        assert_eq!(shown[0].summary(), "needs sign-in");
        assert!(shown[0].tools.is_empty());

        // A server that failed to start carries the agent's reason.
        let inv = inventory(json!({ "servers": [{ "name": "docs", "origin": "client",
            "status": "skipped", "skipKind": "connect_failed", "error": "exited with status 1" }] }));
        assert_eq!(
            groups(&inv)[0].summary(),
            "unavailable: exited with status 1"
        );
        assert_eq!(inv.servers[0].skip_kind, Some(SkippedKind::ConnectFailed));
    }

    /// Spec "Disconnected server in the list": the state, no tools, even if
    /// the agent still lists tools of it.
    #[gpui_kit::test]
    fn disconnected_server_in_the_list(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        let view = open(&rig, cx);
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        answer(
            &rig,
            cx,
            &read,
            json!({ "tools": [mcp("search", "docs")],
                    "servers": [{ "name": "docs", "origin": "client", "status": "disconnected", "toolCount": 1 }] }),
        );
        let shown = inventory_groups(body(&view, cx));
        assert_eq!(shown[0].title, "docs");
        assert_eq!(shown[0].origin_label(), Some("attached"));
        assert_eq!(shown[0].summary(), "disconnected");
        assert!(shown[0].tools.is_empty());
    }

    /// Spec "Denied tools of an attached server": the group shows 0 offered
    /// tools, the left-out section (collapsed until opened) lists them as
    /// denied by the tool settings.
    #[gpui_kit::test]
    fn denied_tools_of_an_attached_server(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        let view = open(&rig, cx);
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        answer(
            &rig,
            cx,
            &read,
            json!({
                "servers": [{ "name": "docs", "origin": "client", "status": "connected", "toolCount": 2 }],
                "leftOut": [
                    { "name": "search", "source": { "kind": "mcp", "server": "docs" }, "reason": "denied" },
                    { "name": "fetch", "source": { "kind": "mcp", "server": "docs" }, "reason": "denied" },
                ],
            }),
        );
        draw(&rig, cx);
        let Body::Inventory {
            groups: shown,
            left_out,
            ..
        } = body(&view, cx)
        else {
            panic!("an inventory");
        };
        assert_eq!(shown[0].summary(), "0 tools");
        assert_eq!(left_out.len(), 2);
        assert_eq!(left_out[0].name, "search");
        assert_eq!(left_out[0].from, "docs");
        assert_eq!(left_out[0].reason, "denied by the tool settings");

        // Collapsed by default; the header names the count; a click opens it.
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(vcx.debug_bounds("tools-left-out-toggle").is_some());
        assert!(
            vcx.debug_bounds("tools-left-out-list").is_none(),
            "collapsed"
        );
        let toggle = vcx.debug_bounds("tools-left-out-toggle").unwrap();
        vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert!(vcx.debug_bounds("tools-left-out-list").is_some(), "opened");
        vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        assert!(
            vcx.debug_bounds("tools-left-out-list").is_none(),
            "closed again"
        );
    }

    /// Spec "Tool hidden by another server".
    #[test]
    fn tool_hidden_by_another_server() {
        let inv = inventory(json!({
            "tools": [mcp("search", "fs")],
            "leftOut": [
                { "name": "search", "source": { "kind": "mcp", "server": "docs" },
                  "reason": "shadowed", "shadowedBy": { "kind": "mcp", "server": "fs" } },
                { "name": "read_file", "source": { "kind": "mcp", "server": "docs" },
                  "reason": "shadowed", "shadowedBy": { "kind": "builtin" } },
            ],
        }));
        let rows = left_out_rows(&inv);
        assert_eq!(rows[0].name, "search");
        assert_eq!(rows[0].from, "docs");
        assert_eq!(
            rows[0].reason,
            "hidden by the tool of the same name from “fs”"
        );
        assert_eq!(
            rows[1].reason,
            "hidden by the built-in tool of the same name"
        );
    }

    /// Spec "Server attached while the view is open": a resume that attaches
    /// `docs` succeeds and the view shows the group without reopening.
    #[gpui_kit::test]
    fn server_attached_while_the_view_is_open(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        rig.show(cx);
        let view = open(&rig, cx);
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        answer(&rig, cx, &read, json!({ "tools": [builtin("read_file")] }));
        assert_eq!(inventory_groups(body(&view, cx)).len(), 1, "no docs yet");

        // The session's list goes out again; the agent answers, then the
        // store reads the inventory.
        cx.update(|cx| {
            rig.store
                .update(cx, |s, cx| s.retry_session_mcp(&rig.key, cx))
        });
        cx.run_until_parked();
        let resume = requests(&rig, "session/resume");
        assert_eq!(resume.len(), 1, "the change is sent");
        rig.rpc
            .handle(&json!({ "id": resume[0]["id"], "result": {} }).to_string());
        cx.run_until_parked();
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        answer(
            &rig,
            cx,
            &read,
            json!({
                "tools": [builtin("read_file"), mcp("search", "docs")],
                "servers": [{ "name": "docs", "origin": "client", "status": "connected", "toolCount": 1 }],
            }),
        );
        let shown = inventory_groups(body(&view, cx));
        assert_eq!(
            shown.iter().map(|g| g.title.as_str()).collect::<Vec<_>>(),
            ["Built-in", "docs"]
        );
        // And it is drawn, without reopening the sheet.
        draw(&rig, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(vcx.debug_bounds("tools-group-server:docs").is_some());
    }

    /// A `toolsChanged` hint reloads the inventory the open view shows.
    #[gpui_kit::test]
    fn tools_changed_while_the_view_is_open(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        rig.show(cx);
        let view = open(&rig, cx);
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        answer(&rig, cx, &read, json!({ "tools": [builtin("read_file")] }));
        cx.update(|cx| {
            rig.store.update(cx, |s, cx| {
                s.on_tools_changed_for_test("test-agent", &json!({ "sessionId": "s" }), cx)
            })
        });
        cx.run_until_parked();
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        answer(
            &rig,
            cx,
            &read,
            json!({ "tools": [builtin("read_file"), builtin("write_file")] }),
        );
        assert_eq!(inventory_groups(body(&view, cx))[0].tools.len(), 2);
    }

    /// Spec "Load failure": the error and a retry instead of an empty list.
    #[gpui_kit::test]
    fn load_failure(cx: &mut gpui_kit::TestAppContext) {
        let rig = rig(cx, Setup::works());
        let view = open(&rig, cx);
        let read = requests(&rig, "_querymt/session/tools").remove(0);
        rig.rpc.handle(
            &json!({ "id": read["id"], "error": { "code": -32002, "message": "session not running" } })
                .to_string(),
        );
        cx.run_until_parked();
        let Body::Failed(error) = body(&view, cx) else {
            panic!("the failure is shown: {:?}", body(&view, cx));
        };
        assert!(error.contains("session not running"), "{error}");
        draw(&rig, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
        assert!(vcx.debug_bounds("tools-error").is_some());
        let retry = vcx.debug_bounds("tools-retry").expect("a retry button");
        vcx.simulate_click(retry.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        let again = requests(&rig, "_querymt/session/tools");
        assert_eq!(again.len(), 1, "the retry reads again");
        answer(
            &rig,
            cx,
            &again[0],
            json!({ "tools": [builtin("read_file")] }),
        );
        assert_eq!(
            inventory_groups(body(&view, cx)).len(),
            1,
            "the list replaces the error"
        );
    }
}
