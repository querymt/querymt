//! Workspace path field (Start composer, New automation) with completion: the
//! workspaces the session list knows about, plus (for an agent on this
//! machine) the folders under the typed path, both fuzzy-matched.
//!
//! Up/Down move the highlight, Enter or a click picks a suggestion, Tab
//! completes into a folder (`path/`) and keeps listing its children, Escape
//! closes the list.

use gpui_kit::assets::IconName;
use gpui_kit::base::ElementExt as _;
use gpui_kit::component::input::{
    Enter, Escape, IndentInline, InputEvent, InputState, MoveDown, MoveUp,
};
use gpui_kit::component::{StyledExt as _, h_flex, v_flex, window_paddings};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit;
use super::smooth_scroll::SmoothScroll;
use crate::store::{AgentsStore, Endpoint};
use crate::theme::{Palette, palette};
use crate::util::workspace_name;

/// Known workspaces shown at most (they come before folders).
const MAX_WORKSPACES: usize = 8;
/// Suggestions shown at most.
const MAX_SUGGESTIONS: usize = 50;
/// Folder names read from one directory at most.
#[cfg(not(target_family = "wasm"))]
const MAX_DIR_ENTRIES: usize = 2000;
const LIST_MAX_H: f32 = 280.;
/// Height of a suggestion.
const ROW_H: f32 = 30.;
/// Gap between the dropdown and the field.
const LIST_GAP: f32 = 4.;
/// Gap between the dropdown and the window's edge.
const LIST_MARGIN: f32 = 8.;

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Suggestion {
    pub path: String,
    /// From the session list's workspaces rather than a directory listing.
    pub workspace: bool,
}

/// `~` expanded to `home` (when known).
fn expand(input: &str, home: Option<&str>) -> String {
    let input = input.trim();
    match (input.strip_prefix('~'), home) {
        (Some(rest), Some(home)) if rest.is_empty() || rest.starts_with('/') => {
            format!(
                "{}{}",
                home.trim_end_matches('/'),
                if rest.is_empty() { "/" } else { rest }
            )
        }
        _ => input.to_string(),
    }
}

/// Directory to list (with a trailing `/`) and the partial name typed after
/// it; `None` unless the input is an absolute path.
fn dir_query(input: &str, home: Option<&str>) -> Option<(String, String)> {
    let expanded = expand(input, home);
    if !expanded.starts_with('/') {
        return None;
    }
    let (base, partial) = expanded.rsplit_once('/')?;
    Some((format!("{base}/"), partial.to_string()))
}

/// Suggestions for `input`: matching workspaces (best first, recency breaks
/// ties), then the folders of `listing` (base dir and names) that match the
/// partial name. Hidden folders only show once a `.` is typed.
fn suggestions(
    input: &str,
    home: Option<&str>,
    workspaces: &[String],
    listing: Option<(&str, &[String])>,
) -> Vec<Suggestion> {
    let query = expand(input, home);
    let typed = query.trim_end_matches('/');
    let candidates: Vec<&String> = workspaces
        .iter()
        .filter(|w| w.trim_end_matches('/') != typed)
        .collect();
    let ws: Vec<&String> = crate::search::rank_tiered(
        &query,
        &candidates,
        |w| vec![workspace_name(w)],
        |w| vec![(*w).clone()],
    )
    .into_iter()
    .map(|(i, _)| candidates[i])
    .collect();
    let mut out: Vec<Suggestion> = ws
        .into_iter()
        .take(MAX_WORKSPACES)
        .map(|w| Suggestion {
            path: w.clone(),
            workspace: true,
        })
        .collect();

    if let (Some((base, partial)), Some((listed, names))) = (dir_query(input, home), listing)
        && listed == base
    {
        let hidden = partial.starts_with('.');
        let candidates: Vec<&String> = names
            .iter()
            // The matcher reads `.` as a separator, so a leading dot is
            // applied here: it selects hidden folders.
            .filter(|n| n.starts_with('.') == hidden)
            .collect();
        let mut dirs: Vec<(u32, &String)> =
            crate::search::rank(&partial, &candidates, |n| vec![(*n).clone()])
                .into_iter()
                .map(|(i, score)| (score, candidates[i]))
                .collect();
        dirs.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.1.to_lowercase().cmp(&b.1.to_lowercase()))
        });
        for (_, name) in dirs {
            let path = format!("{base}{name}");
            if path != typed && !out.iter().any(|s| s.path.trim_end_matches('/') == path) {
                out.push(Suggestion {
                    path,
                    workspace: false,
                });
            }
        }
    }
    out.truncate(MAX_SUGGESTIONS);
    out
}

