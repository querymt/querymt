//! "Add MCP server" dialog and the saved servers of the "MCP servers" list of
//! Settings → Connectors (spec `desktop-mcp-servers`, design D10 of
//! `attach-session-mcp-servers`).
//!
//! The task: describe a server the agent can start or reach, save it, and
//! optionally attach it to the session the user is in. The dialog is a short
//! form with one transport at a time (a segmented Command / URL choice);
//! problems show next to the field they belong to, and nothing is closed or
//! lost while a save is in flight. The list shows what a server is (name and
//! command or URL host, never the URL) with edit and delete.
//!
//! From a composer, "Add MCP server…" first shows the saved servers to pick
//! from ([`McpServerPicker`], with search); "New server…" goes on to the form.
//!
//! The form is an entity, because the dialog builder may run again while it is
//! open: the inputs are created once and captured.

use gpui_kit::Focusable as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::{self, accent_btn, flat_btn, subtle};
use super::mcp_composer::McpTarget;
use crate::session::open::SessionKey;
use crate::store::AgentsStore;
use crate::store::mcp_servers::{FormErrors, McpChoice, McpForm, McpKind, SavedMcpServer};
use crate::store::mcp_session::McpAvailability;
use crate::theme::{Palette, palette};

/// One row of a list in the form: a name (or the only text, for arguments)
/// and a value. Rows have their own ids, so removing one keeps the others'
/// inputs and focus.
struct Row {
    id: u32,
    name: Entity<InputState>,
    value: Entity<InputState>,
}

/// What a confirmed form does besides saving.
#[derive(Clone)]
enum Then {
    /// Only save (Settings).
    Save,
    /// Save, then attach to this open session (the session composer).
    Attach(SessionKey),
    /// Save, then check it for the next session (the start page).
    Launch,
}

/// The dialog's content and state.
pub(crate) struct McpServerForm {
    store: Entity<AgentsStore>,
    /// `Some(id)`: editing that saved server.
    editing: Option<String>,
    then: Then,
    kind: McpKind,
    name: Entity<InputState>,
    command: Entity<InputState>,
    url: Entity<InputState>,
    args: Vec<Row>,
    env: Vec<Row>,
    headers: Vec<Row>,
    next_row: u32,
    errors: FormErrors,
    /// Why the stored secrets of the server being edited are not filled in.
    notice: Option<String>,
    /// They could not be read: a value left blank is not saved.
    secrets_unread: bool,
    /// A save is in flight: the form keeps its input and cannot be submitted
    /// again.
    busy: bool,
    _subscriptions: Vec<Subscription>,
}

fn input(
    placeholder: &'static str,
    value: &str,
    window: &mut Window,
    cx: &mut Context<McpServerForm>,
) -> Entity<InputState> {
    let value = value.to_owned();
    cx.new(|cx| {
        InputState::new(window, cx)
            .placeholder(placeholder)
            .default_value(value)
    })
}

impl McpServerForm {
    fn new(
        store: Entity<AgentsStore>,
        editing: Option<String>,
        then: Then,
        initial: McpForm,
        notice: Option<String>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let name = input("docs", &initial.name, window, cx);
        let command = input("/usr/local/bin/docs-mcp", &initial.command, window, cx);
        let url = input("https://example.com/mcp", &initial.url, window, cx);
        let mut form = Self {
            store,
            editing,
            then,
            kind: initial.kind,
            name,
            command,
            url,
            args: Vec::new(),
            env: Vec::new(),
            headers: Vec::new(),
            next_row: 0,
            errors: FormErrors::default(),
            notice,
            secrets_unread: initial.secrets_unread,
            busy: false,
            _subscriptions: Vec::new(),
        };
        for arg in &initial.args {
            let row = form.row("--stdio", arg, "", window, cx);
            form.args.push(row);
        }
        for (name, value) in &initial.env {
            let row = form.row("NAME", name, value, window, cx);
            form.env.push(row);
        }
        for (name, value) in &initial.headers {
            let row = form.row("Authorization", name, value, window, cx);
            form.headers.push(row);
        }
        // Enter in a single-line field confirms, as the primary button does.
        let single_line = [form.name.clone(), form.command.clone(), form.url.clone()];
        for field in single_line {
            let subscription = cx.subscribe_in(&field, window, Self::on_input_event);
            form._subscriptions.push(subscription);
        }
        form
    }

    fn row(
        &mut self,
        name_placeholder: &'static str,
        name: &str,
        value: &str,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Row {
        self.next_row += 1;
        // Variable and header values are secrets: masked, with a reveal
        // toggle. Masking only changes the drawing; `value()` still returns
        // the text.
        let value = input("value", value, window, cx);
        value.update(cx, |state, cx| state.set_masked(true, window, cx));
        Row {
            id: self.next_row,
            name: input(name_placeholder, name, window, cx),
            value,
        }
    }

    fn on_input_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if matches!(event, InputEvent::PressEnter { .. }) {
            self.submit(window, cx);
        }
    }

    fn text(input: &Entity<InputState>, cx: &App) -> String {
        input.read(cx).value().to_string()
    }

    /// What the inputs hold now.
    fn collect(&self, cx: &App) -> McpForm {
        let pair = |row: &Row| (Self::text(&row.name, cx), Self::text(&row.value, cx));
        McpForm {
            name: Self::text(&self.name, cx),
            kind: self.kind,
            command: Self::text(&self.command, cx),
            args: self.args.iter().map(|r| Self::text(&r.name, cx)).collect(),
            env: self.env.iter().map(pair).collect(),
            url: Self::text(&self.url, cx),
            headers: self.headers.iter().map(pair).collect(),
            secrets_unread: self.secrets_unread,
        }
    }

