//! "Add MCP server" dialog and the "Your MCP servers" list of Settings →
//! Connectors (spec `desktop-mcp-servers`, design D10 of
//! `attach-session-mcp-servers`).
//!
//! The task: describe a server the agent can start or reach, save it, and
//! optionally attach it to the session the user is in. The dialog is a short
//! form with one transport at a time (a segmented Command / URL choice);
//! problems show next to the field they belong to, and nothing is closed or
//! lost while a save is in flight. The list shows what a server is (name and
//! command or URL host, never the URL) with edit and delete.
//!
//! The form is an entity, because the dialog builder may run again while it is
//! open: the inputs are created once and captured.

use gpui_kit::Focusable as _;
use gpui_kit::assets::IconName;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::notification::Notification;
use gpui_kit::component::{Sizable as _, StyledExt as _, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit::{self, accent_btn, flat_btn, subtle};
use super::mesh::panel;
use crate::session::open::SessionKey;
use crate::store::AgentsStore;
use crate::store::mcp_servers::{FormErrors, McpForm, McpKind, SavedMcpServer};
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
                self.store.update(cx, |s, cx| {
                    if !s.launch_mcp().contains(&id) {
                        s.toggle_launch_mcp(&id, cx);
                    }
                });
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
                    s.set_session_mcp(&key, selection.clone(), resend, cx)
                });
                true
            })
    });
}

/// The confirmation's title and body: it names the servers the change removes.
fn replace_prompt(names: &[String]) -> (String, String) {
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
// Settings → Connectors: "Your MCP servers"

/// The saved servers, with edit and delete and the action that adds one.
pub(super) fn saved_servers_section(
    store: &Entity<AgentsStore>,
    servers: &[SavedMcpServer],
    p: &Palette,
) -> AnyElement {
    let (border, _) = subtle(p);
    let add = {
        let store = store.clone();
        flat_btn("mcp-add-server", true, true, p)
            .child(kit::icon(IconName::Plus, 14., p.text))
            .child("Add MCP server…")
            .on_click(move |_, window, cx| {
                open_add_dialog(store.clone(), None, window, cx);
            })
            .into_any_element()
    };
    let rows: Vec<AnyElement> = servers
        .iter()
        .enumerate()
        .map(|(ix, server)| {
            let (edit_store, delete_store) = (store.clone(), store.clone());
            let (edit_id, saved) = (server.id.clone(), server.clone());
            h_flex()
                .id(kit::keyed("mcp-saved", server.id.clone()))
                .min_w_0()
                .gap_3()
                .px_3()
                .py_3()
                .when(ix > 0, |el| el.border_t_1().border_color(border))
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
                .into_any_element()
        })
        .collect();
    v_flex()
        .gap_3()
        .child(kit::section_header(
            "Your MCP servers",
            "Servers you attach to sessions from the + menu.",
            Some(add),
            p,
        ))
        .child(if rows.is_empty() {
            panel(p)
                .p_4()
                .text_sm()
                .text_color(p.muted)
                .child("No servers yet.")
                .into_any_element()
        } else {
            v_flex()
                .min_w_0()
                .rounded(px(12.))
                .overflow_hidden()
                .bg(p.card)
                .children(rows)
                .into_any_element()
        })
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::component::WindowExt as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::Value;

    use super::{Entity, McpServerForm, SessionKey, open_add_dialog};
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
        store.runtime_mut_for_test("test-agent").capabilities = Some(serde_json::json!({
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
            .find(|r| r["method"] == "querymt/session/tools")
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
        store.runtime_mut_for_test("test-agent").capabilities = Some(serde_json::json!({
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
            .find(|r| r["method"] == "querymt/session/tools")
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
}