/// Directory holding `path`, shown dimmed after its name.
fn parent_dir(path: &str) -> String {
    let trimmed = path.trim_end_matches('/');
    match trimmed.rfind('/') {
        Some(0) => "/".into(),
        Some(ix) => trimmed[..ix].into(),
        None => String::new(),
    }
}

/// `host:port` that names this machine.
fn is_loopback(address: &str) -> bool {
    let host = address
        .rsplit_once(':')
        .map_or(address, |(host, _)| host)
        .trim_matches(['[', ']']);
    matches!(host, "" | "localhost" | "::1") || host.starts_with("127.")
}

#[cfg(not(target_family = "wasm"))]
fn list_dirs(base: &str) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(base) else {
        return Vec::new();
    };
    entries
        .filter_map(Result::ok)
        // `Path::is_dir` follows symlinks, so linked folders are offered too.
        .filter(|e| e.path().is_dir())
        .filter_map(|e| e.file_name().into_string().ok())
        .take(MAX_DIR_ENTRIES)
        .collect()
}

/// The browser has no filesystem; [`WorkspaceField::local_fs`] is false there.
#[cfg(target_family = "wasm")]
fn list_dirs(_base: &str) -> Vec<String> {
    Vec::new()
}

#[cfg(not(target_family = "wasm"))]
pub(crate) fn home_dir() -> Option<String> {
    dirs::home_dir().map(|h| h.to_string_lossy().into_owned())
}

#[cfg(target_family = "wasm")]
pub(crate) fn home_dir() -> Option<String> {
    None
}

/// The machine of `agent` (the primary agent when `None`) is this one, so
/// its paths can be checked and completed on the local filesystem.
pub(super) fn local_fs(store: &AgentsStore, agent: Option<&str>) -> bool {
    if cfg!(target_family = "wasm") {
        return false;
    }
    match agent
        .map(str::to_owned)
        .or_else(|| store.primary_agent())
        .and_then(|a| store.config(&a))
        .map(|c| &c.endpoint)
    {
        Some(Endpoint::WebSocket { address, .. }) => is_loopback(address),
        Some(Endpoint::Process { .. }) | None => true,
    }
}

/// What a field tells its owner.
#[derive(Clone, Debug)]
#[cfg_attr(
    target_family = "wasm",
    allow(dead_code, reason = "used by the desktop-only quick panel")
)]
pub(crate) enum WorkspaceEvent {
    /// A suggestion was chosen with Enter or a click (Tab only completes
    /// into it). The input holds the path.
    Picked(String),
}

/// A workspace path input with completion. Owns the completion state; the
/// input itself is shared with whoever reads the path.
pub(crate) struct WorkspaceField {
    store: Entity<AgentsStore>,
    input: Entity<InputState>,
    /// Agent whose machine the path is on; `None`: the primary agent.
    agent: Option<String>,
    /// Dialog look (faint fill, faint focus border) rather than the composer's.
    dialog: bool,
    disabled: bool,
    /// Colours in place of the app's, for a host with a look of its own.
    palette: Option<Palette>,
    /// Suggestions laid out under the field, on the host's surface, instead
    /// of in a dropdown over it (the quick panel, design D17).
    inline: bool,
    /// Height in the window above and below the field, as last drawn: the
    /// dropdown goes where it fits.
    room: (Pixels, Pixels),
    smooth_scroll: SmoothScroll,
    open: bool,
    /// The suggestion an arrow key moved to. `None` until then (and again
    /// after every edit): Enter then takes what is typed, not a suggestion
    /// that merely matches it.
    cursor: Option<usize>,
    scroll: ScrollHandle,
    /// Last folder listing: base dir and folder names.
    dirs: Option<(String, Vec<String>)>,
    /// Directory being listed.
    loading: Option<String>,
    task: Option<Task<()>>,
    _subs: Vec<Subscription>,
}