    /// Validate and save; on success close the dialog and, when asked to,
    /// attach the server to the session.
    fn submit(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.busy {
            return;
        }
        let form = self.collect(cx);
        let saving = self.store.update(cx, |s, cx| {
            s.save_mcp_server(self.editing.clone(), form, cx)
        });
        self.busy = true;
        self.errors = FormErrors::default();
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let saved = saving.await;
            let _ = this.update_in(cx, |form, window, cx| match saved {
                Ok(id) => {
                    window.close_dialog(cx);
                    form.finish(id, window, cx);
                }
                Err(errors) => {
                    form.errors = *errors;
                    form.busy = false;
                    cx.notify();
                }
            });
        })
        .detach();
    }

    /// The server is saved: attach it when the dialog was opened from a
    /// session. A failure is reported as a notification, because the dialog
    /// is gone and the server is saved either way.
    fn finish(&mut self, id: String, window: &mut Window, cx: &mut Context<Self>) {
        if self.editing.is_some() {
            // Open sessions that use the edited server got their list again,
            // except those with servers another client attached: sending
            // would remove them, so ask first (Cancel keeps the old settings
            // on the agent until the session's next change or load).
            let waiting: Vec<_> = {
                let store = self.store.read(cx);
                store
                    .edit_needs_confirmation(&id)
                    .into_iter()
                    .map(|key| {
                        let selection = store.mcp_selection(&key);
                        (key, selection)
                    })
                    .collect()
            };
            for (key, selection) in waiting {
                request_selection(self.store.clone(), key, selection, true, window, cx);
            }
        }
        let key = match self.then.clone() {
            Then::Attach(key) => key,
            Then::Launch => {
                self.store.update(cx, |s, cx| s.select_launch_mcp(&id, cx));
                return;
            }
            Then::Save => return,
        };
        let (enabled, mut selection) = {
            let store = self.store.read(cx);
            (
                store.mcp_availability(&key, cx) == McpAvailability::Enabled,
                store.mcp_selection(&key),
            )
        };
        if !enabled {
            window.push_notification(
                Notification::error("Saved, but not attached: the session cannot be changed now."),
                cx,
            );
            return;
        }
        if !selection.contains(&id) {
            selection.push(id);
        }
        // The agent's answer reaches the composer as chips and an error line.
        request_selection(self.store.clone(), key, selection, false, window, cx);
    }

    fn set_kind(&mut self, kind: McpKind, cx: &mut Context<Self>) {
        if self.kind != kind {
            self.kind = kind;
            self.errors = FormErrors::default();
            cx.notify();
        }
    }

    fn submit_label(&self) -> &'static str {
        match (&self.editing, &self.then) {
            (Some(_), _) => "Save",
            (None, Then::Save) => "Add",
            (None, Then::Attach(_) | Then::Launch) => "Add and attach",
        }
    }
}

/// Which list of the form a row belongs to.
#[derive(Clone, Copy)]
enum Group {
    Args,
    Env,
    Headers,
}

impl Group {
    fn label(self) -> &'static str {
        match self {
            Self::Args => "Arguments",
            Self::Env => "Environment variables",
            Self::Headers => "Headers",
        }
    }

    fn add_label(self) -> &'static str {
        match self {
            Self::Args => "Add argument",
            Self::Env => "Add variable",
            Self::Headers => "Add header",
        }
    }

    fn remove_label(self) -> &'static str {
        match self {
            Self::Args => "Remove argument",
            Self::Env => "Remove variable",
            Self::Headers => "Remove header",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::Args => "--stdio",
            Self::Env => "NAME",
            Self::Headers => "Authorization",
        }
    }

    fn add_id(self) -> &'static str {
        match self {
            Self::Args => "mcp-add-arg",
            Self::Env => "mcp-add-env",
            Self::Headers => "mcp-add-header",
        }
    }
}

impl McpServerForm {
    fn rows(&self, group: Group) -> &Vec<Row> {
        match group {
            Group::Args => &self.args,
            Group::Env => &self.env,
            Group::Headers => &self.headers,
        }
    }

    fn add_row(&mut self, group: Group, window: &mut Window, cx: &mut Context<Self>) {
        let row = self.row(group.placeholder(), "", "", window, cx);
        match group {
            Group::Args => self.args.push(row),
            Group::Env => self.env.push(row),
            Group::Headers => self.headers.push(row),
        }
        cx.notify();
    }

    fn remove_row(&mut self, group: Group, id: u32, cx: &mut Context<Self>) {
        let rows = match group {
            Group::Args => &mut self.args,
            Group::Env => &mut self.env,
            Group::Headers => &mut self.headers,
        };
        rows.retain(|r| r.id != id);
        cx.notify();
    }

    /// A labelled field with the problem, if any, under it.
    fn field(
        label: &'static str,
        error: Option<&String>,
        control: impl IntoElement,
        p: &Palette,
    ) -> Div {
        v_flex()
            .gap_1()
            .child(div().text_sm().font_semibold().child(label))
            .child(control)
            .when_some(error.cloned(), |el, error| {
                el.child(div().text_xs().text_color(p.danger).child(error))
            })
    }

    /// Rows of a list: one input per argument, or a name and a value.
    fn list(
        &self,
        group: Group,
        error: Option<&String>,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Div {
        let pairs = !matches!(group, Group::Args);
        let rows = self.rows(group).iter().map(|row| {
            let id = row.id;
            h_flex()
                .gap_2()
                .child(Input::new(&row.name).small().flex_1().min_w_0())
                .when(pairs, |el| {
                    el.child(
                        Input::new(&row.value)
                            .small()
                            .flex_1()
                            .min_w_0()
                            .mask_toggle(),
                    )
                })
                .child(
                    kit::icon_button(
                        kit::keyed("mcp-row-remove", id.to_string()),
                        IconName::X,
                        group.remove_label(),
                    )
                    .on_click(cx.listener(move |this, _, _, cx| this.remove_row(group, id, cx))),
                )
        });
        Self::field(
            group.label(),
            error,
            v_flex().gap_2().children(rows).child(
                h_flex().child(
                    flat_btn(group.add_id(), !self.busy, true, p)
                        .child(kit::icon(IconName::Plus, 14., p.text))
                        .child(group.add_label())
                        .when(!self.busy, |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                this.add_row(group, window, cx)
                            }))
                        }),
                ),
            ),
            p,
        )
    }
}