impl EventEmitter<WorkspaceEvent> for WorkspaceField {}

impl WorkspaceField {
    /// The text field.
    #[cfg(test)]
    pub(crate) fn input_for_test(&self) -> &Entity<InputState> {
        &self.input
    }

    pub(crate) fn new(
        store: Entity<AgentsStore>,
        input: Entity<InputState>,
        dialog: bool,
        smooth_scroll: SmoothScroll,
        cx: &mut Context<Self>,
    ) -> Self {
        let subs = vec![
            cx.subscribe(&input, |this, _, ev: &InputEvent, cx| match ev {
                InputEvent::Change => {
                    this.open = true;
                    this.refresh_dirs(cx);
                    cx.notify();
                }
                InputEvent::Focus => {
                    // List again, so folders created meanwhile show up.
                    this.open = true;
                    this.dirs = None;
                    this.loading = None;
                    this.refresh_dirs(cx);
                    cx.notify();
                }
                InputEvent::Blur => {
                    this.open = false;
                    cx.notify();
                }
                _ => {}
            }),
        ];
        Self {
            store,
            input,
            agent: None,
            dialog,
            disabled: false,
            palette: None,
            inline: false,
            room: Default::default(),
            smooth_scroll,
            open: false,
            cursor: None,
            scroll: ScrollHandle::new(),
            dirs: None,
            loading: None,
            task: None,
            _subs: subs,
        }
    }