impl Render for McpServerForm {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *palette(cx);
        let errors = self.errors.clone();
        let command_kind = self.kind == McpKind::Command;
        let kind = segment_choice(self.kind, &p, cx);
        let transport = if command_kind {
            v_flex()
                .gap_3()
                .child(Self::field(
                    "Command",
                    errors.command.as_ref(),
                    Input::new(&self.command),
                    &p,
                ))
                .child(self.list(Group::Args, None, &p, cx))
                .child(self.list(Group::Env, errors.env.as_ref(), &p, cx))
        } else {
            v_flex()
                .gap_3()
                .child(Self::field(
                    "URL",
                    errors.url.as_ref(),
                    Input::new(&self.url),
                    &p,
                ))
                .child(self.list(Group::Headers, errors.headers.as_ref(), &p, cx))
        };
        let busy = self.busy;
        v_flex()
            .id("mcp-server-form")
            .gap_3()
            .when_some(self.notice.clone(), |el, notice| {
                el.child(div().text_sm().text_color(p.muted).child(notice))
            })
            .child(Self::field(
                "Name",
                errors.name.as_ref(),
                Input::new(&self.name),
                &p,
            ))
            .child(kind)
            .child(transport)
            .child(
                div()
                    .text_xs()
                    .text_color(p.muted)
                    .child("The URL, arguments and values are kept in your system’s credential store, not in the app’s settings file."),
            )
            .when_some(errors.secrets.clone(), |el, error| {
                el.child(div().text_sm().text_color(p.danger).child(error))
            })
            .child(
                DialogFooter::new()
                    .child(
                        flat_btn("mcp-form-cancel", !busy, false, &p)
                            .child("Cancel")
                            .when(!busy, |el| {
                                el.on_click(|_, window, cx| window.close_dialog(cx))
                            }),
                    )
                    .child(
                        accent_btn("mcp-form-submit", !busy, false, &p)
                            .debug_selector(|| "mcp-form-submit".to_string())
                            .child(self.submit_label())
                            .when(!busy, |el| {
                                el.on_click(cx.listener(|this, _, window, cx| {
                                    this.submit(window, cx)
                                }))
                            }),
                    ),
            )
    }
}

/// The segmented Command / URL choice.
fn segment_choice(kind: McpKind, p: &Palette, cx: &mut Context<McpServerForm>) -> Div {
    let option = |id: &'static str, label: &'static str, value: McpKind, cx: &mut Context<_>| {
        kit::segment(id, kind == value, p).label(label).on_click(
            cx.listener(move |this: &mut McpServerForm, _, _, cx| this.set_kind(value, cx)),
        )
    };
    v_flex().gap_1().child(
        kit::segment_bar(p)
            .child(option("mcp-kind-command", "Command", McpKind::Command, cx))
            .child(option("mcp-kind-url", "URL", McpKind::Url, cx)),
    )
}

// ---------------------------------------------------------------------------
// Opening