    /// Paint with `palette` instead of the app's.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn set_palette(&mut self, palette: Option<Palette>, cx: &mut Context<Self>) {
        if self.palette != palette {
            self.palette = palette;
            cx.notify();
        }
    }

    /// Lay the suggestions out under the field, taking room in the host's
    /// layout, rather than in a dropdown that takes none: a host that sizes
    /// itself to what it lays out (the quick panel) then has room for them.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn set_inline(&mut self, inline: bool) {
        self.inline = inline;
    }

    pub(super) fn set_agent(&mut self, agent: Option<String>, cx: &mut Context<Self>) {
        if self.agent != agent {
            self.agent = agent;
            self.dirs = None;
            cx.notify();
        }
    }

    pub(super) fn set_disabled(&mut self, disabled: bool, cx: &mut Context<Self>) {
        if self.disabled != disabled {
            self.disabled = disabled;
            self.open = false;
            cx.notify();
        }
    }

    /// The agent's machine is this one, so its paths can be completed from
    /// the local filesystem.
    fn local_fs(&self, cx: &App) -> bool {
        self.peer(cx).is_none() && local_fs(self.store.read(cx), self.agent.as_deref())
    }

    /// The mesh peer the Start composer launches on: its paths come from its
    /// sessions, not this machine. Dialog fields always mean the agent.
    fn peer<'a>(&self, cx: &'a App) -> Option<&'a str> {
        (!self.dialog)
            .then(|| self.store.read(cx).launch_state().target.as_deref())
            .flatten()
    }

    /// The last workspace used, saved workspaces, then those of the session
    /// list (local sessions, most recent first). For a mesh peer: the
    /// workspaces of its sessions only.
    fn known_workspaces(&self, cx: &App) -> Vec<String> {
        let store = self.store.read(cx);
        let peer = self.peer(cx);
        let mut sessions: Vec<_> = store
            .all_sessions()
            .into_iter()
            .filter(|s| s.remote.as_ref().map(|r| r.node_id.as_str()) == peer)
            .filter(|s| self.agent.as_ref().is_none_or(|a| &s.agent_id == a))
            .collect();
        sessions.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        let mut out: Vec<String> = Vec::new();
        let own: Vec<&str> = if peer.is_some() {
            Vec::new()
        } else {
            std::iter::once(store.prefs().cwd.as_str())
                .chain(store.prefs().workspaces.iter().map(String::as_str))
                .collect()
        };
        for w in own
            .into_iter()
            .chain(sessions.iter().map(|s| s.group_cwd()))
        {
            if !w.trim().is_empty() && !out.iter().any(|o| o == w) {
                out.push(w.to_string());
            }
        }
        out
    }

    fn items(&self, cx: &App) -> Vec<Suggestion> {
        if !self.open || self.disabled {
            return Vec::new();
        }
        let local = self.local_fs(cx);
        let home = local.then(home_dir).flatten();
        let listing = self
            .dirs
            .as_ref()
            .filter(|_| local)
            .map(|(base, names)| (base.as_str(), names.as_slice()));
        suggestions(
            &self.input.read(cx).value(),
            home.as_deref(),
            &self.known_workspaces(cx),
            listing,
        )
    }

    /// The field changed or gained focus: clear the highlight and list the
    /// typed directory in the background when it is not listed yet.
    fn refresh_dirs(&mut self, cx: &mut Context<Self>) {
        self.cursor = None;
        self.scroll.scroll_to_item(0);
        if !self.local_fs(cx) {
            return;
        }
        let home = home_dir();
        let Some((base, _)) = dir_query(&self.input.read(cx).value(), home.as_deref()) else {
            return;
        };
        if self.dirs.as_ref().is_some_and(|(b, _)| *b == base)
            || self.loading.as_deref() == Some(base.as_str())
        {
            return;
        }
        self.loading = Some(base.clone());
        // Replacing the task drops (cancels) a listing of an older directory.
        self.task = Some(cx.spawn(async move |this, cx| {
            let dir = base.clone();
            let names = cx
                .background_executor()
                .spawn(async move { list_dirs(&dir) })
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.loading.as_deref() == Some(base.as_str()) {
                    this.loading = None;
                }
                this.dirs = Some((base, names));
                cx.notify();
            });
        }));
    }

    fn pick(&mut self, path: String, drill: bool, window: &mut Window, cx: &mut Context<Self>) {
        let value = if drill && !path.ends_with('/') {
            format!("{path}/")
        } else {
            path
        };
        self.input
            .update(cx, |s, cx| s.set_value(value.clone(), window, cx));
        self.open = drill;
        self.refresh_dirs(cx);
        if !drill {
            cx.emit(WorkspaceEvent::Picked(value));
        }
        cx.notify();
    }

    fn move_cursor(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        let len = self.items(cx).len();
        if len == 0 {
            return false;
        }
        let next = match (self.cursor.map(|c| c.min(len - 1)), down) {
            (None, true) => 0,
            (None, false) => len - 1,
            (Some(c), true) => (c + 1) % len,
            (Some(c), false) => (c + len - 1) % len,
        };
        self.cursor = Some(next);
        self.scroll.scroll_to_item(next);
        cx.notify();
        true
    }

    /// Pick the highlighted suggestion; `drill` completes into it instead.
    /// With nothing highlighted, Enter is left alone (false) so the typed
    /// text is used as it is; Tab (`drill`) completes into the first match.
    fn accept(&mut self, drill: bool, window: &mut Window, cx: &mut Context<Self>) -> bool {
        let items = self.items(cx);
        let ix = match self.cursor {
            Some(c) => c,
            None if drill => 0,
            None => return false,
        };
        let Some(item) = items.get(ix.min(items.len().saturating_sub(1))) else {
            return false;
        };
        self.pick(item.path.clone(), drill, window, cx);
        true
    }
}

impl Render for WorkspaceField {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = self.palette.unwrap_or_else(|| *palette(cx));
        let items = self.items(cx);
        let cursor = self.cursor.map(|c| c.min(items.len().saturating_sub(1)));
        let shell = if self.dialog {
            let focused = self.input.read(cx).focus_handle(cx).is_focused(window);
            kit::field_shell(focused, &p).h(kit::rpx(36.))
        } else {
            h_flex().px_2().rounded(kit::rpx(8.)).bg(p.card)
        };
        let field = shell
            .debug_selector(|| "ws-field".into())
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
            .capture_action(cx.listener(|this, _: &Enter, window, cx| {
                if this.accept(false, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &IndentInline, window, cx| {
                if this.accept(true, window, cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &Escape, _, cx| {
                if !this.items(cx).is_empty() {
                    this.open = false;
                    cx.stop_propagation();
                    cx.notify();
                }
            }))
            .child(kit::icon(IconName::FolderSearch, 15., p.dim))
            // A host with a look of its own: the field's placeholder,
            // selection and caret in its colours too.
            .when(self.palette.is_some(), |el| {
                el.child(kit::input_colours(&self.input, &p))
            })
            .child(
                kit::input(&self.input)
                    .appearance(false)
                    // The palette it is drawn in (the quick panel's is dark
                    // whatever the app theme), not the app theme's.
                    .text_color(p.text)
                    .aria_label("Workspace")
                    // The clear button is in the app theme's colours: not
                    // on a host with a look of its own (the quick panel).
                    .cleanable(self.palette.is_none())
                    .disabled(self.disabled)
                    .flex_1(),
            );

        let (hover, text, dim) = (p.card_hover, p.text, p.dim);
        let count = items.len();
        let popover = (!items.is_empty()).then(|| {
            let rows: Vec<AnyElement> = items
                .into_iter()
                .enumerate()
                .map(|(ix, item)| {
                    let path = item.path.clone();
                    h_flex()
                        .id(kit::keyed("ws-suggestion", item.path.clone()))
                        .debug_selector(move || format!("ws-suggestion:{ix}"))
                        .flex_none()
                        .h(kit::rpx(ROW_H))
                        .px_2()
                        .gap_2()
                        .rounded(kit::rpx(6.))
                        .cursor_pointer()
                        .text_size(kit::rpx(12.))
                        .hover(move |s| s.bg(hover))
                        .when(cursor == Some(ix), |el| el.bg(hover))
                        .child(kit::icon(
                            if item.workspace {
                                IconName::FolderClock
                            } else {
                                IconName::Folder
                            },
                            14.,
                            dim,
                        ))
                        .child(
                            div()
                                .debug_selector(move || format!("ws-name:{ix}"))
                                // Gives way last, after the folder.
                                .min_w_0()
                                .max_w(kit::rpx(260.))
                                .truncate()
                                .font_medium()
                                .text_color(text)
                                .child(workspace_name(&item.path)),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(kit::rpx(11.2))
                                .text_color(dim)
                                .child(parent_dir(&item.path)),
                        )
                        .when(item.workspace, |el| {
                            el.child(
                                div()
                                    .debug_selector(move || format!("ws-tag:{ix}"))
                                    .flex_none()
                                    .text_size(kit::rpx(11.))
                                    .text_color(dim)
                                    .child("Workspace"),
                            )
                        })
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.pick(path.clone(), false, window, cx)
                        }))
                        .into_any_element()
                })
                .collect();
            if self.inline {
                // On the host's surface: no box, border or shadow of its own.
                return v_flex()
                    .id("ws-suggestions")
                    .debug_selector(|| "ws-suggestions".into())
                    .mt_1()
                    .max_h(kit::rpx(LIST_MAX_H))
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    // Keep focus in the field, as the dropdown does.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .children(rows)
                    .map(|el| self.smooth_scroll.region("workspace-list", el))
                    .into_any_element();
            }
            // Below the field while it fits there, else where there is more
            // room, and no taller than that.
            let (above, below) = self.room;
            let full = kit::ui_px(cx, LIST_MAX_H);
            let wanted = (kit::ui_px(cx, count as f32 * ROW_H + 8.) + px(1.) * 2.).min(full);
            let fits = wanted <= below;
            let up = !fits && above > below;
            let max_h = if fits {
                full
            } else {
                full.min(above.max(below) - kit::ui_px(cx, LIST_MARGIN))
            };
            deferred(
                v_flex()
                    .id("ws-suggestions")
                    .debug_selector(|| "ws-suggestions".into())
                    .absolute()
                    .map(|el| {
                        let gap = kit::rpx(LIST_GAP);
                        if up {
                            el.bottom(relative(1.)).mb(gap)
                        } else {
                            el.top(relative(1.)).mt(gap)
                        }
                    })
                    .left_0()
                    .right_0()
                    .p_1()
                    .max_h(max_h)
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll)
                    .rounded(kit::rpx(10.))
                    .bg(p.surface)
                    .border_1()
                    .border_color(p.border)
                    .shadow_lg()
                    .occlude()
                    // Keep focus in the field: the shell would take it on
                    // mouse down and the blur would close the list first.
                    .on_mouse_down(MouseButton::Left, |_, window, _| window.prevent_default())
                    .children(rows)
                    .map(|el| self.smooth_scroll.region("workspace-list", el)),
            )
            .with_priority(3)
            .into_any_element()
        });
        let this = cx.entity().downgrade();
        div()
            .relative()
            .w_full()
            .child(field)
            .children(popover)
            .on_prepaint(move |bounds, window, cx| {
                let frame = window_paddings(window);
                let taken = kit::ui_px(cx, LIST_GAP);
                let end = window.viewport_size().height - frame.bottom;
                let room = (
                    bounds.top() - frame.top - taken,
                    end - bounds.bottom() - taken,
                );
                let _ = this.update(cx, |this, cx| {
                    if std::mem::replace(&mut this.room, room) != room && this.open && !this.inline
                    {
                        cx.notify();
                    }
                });
            })
    }
}