/// Open "Add MCP server". With `attach_to`, confirming reads "Add and
/// attach" and attaches the new server to that session.
pub(crate) fn open_add_dialog(
    store: Entity<AgentsStore>,
    attach_to: Option<SessionKey>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<McpServerForm> {
    let then = attach_to.map_or(Then::Save, Then::Attach);
    let form =
        cx.new(|cx| McpServerForm::new(store, None, then, McpForm::default(), None, window, cx));
    open_dialog("Add MCP server", form.clone(), window, cx);
    form
}

/// Ask the session `key` to have `selection` (saved server ids) attached.
/// A change replaces the whole list on the agent, so when another client
/// attached servers that the change removes, the user confirms first and the
/// dialog names them. A change that sends nothing asks for nothing.
pub(crate) fn request_selection(
    store: Entity<AgentsStore>,
    key: SessionKey,
    selection: Vec<String>,
    resend: bool,
    window: &mut Window,
    cx: &mut App,
) {
    let (elsewhere, unchanged) = {
        let store = store.read(cx);
        (
            store.mcp_elsewhere(&key),
            !resend && selection == store.mcp_selection(&key),
        )
    };
    if elsewhere.is_empty() || unchanged {
        store.update(cx, |s, cx| s.set_session_mcp(&key, selection, resend, cx));
        return;
    }
    let (title, body) = replace_prompt(&elsewhere);
    window.open_alert_dialog(cx, move |alert, _, _| {
        use gpui_kit::component::dialog::DialogButtonProps;
        let (store, key, selection) = (store.clone(), key.clone(), selection.clone());
        // Only the servers the dialog names are agreed to: one another
        // client attaches before the change goes out is asked about again.
        let approved = elsewhere.clone();
        alert
            .title(title.clone())
            .description(body.clone())
            .button_props(
                DialogButtonProps::default()
                    .ok_text("Replace")
                    .cancel_text("Cancel"),
            )
            .show_cancel(true)
            .on_ok(move |_, _, cx| {
                store.update(cx, |s, cx| {
                    s.set_session_mcp_approving(
                        &key,
                        selection.clone(),
                        resend,
                        approved.clone(),
                        cx,
                    )
                });
                true
            })
    });
}

/// The confirmation's title and body: it names the servers the change removes.
pub(super) fn replace_prompt(names: &[String]) -> (String, String) {
    let quoted = names
        .iter()
        .map(|n| format!("“{n}”"))
        .collect::<Vec<_>>()
        .join(", ");
    (
        "Replace servers from another client?".into(),
        format!("This change removes {quoted}, which another client attached to this session."),
    )
}

/// Open "Add MCP server" from the start page: confirming saves the server
/// and checks it for the next session.
pub(crate) fn open_add_dialog_for_launch(
    store: Entity<AgentsStore>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<McpServerForm> {
    let form = cx.new(|cx| {
        McpServerForm::new(
            store,
            None,
            Then::Launch,
            McpForm::default(),
            None,
            window,
            cx,
        )
    });
    open_dialog("Add MCP server", form.clone(), window, cx);
    form
}

/// Open the form for a new server, for `target`'s composer: it attaches
/// what it saves to that session or selects it for the next one; without a
/// target it only saves.
pub(super) fn open_add_form(
    store: Entity<AgentsStore>,
    target: Option<&McpTarget>,
    window: &mut Window,
    cx: &mut App,
) -> Entity<McpServerForm> {
    match target {
        Some(McpTarget::Session(key)) => open_add_dialog(store, Some(key.clone()), window, cx),
        Some(McpTarget::Launch(_)) => open_add_dialog_for_launch(store, window, cx),
        None => open_add_dialog(store, None, window, cx),
    }
}

// ---------------------------------------------------------------------------
// "Add MCP server…": the saved servers first

/// One server in the picker: saved or a connector.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct PickerRow {
    pub(super) id: String,
    pub(super) name: String,
    /// The command or the URL host, never the URL.
    pub(super) summary: String,
    /// Already attached to the session (or selected for the next one): shown
    /// with a check, and not offered again.
    pub(super) attached: bool,
    /// Attached because the session's profile provides this connector, not
    /// because the user attached it: nothing to choose, and the agent keeps it.
    pub(super) from_profile: bool,
}

/// The servers (saved or connectors) whose name or summary contains `query`
/// (any case), in the order of `servers`. A connector without a login says
/// so: attaching it works, but the agent skips it until the user signs in.
/// A connector named in `profile` (the session's profile provides it) counts
/// as attached unless the user attached it too.
pub(super) fn picker_rows(
    servers: &[McpChoice],
    attached: &[String],
    profile: &[String],
    query: &str,
) -> Vec<PickerRow> {
    let query = query.trim().to_lowercase();
    servers
        .iter()
        .filter(|s| {
            query.is_empty()
                || s.name.to_lowercase().contains(&query)
                || s.summary.to_lowercase().contains(&query)
        })
        .map(|s| PickerRow {
            id: s.id.clone(),
            name: s.name.clone(),
            summary: match s.connector {
                Some(false) => format!("{} · needs sign-in", s.summary),
                _ => s.summary.clone(),
            },
            attached: attached.contains(&s.id) || from_profile(s, attached, profile),
            from_profile: from_profile(s, attached, profile),
        })
        .collect()
}

fn from_profile(server: &McpChoice, attached: &[String], profile: &[String]) -> bool {
    server.connector.is_some() && !attached.contains(&server.id) && profile.contains(&server.name)
}

/// "Add MCP server…" when servers are saved: find one and attach it, or
/// go on to the form with "New server…". The task is adding a server the
/// user already described, so the saved ones come first; the list is
/// managed in Settings → Connectors.
pub(crate) struct McpServerPicker {
    store: Entity<AgentsStore>,
    target: McpTarget,
    query: Entity<InputState>,
    /// The highlighted server, as a position among the rows that can be
    /// chosen (not attached yet); Up / Down move it, Enter chooses it.
    cursor: usize,
    /// The list's scroll, kept on the highlighted row.
    scroll: ScrollHandle,
    _subscriptions: Vec<Subscription>,
}

impl McpServerPicker {
    fn new(
        store: Entity<AgentsStore>,
        target: McpTarget,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx.new(|cx| InputState::new(window, cx).placeholder("Search your servers"));
        let _subscriptions = vec![
            cx.subscribe_in(&query, window, Self::on_query_event),
            // The selection and the saved list can change while it is open.
            cx.observe(&store, |_, _, cx| cx.notify()),
        ];
        Self {
            store,
            target,
            query,
            cursor: 0,
            scroll: ScrollHandle::new(),
            _subscriptions,
        }
    }

    /// The rows that can be chosen, as indices into `rows`.
    fn pickable(rows: &[PickerRow]) -> Vec<usize> {
        (0..rows.len()).filter(|&ix| !rows[ix].attached).collect()
    }

    /// The highlighted row, as an index into `rows`.
    fn highlighted(&self, rows: &[PickerRow]) -> Option<usize> {
        let pickable = Self::pickable(rows);
        pickable
            .get(self.cursor.min(pickable.len().saturating_sub(1)))
            .copied()
    }

    fn move_cursor(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let rows = self.rows(cx);
        let pickable = Self::pickable(&rows);
        let len = pickable.len();
        if len == 0 {
            return false;
        }
        let at = self.cursor.min(len - 1);
        self.cursor = if down {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        };
        // The rows are the list's children, so the highlight stays in view.
        self.scroll.scroll_to_item(pickable[self.cursor]);
        cx.notify();
        true
    }

    pub(super) fn rows(&self, cx: &App) -> Vec<PickerRow> {
        let store = self.store.read(cx);
        let profile = match &self.target {
            McpTarget::Session(key) => store.mcp_profile_servers(key),
            McpTarget::Launch(agent) => store.mcp_launch_profile_servers(agent),
        };
        picker_rows(
            &store.mcp_choices(self.target.agent()),
            &self.target.selection(store),
            &profile,
            &McpServerForm::text(&self.query, cx),
        )
    }

    fn on_query_event(
        &mut self,
        _: &Entity<InputState>,
        event: &InputEvent,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match event {
            InputEvent::Change => {
                self.cursor = 0;
                self.scroll.scroll_to_item(0);
                cx.notify();
            }
            // Enter takes the highlighted server (at first the first one the
            // search leaves that is not attached yet).
            InputEvent::PressEnter { .. } => {
                let rows = self.rows(cx);
                if let Some(ix) = self.highlighted(&rows) {
                    self.choose(&rows[ix].id, window, cx);
                }
            }
            _ => {}
        }
    }

    /// Attach saved server `id` the way checking it in the menu does, and
    /// close the picker (first: the change may ask for a confirmation).
    pub(super) fn choose(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        let store = self.store.clone();
        match self.target.clone() {
            McpTarget::Session(key) => {
                let mut selection = store.read(cx).mcp_selection(&key);
                if !selection.iter().any(|s| s == id) {
                    selection.push(id.to_owned());
                }
                request_selection(store, key, selection, false, window, cx);
            }
            McpTarget::Launch(_) => store.update(cx, |s, cx| s.select_launch_mcp(id, cx)),
        }
    }

    /// "New server…": the form, for the same target.
    pub(super) fn new_server(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        window.close_dialog(cx);
        open_add_form(self.store.clone(), Some(&self.target), window, cx);
    }

    fn row_view(
        &self,
        ix: usize,
        row: PickerRow,
        highlighted: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let (border, _) = subtle(p);
        let selector = format!("mcp-pick-{}", row.name);
        let marker = match (&self.target, row.from_profile) {
            (_, true) => "From profile",
            (McpTarget::Session(_), _) => "Attached",
            (McpTarget::Launch(_), _) => "Selected",
        };
        let attached = row.attached;
        let id = row.id.clone();
        h_flex()
            .id(kit::keyed("mcp-pick", row.id))
            .debug_selector(move || selector)
            .min_w_0()
            .gap_3()
            .px_3()
            .py_2()
            .when(ix > 0, |el| el.border_t_1().border_color(border))
            .when(highlighted, |el| el.bg(p.selected))
            .child(kit::icon(IconName::Plug, 15., p.muted))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_sm()
                            .font_semibold()
                            .text_color(p.text)
                            .child(row.name),
                    )
                    .child(
                        div()
                            .truncate()
                            .text_xs()
                            .text_color(p.muted)
                            .child(row.summary),
                    ),
            )
            .when(attached, |el| {
                el.child(
                    h_flex()
                        .flex_none()
                        .gap_1()
                        .text_xs()
                        .text_color(p.muted)
                        .child(kit::icon(IconName::Check, 12., p.muted))
                        .child(marker),
                )
            })
            .when(!attached, |el| {
                let hover = p.card_hover;
                el.cursor_pointer()
                    .hover(move |s| s.bg(hover))
                    .on_click(cx.listener(move |this, _, window, cx| this.choose(&id, window, cx)))
            })
    }
}