#[cfg(test)]
mod tests {
    // Not a glob: `gpui_kit::*` would shadow the `#[test]` attribute.
    use super::{Suggestion, dir_query, is_loopback, parent_dir, suggestions};

    fn paths(items: Vec<Suggestion>) -> Vec<String> {
        items.into_iter().map(|s| s.path).collect()
    }

    #[test]
    fn dir_query_splits_base_and_partial() {
        assert_eq!(dir_query("/", None), Some(("/".into(), "".into())));
        assert_eq!(dir_query("/ho", None), Some(("/".into(), "ho".into())));
        assert_eq!(
            dir_query("/home/iv", None),
            Some(("/home/".into(), "iv".into()))
        );
        assert_eq!(
            dir_query("~/pr", Some("/home/me")),
            Some(("/home/me/".into(), "pr".into()))
        );
        assert_eq!(
            dir_query("~", Some("/home/me/")),
            Some(("/home/me/".into(), "".into()))
        );
        assert_eq!(dir_query("~/x", None), None);
        assert_eq!(dir_query("proj", None), None);
    }

    #[test]
    fn folders_fuzzy_match_the_partial_name() {
        let names: Vec<String> = ["bin", "boot", "home", "projects", ".cache"]
            .map(String::from)
            .to_vec();
        let listing = Some(("/", names.as_slice()));
        assert_eq!(
            paths(suggestions("/", None, &[], listing)),
            ["/bin", "/boot", "/home", "/projects"]
        );
        assert_eq!(
            paths(suggestions("/prj", None, &[], listing)),
            ["/projects"]
        );
        assert_eq!(paths(suggestions("/.c", None, &[], listing)), ["/.cache"]);
        // A listing of another directory is ignored.
        assert!(suggestions("/home/x", None, &[], listing).is_empty());
    }

    #[test]
    fn workspaces_lead_and_match_by_name_or_path() {
        let ws: Vec<String> = ["/w/querymt-gpui", "/w/website"].map(String::from).to_vec();
        let names: Vec<String> = ["querymt-gpui", "qmcp"].map(String::from).to_vec();
        let listing = Some(("/w/", names.as_slice()));
        assert_eq!(paths(suggestions("", None, &ws, None)), ws);
        assert_eq!(
            paths(suggestions("gpui", None, &ws, None)),
            ["/w/querymt-gpui"]
        );
        let got = suggestions("/w/q", None, &ws, listing);
        // The workspace is not repeated as a folder.
        assert_eq!(paths(got.clone()), ["/w/querymt-gpui", "/w/qmcp"]);
        assert!(got[0].workspace && !got[1].workspace);
        // The exact current value is not suggested.
        assert_eq!(
            paths(suggestions("/w/website", None, &ws, None)),
            Vec::<String>::new()
        );
    }