impl Render for McpServerPicker {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *palette(cx);
        let rows = self.rows(cx);
        let highlighted = self.highlighted(&rows);
        let list = if rows.is_empty() {
            div()
                .px_3()
                .py_4()
                .text_sm()
                .text_color(p.muted)
                .child("No saved server matches the search.")
                .into_any_element()
        } else {
            let views: Vec<_> = rows
                .into_iter()
                .enumerate()
                .map(|(ix, row)| self.row_view(ix, row, highlighted == Some(ix), &p, cx))
                .collect();
            v_flex()
                .id("mcp-picker-list")
                .min_w_0()
                .max_h(rems(20.))
                .overflow_y_scroll()
                .track_scroll(&self.scroll)
                .rounded(px(12.))
                .bg(p.card)
                .children(views)
                .into_any_element()
        };
        v_flex()
            .id("mcp-server-picker")
            .gap_3()
            // Up / Down move the highlight while the search has focus.
            .capture_action(cx.listener(|this, _: &MoveUp, _, cx| {
                if this.move_cursor(false, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &MoveDown, _, cx| {
                if this.move_cursor(true, cx) {
                    cx.stop_propagation();
                }
            }))
            .child(Input::new(&self.query).prefix(kit::icon(IconName::Search, 14., p.dim)))
            .child(list)
            .child(
                DialogFooter::new()
                    .child(
                        flat_btn("mcp-picker-cancel", true, false, &p)
                            .child("Cancel")
                            .on_click(|_, window, cx| window.close_dialog(cx)),
                    )
                    .child(
                        flat_btn("mcp-picker-new", true, false, &p)
                            .debug_selector(|| "mcp-picker-new".to_string())
                            .child(kit::icon(IconName::Plus, 14., p.text))
                            .child("New server…")
                            .on_click(
                                cx.listener(|this, _, window, cx| this.new_server(window, cx)),
                            ),
                    ),
            )
    }
}

/// Open "Add MCP server" as the picker of the saved servers for `target`.
pub(super) fn open_picker(
    store: Entity<AgentsStore>,
    target: McpTarget,
    window: &mut Window,
    cx: &mut App,
) -> Entity<McpServerPicker> {
    let picker = cx.new(|cx| McpServerPicker::new(store, target, window, cx));
    // The builder may run again while the dialog is open: focus the search once.
    let query = picker.read(cx).query.clone();
    let initial_focus = std::cell::Cell::new(true);
    window.open_dialog(cx, {
        let picker = picker.clone();
        move |dialog, window, cx| {
            if initial_focus.replace(false) {
                query.focus_handle(cx).focus(window, cx);
            }
            dialog
                .title("Add MCP server")
                .width(px(480.))
                .child(picker.clone())
        }
    });
    picker
}

/// Open "Edit MCP server" for saved server `id`, once its stored secrets are
/// read. Does nothing when the server no longer exists.
pub(crate) fn open_edit_dialog(
    store: Entity<AgentsStore>,
    id: String,
    window: &mut Window,
    cx: &mut App,
) {
    let loading = store.update(cx, |s, cx| s.mcp_form(&id, cx));
    window
        .spawn(cx, async move |cx| {
            let Some((initial, notice)) = loading.await else {
                return;
            };
            let _ = cx.update(|window, cx| {
                let form = cx.new(|cx| {
                    McpServerForm::new(store, Some(id), Then::Save, initial, notice, window, cx)
                });
                open_dialog("Edit MCP server", form, window, cx);
            });
        })
        .detach();
}

fn open_dialog(
    title: &'static str,
    form: Entity<McpServerForm>,
    window: &mut Window,
    cx: &mut App,
) {
    // The builder may run again while the dialog is open: focus the name once.
    let name = form.read(cx).name.clone();
    let initial_focus = std::cell::Cell::new(true);
    window.open_dialog(cx, move |dialog, window, cx| {
        if initial_focus.replace(false) {
            name.focus_handle(cx).focus(window, cx);
        }
        dialog.title(title).width(px(520.)).child(form.clone())
    });
}

/// Ask before deleting saved server `server`.
pub(crate) fn confirm_delete(
    store: Entity<AgentsStore>,
    server: &SavedMcpServer,
    window: &mut Window,
    cx: &mut App,
) {
    use gpui_kit::component::dialog::DialogButtonProps;
    let (id, name) = (server.id.clone(), server.name.clone());
    window.open_alert_dialog(cx, move |alert, _, _| {
        let (store, id) = (store.clone(), id.clone());
        alert
            .title(format!("Delete “{name}”?"))
            .description("Its stored secrets are removed. Sessions that use it show it as missing.")
            .button_props(
                DialogButtonProps::default()
                    .ok_text("Delete")
                    .ok_variant(gpui_kit::component::button::ButtonVariant::Danger)
                    .cancel_text("Cancel"),
            )
            .show_cancel(true)
            .on_ok(move |_, window, cx| {
                let deleting = store.update(cx, |s, cx| s.delete_mcp_server(id.clone(), cx));
                window
                    .spawn(cx, async move |cx| {
                        if let Err(err) = deleting.await {
                            let _ = cx.update(|window, cx| {
                                window.push_notification(Notification::error(err), cx);
                            });
                        }
                    })
                    .detach();
                true
            })
    });
}

// ---------------------------------------------------------------------------
// Settings → Connectors: the saved servers of the "MCP servers" list

/// The rows of the saved servers (name, row), with edit and delete; the
/// Connectors tab merges them with the agent's connectors.
pub(super) fn saved_server_rows(
    store: &Entity<AgentsStore>,
    servers: &[SavedMcpServer],
    p: &Palette,
) -> Vec<(String, AnyElement)> {
    servers
        .iter()
        .map(|server| {
            let (edit_store, delete_store) = (store.clone(), store.clone());
            let (edit_id, saved) = (server.id.clone(), server.clone());
            let selector = format!("mcp-saved-{}", server.name);
            let row = h_flex()
                .id(kit::keyed("mcp-saved", server.id.clone()))
                .debug_selector(move || selector)
                .min_w_0()
                .gap_3()
                .px_3()
                .py_3()
                .child(kit::icon(IconName::Plug, 15., p.muted))
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .truncate()
                                .font_semibold()
                                .text_color(p.text)
                                .child(server.name.clone()),
                        )
                        .child(
                            div()
                                .truncate()
                                .text_xs()
                                .text_color(p.muted)
                                .child(server.summary().to_owned()),
                        ),
                )
                .child(
                    kit::icon_button(
                        kit::keyed("mcp-edit", server.id.clone()),
                        IconName::Pencil,
                        "Edit",
                    )
                    .on_click(move |_, window, cx| {
                        open_edit_dialog(edit_store.clone(), edit_id.clone(), window, cx)
                    }),
                )
                .child(
                    kit::icon_button(
                        kit::keyed("mcp-delete", server.id.clone()),
                        IconName::Trash,
                        "Delete",
                    )
                    .on_click(move |_, window, cx| {
                        confirm_delete(delete_store.clone(), &saved, window, cx)
                    }),
                )
                .into_any_element();
            (server.name.clone(), row)
        })
        .collect()
}