    #[test]
    fn helpers() {
        assert_eq!(parent_dir("/bin"), "/");
        assert_eq!(parent_dir("/a/b/"), "/a");
        assert!(
            is_loopback("127.0.0.1:4000") && is_loopback("localhost:1") && is_loopback("[::1]:9")
        );
        assert!(!is_loopback("lstr:4000"));
    }

    /// The Workspaces page with eight folders to suggest, the second with a
    /// long name.
    fn page(
        cx: &mut gpui_kit::TestAppContext,
    ) -> (
        gpui_kit::AnyWindowHandle,
        gpui_kit::Entity<crate::ui::QmtApp>,
    ) {
        use gpui_kit::AppContext as _;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        store.prefs_mut().workspaces = (0..8)
            .map(|i| match i {
                1 => format!("/clients/{}", "reconciliation-service-".repeat(4)),
                _ => format!("/demo/app-{i}"),
            })
            .collect();
        let store = cx.update(|cx| cx.new(|_| store));
        crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| {
                let mut app = crate::ui::QmtApp::new(store, window, cx);
                app.go(crate::ui::Page::Workspaces, cx);
                app
            })
        })
    }

    /// Press the field, which opens its suggestions.
    fn press_field(cx: &mut gpui_kit::TestAppContext, window: gpui_kit::AnyWindowHandle) {
        let mut vcx = gpui_kit::VisualTestContext::from_window(window, cx);
        let field = vcx.debug_bounds("ws-field").expect("the field");
        vcx.simulate_click(field.center(), gpui_kit::Modifiers::none());
        crate::ui::test_window::settle(cx, window);
    }

    /// The suggestions are inside the window, on the side of the field with
    /// room, and every one is reached with the keyboard and the mouse.
    #[gpui_kit::test]
    fn suggestions_stay_inside_the_window(cx: &mut gpui_kit::TestAppContext) {
        use crate::ui::test_window::{fit, scroll, settle};
        use gpui_kit::{AppContext as _, Modifiers, MouseButton, VisualTestContext, px};
        let (handle, app) = page(cx);
        let bounds = |cx: &mut gpui_kit::TestAppContext, id: &'static str| {
            VisualTestContext::from_window(handle, cx).debug_bounds(id)
        };
        for (at, below) in [
            ((16., 1300., 860.), true),
            ((16., 900., 560.), true),
            // They just fit below.
            ((16., 900., 470.), true),
            ((24., 900., 560.), false),
            ((28., 900., 560.), false),
            ((32., 900., 560.), false),
            ((32., 900., 700.), false),
            // More room below, though not for all of them.
            ((32., 1300., 860.), true),
        ] {
            fit(cx, handle, &app, at);
            let (ui, _, height) = at;
            let rem = ui / 16.;
            press_field(cx, handle);
            let field = bounds(cx, "ws-field").unwrap();
            let list = bounds(cx, "ws-suggestions").expect("suggestions");
            let gap = px(4. * rem);
            if below {
                assert_eq!(list.top(), field.bottom() + gap, "{at:?}: {list:?}");
            } else {
                assert_eq!(list.bottom(), field.top() - gap, "{at:?}: {list:?}");
            }
            assert_eq!((list.left(), list.right()), (field.left(), field.right()));
            assert!(
                list.top() >= px(0.) && list.bottom() <= px(height),
                "{at:?}: {list:?}"
            );
            if ui == 16. {
                assert_eq!(list.size.height, px(250.), "all of them, as they are");
            }

            // Up goes to the last one, Enter takes it.
            VisualTestContext::from_window(handle, cx).simulate_keystrokes("up");
            settle(cx, handle);
            let last = bounds(cx, "ws-suggestion:7").expect("the last one");
            assert!(
                last.top() >= list.top() && last.bottom() <= list.bottom() + px(1.),
                "{at:?}: {last:?} in {list:?}"
            );
            assert_eq!(last.size.height, px(30. * rem));
            VisualTestContext::from_window(handle, cx).simulate_keystrokes("enter");
            settle(cx, handle);
            let value = |cx: &mut gpui_kit::TestAppContext, set: Option<&'static str>| {
                cx.update_window(handle, |_, window, cx| {
                    let input = app.read(cx).workspaces.input_for_test().clone();
                    if let Some(set) = set {
                        input.update(cx, |s, cx| s.set_value(set, window, cx));
                        window.blur(cx);
                    }
                    input.read(cx).value().to_string()
                })
                .unwrap()
            };
            assert_eq!(value(cx, None), "/demo/app-7", "{at:?}");
            assert!(bounds(cx, "ws-suggestions").is_none(), "closed");

            // And with the mouse: scroll to it, click it.
            value(cx, Some(""));
            settle(cx, handle);
            press_field(cx, handle);
            scroll(cx, handle, list.center(), 3000.);
            let last = bounds(cx, "ws-suggestion:7").expect("the last one");
            assert!(
                last.top() >= list.top() && last.bottom() <= list.bottom() + px(1.),
                "{at:?}: {last:?} in {list:?}"
            );
            VisualTestContext::from_window(handle, cx)
                .simulate_click(last.center(), Modifiers::none());
            assert_eq!(value(cx, None), "/demo/app-7", "{at:?}");

            // A press elsewhere closes them and picks nothing.
            value(cx, Some(""));
            settle(cx, handle);
            press_field(cx, handle);
            assert!(bounds(cx, "ws-suggestions").is_some());
            let outside = gpui_kit::point(field.right() + px(8.), list.center().y);
            VisualTestContext::from_window(handle, cx).simulate_mouse_down(
                outside,
                MouseButton::Left,
                Modifiers::none(),
            );
            settle(cx, handle);
            assert!(bounds(cx, "ws-suggestions").is_none(), "{at:?}");
            assert_eq!(value(cx, Some("")), "");
            settle(cx, handle);
        }
    }

    /// A long name gives way in a narrow field, so that the row keeps its
    /// "Workspace" mark; with room it is as wide as ever.
    #[gpui_kit::test]
    fn a_long_name_leaves_room_for_the_mark(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{AppContext as _, VisualTestContext, px};
        let (handle, app) = page(cx);
        for (at, full) in [
            ((16., 1300., 860.), true),
            ((16., 900., 560.), true),
            ((24., 900., 700.), false),
            ((28., 900., 700.), false),
            ((32., 900., 700.), false),
            ((32., 1300., 860.), true),
        ] {
            crate::ui::test_window::fit(cx, handle, &app, at);
            press_field(cx, handle);
            let mut vcx = VisualTestContext::from_window(handle, cx);
            let mut part = |id: &'static str| vcx.debug_bounds(id).expect(id);
            let (row, short_row) = (part("ws-suggestion:1"), part("ws-suggestion:0"));
            let (name, mark) = (part("ws-name:1"), part("ws-tag:1"));
            let rem = at.0 / 16.;
            assert_eq!(row.size, short_row.size, "{at:?}: one line, as the others");
            // The icon in front keeps its place and size.
            assert_eq!(
                name.left(),
                row.left() + px((8. + 14. + 8.) * rem),
                "{at:?}"
            );
            assert!(mark.right() <= row.right(), "{at:?}: {mark:?} in {row:?}");
            assert_eq!(mark, {
                let mut other = part("ws-tag:0");
                other.origin.y = mark.origin.y;
                other
            });
            assert!(name.right() <= mark.left(), "{at:?}: {name:?}, {mark:?}");
            assert!(name.size.width > px(60. * rem), "{at:?}: {name:?}");
            assert_eq!(name.size.width == px(260. * rem), full, "{at:?}: {name:?}");
            cx.update_window(handle, |_, window, cx| window.blur(cx))
                .unwrap();
        }
    }
}