/// "Add MCP server…" of Settings: the form, saving only.
pub(super) fn add_server_button(store: &Entity<AgentsStore>, p: &Palette) -> AnyElement {
    let store = store.clone();
    flat_btn("mcp-add-server", true, true, p)
        .child(kit::icon(IconName::Plus, 14., p.text))
        .child("Add MCP server…")
        .on_click(move |_, window, cx| {
            open_add_dialog(store.clone(), None, window, cx);
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::Value;

    use super::{
        Entity, McpServerForm, McpServerPicker, McpTarget, SessionKey, open_add_dialog, open_picker,
    };
    use crate::store::mcp_secrets::testing;
    use crate::ui::QmtApp;

    fn set(
        input: &Entity<gpui_kit::component::input::InputState>,
        text: &'static str,
        window: &mut gpui_kit::Window,
        cx: &mut gpui_kit::App,
    ) {
        input.update(cx, |input, cx| input.set_value(text, window, cx));
    }

    /// Spec "Add and attach from the dialog": confirming saves the server and
    /// sends `session/resume` for the open session with it, without
    /// `replayFrom`.
    #[gpui_kit::test]
    fn add_and_attach_from_the_dialog(cx: &mut gpui_kit::TestAppContext) {
        testing::install_mock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(serde_json::json!({
            "methods": ["querymt/session/tools"],
            "features": { "session_mcp_replace": true },
        }));
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|cx| {
                let mut store = store;
                let view = crate::session::SessionView::new("test-agent", "s", "/w", "S");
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

        let form: Entity<McpServerForm> = cx
            .update_window(handle, |_, window, cx| {
                let form = open_add_dialog(store.clone(), Some(key.clone()), window, cx);
                let (name, command, args) =
                    form.read_with(cx, |f, _| (f.name.clone(), f.command.clone(), f.args.len()));
                assert_eq!(args, 0);
                set(&name, "docs", window, cx);
                set(&command, "/usr/local/bin/docs-mcp", window, cx);
                form.update(cx, |f, cx| f.add_row(super::Group::Args, window, cx));
                let arg = form.read_with(cx, |f, _| f.args[0].name.clone());
                set(&arg, "--stdio", window, cx);
                // A variable value is masked on screen but sent as typed.
                form.update(cx, |f, cx| f.add_row(super::Group::Env, window, cx));
                let (var, value) =
                    form.read_with(cx, |f, _| (f.env[0].name.clone(), f.env[0].value.clone()));
                set(&var, "TOKEN", window, cx);
                set(&value, "secret123", window, cx);
                window.render_frame(cx);
                form
            })
            .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let confirm = vcx
            .debug_bounds("mcp-form-submit")
            .expect("the dialog's confirm button");
        vcx.simulate_click(confirm.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();

        let sent: Vec<Value> = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str(&r).unwrap())
            .collect();
        let resume = sent
            .iter()
            .find(|r| r["method"] == "session/resume")
            .expect("the session is resumed with the server");
        let params = resume["params"].as_object().unwrap();
        assert_eq!(params["sessionId"], "s");
        assert!(!params.contains_key("replayFrom"), "no replay");
        let servers = params["mcpServers"].as_array().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["name"], "docs");
        assert_eq!(servers[0]["command"], "/usr/local/bin/docs-mcp");
        assert_eq!(servers[0]["args"], serde_json::json!(["--stdio"]));
        let env: Value =
            serde_json::from_str(r#"[{ "name": "TOKEN", "value": "secret123" }]"#).unwrap();
        assert_eq!(servers[0]["env"], env);

        // The agent accepts; what it reports for the session says the server
        // is attached. The server is saved and the dialog is gone.
        rpc.handle(&serde_json::json!({ "id": resume["id"], "result": {} }).to_string());
        vcx.run_until_parked();
        let read = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str::<Value>(&r).unwrap())
            .find(|r| r["method"] == "_querymt/session/tools")
            .expect("the inventory is read after the answer");
        let inventory = serde_json::json!({ "sessionId": "s", "tools": [], "leftOut": [], "servers": [
            { "name": "docs", "origin": "client", "status": "connected", "toolCount": 2 } ] });
        rpc.handle(&serde_json::json!({ "id": read["id"], "result": inventory }).to_string());
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            let store = store.read(cx);
            let saved = store.saved_mcp_servers();
            assert_eq!(saved.len(), 1);
            assert_eq!(saved[0].name, "docs");
            assert_eq!(store.mcp.attached(&key), [saved[0].id.clone()]);
            assert!(!window.has_active_dialog(cx), "the dialog closed");
        });
        drop(form);
    }

    /// Spec "Change replaces servers attached elsewhere": checking `docs`
    /// while the agent reports `search` from another client asks first, and
    /// after the confirmation the resume carries only `docs`.
    #[gpui_kit::test]
    fn change_replaces_servers_attached_elsewhere(cx: &mut gpui_kit::TestAppContext) {
        use crate::store::mcp_servers::McpForm;
        testing::install_mock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(serde_json::json!({
            "methods": ["querymt/session/tools"],
            "features": { "session_mcp_replace": true },
        }));
        let (rpc, requests) = store.rpc_for_test("test-agent");
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|cx| {
                let mut store = store;
                let view = crate::session::SessionView::new("test-agent", "s", "/w", "S");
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
        let requests_now = || -> Vec<Value> {
            std::iter::from_fn(|| requests.try_recv().ok())
                .map(|r| serde_json::from_str(&r).unwrap())
                .collect()
        };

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
        let docs_id = futures::executor::block_on(saving).expect("saved");

        // Another client attached `search`: the agent reports it.
        cx.update(|cx| store.update(cx, |s, cx| s.request_tools(&key, cx).detach()));
        cx.run_until_parked();
        let read = requests_now()
            .into_iter()
            .find(|r| r["method"] == "_querymt/session/tools")
            .expect("the inventory is read");
        let inventory = serde_json::json!({ "sessionId": "s", "tools": [], "leftOut": [],
            "servers": [{ "name": "search", "origin": "client", "status": "connected",
                         "toolCount": 2 }] });
        rpc.handle(&serde_json::json!({ "id": read["id"], "result": inventory }).to_string());
        cx.run_until_parked();

        // The user checks `docs`: asked first, nothing sent yet.
        cx.update_window(handle, |_, window, cx| {
            super::request_selection(
                store.clone(),
                key.clone(),
                vec![docs_id.clone()],
                false,
                window,
                cx,
            )
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.run_until_parked();
        assert!(
            !requests_now()
                .iter()
                .any(|r| r["method"] == "session/resume"),
            "nothing is sent before the confirmation"
        );
        vcx.update(|window, cx| assert!(window.has_active_dialog(cx), "asks for confirmation"));
        assert!(
            super::replace_prompt(&["search".to_owned()])
                .1
                .contains("“search”")
        );

        // Confirmed: the list goes out with `docs` only.
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        let resume = requests_now()
            .into_iter()
            .find(|r| r["method"] == "session/resume")
            .expect("the resume goes out after the confirmation");
        let servers = resume["params"]["mcpServers"].as_array().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["name"], "docs");
    }

    // -----------------------------------------------------------------------
    // The picker

    type Requests = async_channel::Receiver<String>;

    /// The app on session `s` of an agent that replaces servers, with saved
    /// servers `names` (stdio, command `/bin/<name>`), in that order.
    fn picker_app(
        cx: &mut gpui_kit::TestAppContext,
        names: &[&str],
    ) -> (
        gpui_kit::AnyWindowHandle,
        Entity<crate::store::AgentsStore>,
        Requests,
        Vec<String>,
    ) {
        use crate::store::mcp_servers::McpForm;
        testing::install_mock();
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(serde_json::json!({
            "methods": ["querymt/session/tools"],
            "features": { "session_mcp_replace": true },
        }));
        let (_rpc, requests) = store.rpc_for_test("test-agent");
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|cx| {
                let mut store = store;
                let view = crate::session::SessionView::new("test-agent", "s", "/w", "S");
                store.install_main_for_test(view, cx);
                store
            });
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        let store = cx.update(|cx| app.read(cx).store.clone());
        let mut ids = Vec::new();
        for name in names {
            let saving = cx.update(|cx| {
                store.update(cx, |s, cx| {
                    s.save_mcp_server(
                        None,
                        McpForm {
                            name: (*name).into(),
                            command: format!("/bin/{name}"),
                            ..McpForm::default()
                        },
                        cx,
                    )
                })
            });
            cx.run_until_parked();
            ids.push(futures::executor::block_on(saving).expect("saved"));
        }
        // Saving may have sent nothing, but start from a clean slate.
        while requests.try_recv().is_ok() {}
        (handle, store, requests, ids)
    }

    fn open_picker_for(
        handle: gpui_kit::AnyWindowHandle,
        store: &Entity<crate::store::AgentsStore>,
        target: McpTarget,
        cx: &mut gpui_kit::TestAppContext,
    ) -> Entity<McpServerPicker> {
        cx.update_window(handle, |_, window, cx| {
            let picker = open_picker(store.clone(), target, window, cx);
            window.render_frame(cx);
            picker
        })
        .unwrap()
    }

    /// Spec "Attach a saved server from the picker": choosing `search` sends
    /// the session's list with it, and the picker closes.
    #[gpui_kit::test]
    fn attach_a_saved_server_from_the_picker(cx: &mut gpui_kit::TestAppContext) {
        let (handle, store, requests, _) = picker_app(cx, &["docs", "search"]);
        let key = SessionKey::new("test-agent", "s");
        let _picker = open_picker_for(handle, &store, McpTarget::Session(key), cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("mcp-pick-docs").is_some(),
            "docs is listed"
        );
        let search = vcx
            .debug_bounds("mcp-pick-search")
            .expect("search is listed");
        vcx.simulate_click(search.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        let resume = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str::<Value>(&r).unwrap())
            .find(|r| r["method"] == "session/resume")
            .expect("the session is resumed with the server");
        let servers = resume["params"]["mcpServers"].as_array().unwrap();
        assert_eq!(servers.len(), 1);
        assert_eq!(servers[0]["name"], "search");
        vcx.update(|window, cx| assert!(!window.has_active_dialog(cx), "the picker closed"));
    }

    /// Spec "Find a saved server by name": the search keeps the servers whose
    /// name (or command / host) contains the text, in any case.
    #[gpui_kit::test]
    fn find_a_saved_server_by_name(cx: &mut gpui_kit::TestAppContext) {
        let (handle, store, _requests, ids) = picker_app(cx, &["docs", "search"]);
        let key = SessionKey::new("test-agent", "s");
        let picker = open_picker_for(handle, &store, McpTarget::Session(key), cx);
        let names = |cx: &mut gpui_kit::TestAppContext| {
            picker.read_with(cx, |p, cx| {
                p.rows(cx).into_iter().map(|r| r.name).collect::<Vec<_>>()
            })
        };
        assert_eq!(names(cx), ["docs", "search"]);
        cx.update_window(handle, |_, window, cx| {
            let query = picker.read(cx).query.clone();
            set(&query, "SEA", window, cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(names(cx), ["search"]);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("mcp-pick-docs").is_none(),
            "docs is not drawn"
        );
        assert!(vcx.debug_bounds("mcp-pick-search").is_some());

        // The command matches too; nothing matching says so.
        let saved = cx.update(|cx| store.read(cx).mcp_choices("test-agent"));
        let rows = |q: &str| super::picker_rows(&saved, &ids[..1], &[], q);
        assert_eq!(rows("/bin/doc").len(), 1);
        assert!(rows("/bin/doc")[0].attached, "docs is marked attached");
        assert!(!rows("")[1].attached);
        assert!(rows("nothing").is_empty());
    }

    /// The start page: choosing a server selects it for the next session and
    /// sends nothing; one already selected is marked and not offered again.
    #[gpui_kit::test]
    fn picker_on_the_start_page(cx: &mut gpui_kit::TestAppContext) {
        let (handle, store, requests, ids) = picker_app(cx, &["docs"]);
        let picker = open_picker_for(handle, &store, McpTarget::Launch("test-agent".into()), cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let docs = vcx.debug_bounds("mcp-pick-docs").expect("docs is listed");
        vcx.simulate_click(docs.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|_, cx| assert_eq!(store.read(cx).launch_mcp("test-agent"), ids));
        assert!(
            !std::iter::from_fn(|| requests.try_recv().ok()).any(|r| r.contains("session/resume")),
            "nothing is sent for the next session"
        );
        let rows = picker.read_with(&vcx, |p, cx| p.rows(cx));
        assert!(rows[0].attached, "selected now");
    }

    /// Spec "Connectors are offered like saved servers", in the picker: a
    /// connector is one more row (its host, and that it needs sign-in), and
    /// choosing it attaches it with the OAuth marker.
    #[gpui_kit::test]
    fn connector_in_the_picker(cx: &mut gpui_kit::TestAppContext) {
        let (handle, store, requests, _) = picker_app(cx, &["docs"]);
        crate::ui::mcp_composer::tests::list_linear(&store, cx, false);
        let key = SessionKey::new("test-agent", "s");
        let picker = open_picker_for(handle, &store, McpTarget::Session(key), cx);
        let rows: Vec<(String, String)> = picker.read_with(cx, |p, cx| {
            p.rows(cx)
                .into_iter()
                .map(|r| (r.name, r.summary))
                .collect()
        });
        assert_eq!(
            rows,
            [
                ("docs".into(), "/bin/docs".into()),
                ("linear".into(), "mcp.linear.app · needs sign-in".into())
            ]
        );
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let linear = vcx
            .debug_bounds("mcp-pick-linear")
            .expect("linear is listed");
        vcx.simulate_click(linear.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        let resume = std::iter::from_fn(|| requests.try_recv().ok())
            .map(|r| serde_json::from_str::<Value>(&r).unwrap())
            .find(|r| r["method"] == "session/resume")
            .expect("the session is resumed with the connector");
        let server = &resume["params"]["mcpServers"][0];
        assert_eq!(server["name"], "linear");
        assert_eq!(server["url"], "https://mcp.linear.app/mcp");
        assert_eq!(server["_meta"]["querymt"]["auth"]["type"], "oauth");
    }

    /// Spec "Connector of the session's profile": a connector the agent
    /// provides itself is attached, from the profile, and cannot be chosen;
    /// one the user attached stays a normal attached row.
    #[test]
    fn connector_of_the_sessions_profile() {
        use crate::store::mcp_servers::McpChoice;
        let choices = [
            McpChoice {
                id: "mcp-docs".into(),
                name: "docs".into(),
                summary: "/bin/docs".into(),
                connector: None,
            },
            McpChoice {
                id: "connector:linear".into(),
                name: "linear".into(),
                summary: "mcp.linear.app".into(),
                connector: Some(true),
            },
        ];
        let profile = ["linear".to_string()];
        let rows = super::picker_rows(&choices, &[], &profile, "");
        assert_eq!(
            rows.iter()
                .map(|r| (r.name.as_str(), r.attached, r.from_profile))
                .collect::<Vec<_>>(),
            [("docs", false, false), ("linear", true, true)]
        );
        assert_eq!(
            McpServerPicker::pickable(&rows),
            [0],
            "linear cannot be chosen"
        );
        // The user attached it too (it overrides the profile's entry).
        let attached = ["connector:linear".to_string()];
        let rows = super::picker_rows(&choices, &attached, &profile, "");
        assert_eq!(
            (rows[1].attached, rows[1].from_profile),
            (true, false),
            "attached by the user"
        );
        // A saved server of the same name is not the profile's.
        let rows = super::picker_rows(&choices, &[], &["docs".to_string()], "");
        assert!(!rows[0].attached);
    }

    /// By keyboard: the search has focus, Down moves the highlight past the
    /// first server, Enter chooses the highlighted one.
    #[gpui_kit::test]
    fn pick_by_keyboard(cx: &mut gpui_kit::TestAppContext) {
        let (handle, store, _requests, ids) = picker_app(cx, &["docs", "search", "web"]);
        let _picker = open_picker_for(handle, &store, McpTarget::Launch("test-agent".into()), cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        vcx.run_until_parked();
        vcx.simulate_keystrokes("down");
        vcx.simulate_keystrokes("enter");
        vcx.run_until_parked();
        vcx.update(|window, cx| {
            assert_eq!(
                store.read(cx).launch_mcp("test-agent"),
                [ids[1].clone()],
                "search"
            );
            assert!(!window.has_active_dialog(cx), "the picker closed");
        });
    }

    /// Spec "Add and attach from the dialog", from the picker: "New server…"
    /// replaces the picker with the form for the same session.
    #[gpui_kit::test]
    fn new_server_from_the_picker(cx: &mut gpui_kit::TestAppContext) {
        let (handle, store, _requests, _) = picker_app(cx, &["docs"]);
        let key = SessionKey::new("test-agent", "s");
        let _picker = open_picker_for(handle, &store, McpTarget::Session(key), cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("mcp-form-submit").is_none(),
            "the picker first"
        );
        let new = vcx.debug_bounds("mcp-picker-new").expect("New server…");
        vcx.simulate_click(new.center(), gpui_kit::Modifiers::none());
        vcx.run_until_parked();
        vcx.update(|window, cx| window.render_frame(cx));
        assert!(
            vcx.debug_bounds("mcp-pick-docs").is_none(),
            "the picker is closed"
        );
        assert!(
            vcx.debug_bounds("mcp-form-submit").is_some(),
            "the form is open"
        );
    }
}
