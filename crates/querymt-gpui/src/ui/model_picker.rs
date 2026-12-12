//! The model picker: search, "Recent", models grouped by provider
//! with context size, input modalities and mesh node, and the reasoning-effort
//! control (design D12).
//!
//! One component serves the main window (Start, Session, Setup and the
//! delegate dialog) and the quick panel. What a pick does depends on its
//! [`Target`]: a session's model is set by the picker itself; for a launch
//! the picker only reports the choice, so the caller decides where it goes
//! (Start, setup and the quick panel make it the launch mode's model).
//!
//! The target also names the agent mode (`gpui-mode-models`), only to resolve
//! the current model of a launch (`launch_model(agent, mode)`). With no search
//! the first group, "Recent", is the current model, then the agent's recent
//! picks (`recent_models`, or the delegate's own), five rows at most. The
//! highlight is a selection key, not a row number, so it survives a changed
//! list; the mouse moves it, and it starts on the first recent row that is
//! not the current model. While searching, matches are one flat list without
//! headings, ordered by match quality alone; a recent pick does not move up.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    DeleteToBeginningOfLine, DeleteToPreviousWordStart, Input, InputEvent, InputState, MoveDown,
    MoveUp,
};
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::kit::{self, ButtonExt as _};
use super::smooth_scroll::SmoothScroll;
use crate::session::open::{OpenSession, SessionKey};
use crate::store::{AgentsStore, LAUNCH_REASONING, Model};
use crate::theme::{Palette, palette};

mod recipes;

/// Rows shown per provider group before "N more" (searching shows everything).
const GROUP_ROW_LIMIT: usize = 40;

/// Label of the recent group.
const RECENT: &str = "Recent";

/// Most rows of the recent group, the current model included.
const RECENT_ROWS: usize = 5;

/// Height of the fades at the list's scrolled edges.
const EDGE_FADE_H: f32 = 14.;

/// What a pick applies to.
#[derive(Clone)]
pub(crate) enum Target {
    /// The model of this session: the picker sets it.
    Session(Entity<OpenSession>),
    /// The model of a session about to start on `agent`: the picker only
    /// reports the choice. `local` when that session runs on `agent`'s own
    /// node, so its accounts and mesh grants pay for the model. `mode` is
    /// the launch mode, `None` where no mode applies (a delegate's route).
    /// `delegate` is the delegate whose route is chosen, with the session
    /// that owns it, so a recipe download can route it when it completes.
    Launch {
        agent: String,
        local: bool,
        mode: Option<String>,
        delegate: Option<(SessionKey, String)>,
    },
}

impl Target {
    /// The agent whose models are listed.
    pub(crate) fn agent(&self, cx: &App) -> String {
        match self {
            Self::Session(session) => session.read(cx).key.agent.to_string(),
            Self::Launch { agent, .. } => agent.clone(),
        }
    }
}

/// What the picker tells its owner.
#[derive(Clone, Debug)]
pub(crate) enum ModelPickerEvent {
    /// A model was chosen, by selection key ([`Model::key`]). A session
    /// target has already been changed.
    Picked { key: String },
}

/// How [`ModelPicker::card`] is framed.
pub(crate) enum PickerFrame {
    /// A card of its own, `width` wide and at most `max_h` tall (the main
    /// window's modal).
    Card { width: Pixels, max_h: Pixels },
    /// No frame: it fills what it is placed in and lies on that surface (the
    /// quick panel, design D17). `probe` (a measuring canvas of the host,
    /// absolutely placed) goes over the whole sheet; see
    /// [`ModelPicker::sheet_height`].
    #[cfg_attr(target_family = "wasm", allow(dead_code))]
    // used by the desktop-only quick panel
    Sheet { probe: AnyElement },
}

/// Space under the last row, inside the rows' scrolling box.
const LIST_PAD_BOTTOM: f32 = 8.;

/// Model rows a sheet makes room for; the rest scroll (search narrows them).
#[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
const SHEET_MODEL_ROWS: usize = 5;

/// Longest provider error shown in the picker; the agent log has it whole.
const LISTING_ERROR_CHARS: usize = 140;

/// "Could not list `provider` models: …", on one line and shortened.
fn listing_error_line(provider: &str, error: &str) -> String {
    let first = error.lines().next().unwrap_or_default().trim();
    let shown: String = first.chars().take(LISTING_ERROR_CHARS).collect();
    let ellipsis = if shown.len() < first.len() || error.lines().nth(1).is_some() {
        "…"
    } else {
        ""
    };
    format!("Could not list {provider} models: {shown}{ellipsis}")
}

/// Presentation snapshot of the reasoning-effort control.
struct ReasoningControl {
    /// Session config option to update; `None` edits the launch preference.
    config_id: Option<String>,
    current: String,
    /// `(value, label)` pairs, in display order.
    choices: Vec<(String, String)>,
    /// A change was sent and the agent has not confirmed it yet.
    pending: bool,
}

pub(crate) struct ModelPicker {
    store: Entity<AgentsStore>,
    /// Search field.
    query: Entity<InputState>,
    open: bool,
    target: Option<Target>,
    /// The reasoning-effort control is shown in the modal. A host that must
    /// not touch the launch preference turns it off for launch targets.
    launch_reasoning: bool,
    /// Recent models to list instead of the agent's own (a delegate's).
    recent: Option<Vec<Model>>,
    /// The selection key shown as chosen instead of the target's own.
    /// `Some(None)`: nothing is chosen.
    selected: Option<Option<String>>,
    /// The model the highlight is on, by selection key. `None` when the
    /// picker opens or the search changes, until [`Self::rows`] pins the row
    /// where the highlight starts; an arrow key or the mouse moves it. When
    /// that model is no longer listed, the highlight goes back to where it
    /// starts and stays there, so it does not jump if the model returns.
    cursor: RefCell<Option<String>>,
    /// Scroll the highlighted row into view at the next [`Self::rows`].
    reveal_cursor: Cell<bool>,
    /// Colours in place of the app's, for a host with a look of its own.
    palette: Option<Palette>,
    /// Scroll position of the list in [`Self::card`].
    scroll: ScrollHandle,
    /// Index, among the list's children, of the row that ends the first
    /// [`SHEET_MODEL_ROWS`] models (headings count as children, not models).
    /// `None`: fewer models than that, so the whole list is wanted.
    sheet_cap: Rc<Cell<Option<usize>>>,
    /// The group headings of the last [`Self::rows`], for the sticky copy.
    headings: RefCell<Vec<Heading>>,
    /// Scroll offset of the last render, to re-render the sticky heading.
    seen_offset: Rc<Cell<f32>>,
    /// The last rows were shown in [`Self::pinned_list`]: a heading is
    /// pinned over the list's top.
    pinned: Cell<bool>,
    smooth_scroll: SmoothScroll,
    /// Recipe previews and details (`recipes.rs`).
    recipe_ui: recipes::RecipeUi,
    _subs: Vec<Subscription>,
}

/// A group heading among the list's rows.
#[derive(Clone)]
struct Heading {
    /// Index among the list's children.
    row: usize,
    label: String,
    /// Provider whose icon it shows; `None`: the Recent group.
    provider: Option<String>,
    count: usize,
    /// The provider's account, when it reported one and the group lists the
    /// agent's own models (a mesh peer's run on the peer's account).
    account: Option<querymt::plugin::ProviderAccount>,
    /// A mesh peer's group, when this machine pays: what all its models share.
    remote: Option<crate::store::remote_usage::RemoteUsage>,
}

/// What a group of the list holds.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
enum Kind {
    /// The recently used models.
    Recent,
    /// The "Recipes" group.
    Recipes,
    /// One provider's models (on one node).
    Provider,
    /// Every search match, without a heading.
    Flat,
}

/// A group of models before the list cuts it.
struct Section {
    label: String,
    kind: Kind,
    models: Vec<Model>,
}

/// One group as the list shows it.
struct Group {
    label: String,
    kind: Kind,
    /// The models listed, at most [`GROUP_ROW_LIMIT`] unless searching.
    shown: Vec<Model>,
    /// Models left out, for the "N more" row.
    hidden: usize,
}

/// How a model row differs from its neighbours.
struct RowShape<'a> {
    /// Name the provider (the flat search list has no headings).
    show_provider: bool,
    /// The key shown as chosen, and the key the highlight is on.
    selected: Option<&'a str>,
    cursor: Option<&'a str>,
    /// The usage meter at the row's end, when the row carries one.
    usage: Option<AnyElement>,
}

/// A row that can be highlighted.
struct Pickable {
    key: String,
    /// Index among the list's children (headings and "N more" rows count).
    child: usize,
    /// In the recent group.
    recent: bool,
}

impl EventEmitter<ModelPickerEvent> for ModelPicker {}

impl ModelPicker {
    /// The search field.
    #[cfg(test)]
    pub(crate) fn query_for_test(&self) -> &Entity<InputState> {
        &self.query
    }

    /// The key shown as chosen.
    #[cfg(test)]
    pub(crate) fn selected_key_for_test(&self, cx: &App) -> Option<String> {
        self.selected_key(&self.agent(cx)?, cx)
    }

    pub(crate) fn new(
        store: Entity<AgentsStore>,
        smooth_scroll: SmoothScroll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx
            .new(|cx| InputState::new(window, cx).placeholder("Search models, providers, nodes…"));
        let subs =
            vec![cx.subscribe_in(
                &query,
                window,
                |this, _, ev: &InputEvent, window, cx| match ev {
                    InputEvent::PressEnter { .. } => this.pick_cursor(window, cx),
                    InputEvent::Change => {
                        // A new list: the highlight starts again (not when the text is the
                        // same, as after Enter on a recipe that starts its download).
                        let value = this.query.read(cx).value().to_string();
                        if std::mem::replace(&mut this.recipe_ui.seen_value, value.clone()) != value
                        {
                            *this.cursor.get_mut() = None;
                            *this.recipe_ui.wanted.get_mut() = None;
                            this.reveal_cursor.set(true);
                        }
                        this.on_query_changed(cx);
                        cx.notify();
                    }
                    _ => {}
                },
            )];
        Self {
            store,
            query,
            open: false,
            target: None,
            launch_reasoning: true,
            recent: None,
            selected: None,
            cursor: RefCell::new(None),
            reveal_cursor: Cell::new(false),
            palette: None,
            scroll: ScrollHandle::new(),
            sheet_cap: Rc::new(Cell::new(None)),
            headings: RefCell::default(),
            seen_offset: Rc::default(),
            pinned: Cell::new(false),
            smooth_scroll,
            recipe_ui: recipes::RecipeUi::default(),
            _subs: subs,
        }
    }

    /// Show the reasoning-effort control for launch targets too (default).
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub(crate) fn with_launch_reasoning(mut self, shown: bool) -> Self {
        self.launch_reasoning = shown;
        self
    }

    /// Paint with `palette` instead of the app's.
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub(crate) fn set_palette(&mut self, palette: Option<Palette>) {
        self.palette = palette;
    }

    /// The colours the picker paints with: its own, else the app's.
    fn colours(&self, cx: &App) -> Palette {
        self.palette.unwrap_or_else(|| *palette(cx))
    }

    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub(crate) fn is_open(&self) -> bool {
        self.open
    }

    /// What the next pick applies to; `None` while there is nothing to pick for.
    pub(crate) fn set_target(&mut self, target: Option<Target>) {
        self.target = target;
    }

    /// Recent models and the chosen key to show instead of the target's own.
    pub(crate) fn set_overrides(
        &mut self,
        recent: Option<Vec<Model>>,
        selected: Option<Option<String>>,
    ) {
        self.recent = recent;
        self.selected = selected;
    }

    /// The agent whose models are listed.
    pub(crate) fn agent(&self, cx: &App) -> Option<String> {
        self.target.as_ref().map(|t| t.agent(cx))
    }

    fn direct_payer(target: &Target, store: &AgentsStore, cx: &App) -> bool {
        match target {
            Target::Launch { local, .. } => *local,
            Target::Session(session) => {
                let v = &session.read(cx).view;
                store
                    .session_summary(&v.agent_id, &v.session_id)
                    .is_some_and(|s| s.remote.is_none())
            }
        }
    }

    /// Open the picker on `target` with an empty search.
    pub(crate) fn open(&mut self, target: Target, window: &mut Window, cx: &mut Context<Self>) {
        let agent = target.agent(cx);
        self.store
            .update(cx, |s, cx| s.load_accounts(&agent, false, cx));
        self.target = Some(target);
        self.open = true;
        self.recipe_ui.preview = None;
        self.recipe_ui.details = None;
        self.recipe_ui.trust = None;
        self.recipe_ui.trust_seq += 1;
        *self.cursor.get_mut() = None;
        self.clear_query(window, cx);
        self.query.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Close the picker; true when it was open.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) -> bool {
        // Escape in a recipe's details goes back to the list first.
        if self.open && (self.leave_trust(cx) || self.leave_details(cx)) {
            return true;
        }
        *self.recipe_ui.wanted.borrow_mut() = None;
        let was = std::mem::replace(&mut self.open, false);
        if was {
            self.recipe_ui.trust_seq += 1;
            cx.notify();
        }
        was
    }

    /// Empty the search field; the highlight goes back to where it starts.
    pub(crate) fn clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query
            .update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
        // The field's change event (if any) is not a new search by the user.
        self.recipe_ui.seen_value.clear();
        self.restart_highlight();
    }

    /// Put the highlight back where it starts, and scroll it into view at
    /// the next [`Self::rows`] (a host showing the list anew).
    pub(crate) fn restart_highlight(&mut self) {
        *self.cursor.get_mut() = None;
        self.reveal_cursor.set(true);
    }

    /// The scroll handle of the list, for hosts that render [`Self::rows`]
    /// in their own scroller: the keyboard highlight scrolls it into view.
    pub(crate) fn scroll_handle(&self) -> ScrollHandle {
        self.scroll.clone()
    }

    /// Put the keyboard focus in the search field.
    pub(crate) fn focus_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query.update(cx, |s, cx| s.focus(window, cx));
    }

    /// Choose a model by selection key: a session target changes its model
    /// and the picker closes; either way the owner is told.
    pub(crate) fn pick(&mut self, key: String, cx: &mut Context<Self>) {
        // A recipe does what its state allows: use, download, or nothing.
        if let Some((_, info)) = self.recipe_of_key(&key, cx) {
            self.activate_recipe(key, info, cx);
            return;
        }
        self.pick_model(key, cx);
    }

    /// [`Self::pick`] of a model that can be chosen now.
    fn pick_model(&mut self, key: String, cx: &mut Context<Self>) {
        // A trust request still out was for another recipe: its answer no longer acts.
        self.recipe_ui.trust_seq += 1;
        // Another model was chosen for this target: a download that waits to be chosen for
        // it no longer is (a pick waiting for another session, mode or delegate is kept).
        if let Some(agent) = self.agent(cx)
            && let Some(target) = self.pick_target(cx)
        {
            self.store
                .update(cx, |s, _| s.forget_pending_pick(&agent, &target));
        }
        if let Some(Target::Session(session)) = self.target.clone() {
            self.store.update(cx, |s, cx| {
                s.set_session_option(&session, "model", &key, cx)
            });
            self.open = false;
        }
        cx.emit(ModelPickerEvent::Picked { key });
        cx.notify();
    }

    /// The groups as the list shows them.
    fn groups(&self, cx: &App) -> Vec<Group> {
        // A preview, the details or the question about a pinned build replace the list.
        if self.preview_shown() || self.trust_shown() {
            return Vec::new();
        }
        self.sections(cx)
            .into_iter()
            .map(|section| {
                let Section {
                    label,
                    kind,
                    mut models,
                } = section;
                let shown = if matches!(kind, Kind::Provider | Kind::Recipes) {
                    models.len().min(GROUP_ROW_LIMIT)
                } else {
                    models.len()
                };
                let hidden = models.len() - shown;
                models.truncate(shown);
                Group {
                    label,
                    kind,
                    shown: models,
                    hidden,
                }
            })
            .collect()
    }

    /// The rows that can be picked, top to bottom: selection key and the
    /// index of the row among the list's children (headers and "N more" rows
    /// count there).
    fn pickable(&self, cx: &App) -> Vec<Pickable> {
        Self::pickable_of(&self.groups(cx))
    }

    /// [`Self::pickable`] of groups already built.
    fn pickable_of(groups: &[Group]) -> Vec<Pickable> {
        let mut out = Vec::new();
        let mut child = 0;
        for group in groups {
            if group.kind != Kind::Flat {
                child += 1; // the group's header
            }
            for m in &group.shown {
                out.push(Pickable {
                    key: m.key(),
                    child,
                    recent: group.kind == Kind::Recent,
                });
                child += 1;
            }
            if group.hidden > 0 {
                child += 1;
            }
        }
        out
    }

    /// Where the keyboard is among `pickable` rows: where an arrow key put
    /// it, else on the chosen model, else on the first.
    fn cursor_at(&self, pickable: &[Pickable], cx: &App) -> usize {
        if let Some(at) = self
            .cursor
            .borrow()
            .as_ref()
            .and_then(|key| pickable.iter().position(|r| r.key == *key))
        {
            return at;
        }
        if pickable.is_empty() || !self.query.read(cx).value().trim().is_empty() {
            return 0;
        }
        let selected = self
            .agent(cx)
            .and_then(|agent| self.selected_key(&agent, cx));
        pickable
            .iter()
            .position(|r| r.recent && Some(&r.key) != selected.as_ref())
            .or_else(|| {
                let selected = selected.as_ref()?;
                pickable.iter().position(|r| r.key == *selected)
            })
            .unwrap_or(0)
    }

    /// Up and Down in the search field; wraps around. False when there is
    /// nothing to move over.
    fn move_cursor(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        if self.trust_shown() {
            self.move_trust_choice(cx);
            return true;
        }
        if self.details_shown() {
            self.move_details_row(down, cx);
            return true;
        }
        let pickable = self.pickable(cx);
        let len = pickable.len();
        if len == 0 {
            return false;
        }
        *self.recipe_ui.wanted.borrow_mut() = None;
        let at = self.cursor_at(&pickable, cx);
        let to = if down {
            (at + 1) % len
        } else {
            (at + len - 1) % len
        };
        *self.cursor.get_mut() = Some(pickable[to].key.clone());
        // On the first row show its group's header too.
        if to == 0 {
            self.scroll.scroll_to_item(0);
        } else if !self.reveal_row(pickable[to].child) {
            self.scroll.scroll_to_item(pickable[to].child);
        }
        cx.notify();
        true
    }

    /// Scroll so row `ix` (a child of the list) is in view below the
    /// heading pinned over its group, not under it. `false` while the rows
    /// are not laid out yet (the caller then scrolls to the row's edge).
    fn reveal_row(&self, ix: usize) -> bool {
        // Without a pinned heading the row's edge is enough.
        if !self.pinned.get() {
            return false;
        }
        let headings = self.headings.borrow();
        let Some(heading) = headings.iter().rfind(|h| h.row < ix) else {
            return false;
        };
        let origin = self.scroll.bounds().top();
        let view = f32::from(self.scroll.bounds().size.height);
        let place = |ix: usize| {
            self.scroll
                .bounds_for_item(ix)
                .map(|b| (f32::from(b.top() - origin), f32::from(b.size.height)))
        };
        let (Some((top, height)), Some((heading_top, heading_h))) = (place(ix), place(heading.row))
        else {
            return false;
        };
        let scrolled = -f32::from(self.scroll.offset().y);
        let max = f32::from(self.scroll.max_offset().y);
        let to = if top + height > scrolled + view {
            // Below the list (moving down): its bottom at the list's bottom.
            Some(top + height - view)
        } else if ix == heading.row + 1 {
            // Its group's first row: show the group's own heading with it.
            (heading_top < scrolled).then_some(heading_top)
        } else if top < scrolled + heading_h {
            // Under (or above) the heading pinned at the top.
            Some(top - heading_h)
        } else {
            None
        };
        if let Some(to) = to {
            self.scroll
                .set_offset(point(px(0.), -px(to.clamp(0., max.max(0.)))));
        }
        true
    }

    /// Enter in the search field: the row the keyboard is on.
    fn pick_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        // The question about a pinned build: the button the arrow keys are on ("Cancel" until
        // the user moves to "Trust and continue").
        if self.trust_shown() {
            self.enter_trust(cx);
            return;
        }
        if self.details_shown() {
            self.pick_details_row(cx);
            return;
        }
        if self.preview_shown() {
            self.enter_preview(window, cx);
            return;
        }
        let pickable = self.pickable(cx);
        let at = self.cursor_at(&pickable, cx);
        if let Some(row) = pickable.into_iter().nth(at) {
            self.pick(row.key, cx);
        }
    }

    /// Models for the picker: "Recent" first (when not searching), then
    /// grouped by provider (and node). While searching, models and groups
    /// follow the match order, best first.
    fn sections(&self, cx: &App) -> Vec<Section> {
        let query = self.query.read(cx).value().trim().to_string();
        let Some(agent) = self.agent(cx) else {
            return vec![];
        };
        let store = self.store.read(cx);
        // Rows and headings name a node by its name, else its short peer id.
        let named = |m: &Model| Model {
            node: store.model_node_name(&agent, m),
            ..m.clone()
        };
        let mut sections: Vec<Section> = Vec::new();
        let mut taken = std::collections::HashSet::new();
        let recipes_on = store.supports_recipes(&agent);
        // A previewed recipe that is already saved is shown as its row.
        if let Some(id) = self.saved_preview_id() {
            let models: Vec<Model> = store
                .models(&agent)
                .iter()
                .filter(|m| {
                    m.recipe()
                        .is_some_and(|r| r.id == id && r.variant.is_none())
                })
                .map(named)
                .collect();
            return vec![Section {
                label: String::new(),
                kind: Kind::Flat,
                models,
            }];
        }
        // A cached file whose default recipe is listed has no row of its own; recipes are
        // rows of the "Recipes" group (and, while searching, of the flat list).
        let listed: std::collections::HashSet<&str> =
            store.models(&agent).iter().map(|m| m.id.as_str()).collect();
        let covered = |m: &Model| {
            recipes_on
                && m.default_recipe()
                    .is_some_and(|id| listed.contains(id.as_str()))
        };
        if query.is_empty() {
            // The current model first, then the delegate's own recent models
            // or the agent's recent picks. A covered file stays as the current model (a
            // profile's own model runs as the file), but not as a recent pick.
            let mut models: Vec<Model> = Vec::new();
            let current = self
                .selected_key(&agent, cx)
                .and_then(|key| crate::store::find_model(store.models(&agent), &key).cloned());
            if let Some(current) = current {
                models.push(named(&current));
            }
            let candidates: Vec<Model> = match &self.recent {
                Some(recent) => recent.clone(),
                None => store.recent_models(&agent).into_iter().cloned().collect(),
            };
            for m in candidates {
                if models.len() == RECENT_ROWS {
                    break;
                }
                if covered(&m) || models.iter().any(|x| x.key() == m.key()) {
                    continue;
                }
                models.push(named(&m));
            }
            if !models.is_empty() {
                taken.extend(models.iter().map(Model::key));
                sections.push(Section {
                    label: RECENT.to_string(),
                    kind: Kind::Recent,
                    models,
                });
            }
        }
        if recipes_on && query.is_empty() {
            let mut ready: Vec<Model> = Vec::new();
            let mut missing: Vec<Model> = Vec::new();
            // Rows whose provider's build does not support the recipe come last.
            let mut unsupported: Vec<Model> = Vec::new();
            for m in store.models(&agent) {
                let Some(info) = m.recipe().filter(|r| r.variant.is_none()) else {
                    continue;
                };
                if taken.contains(&m.key()) {
                    continue;
                }
                let shown = match store.recipe_row_state(&agent, &info) {
                    crate::store::recipes::RowState::Ready => true,
                    _ => info.fit != "no" || info.state == "downloading",
                };
                if !shown {
                    continue;
                }
                match store.recipe_row_state(&agent, &info) {
                    _ if info.unsupported() => unsupported.push(named(m)),
                    crate::store::recipes::RowState::Ready => ready.push(named(m)),
                    _ => missing.push(named(m)),
                }
            }
            let title = |m: &Model| {
                (
                    m.recipe()
                        .map(|r| r.title.to_lowercase())
                        .unwrap_or_default(),
                    m.provider.clone(),
                )
            };
            ready.sort_by_key(|m| title(m));
            missing.sort_by_key(|m| title(m));
            unsupported.sort_by_key(|m| title(m));
            ready.extend(missing);
            ready.extend(unsupported);
            if !ready.is_empty() {
                sections.push(Section {
                    label: "Recipes".to_string(),
                    kind: Kind::Recipes,
                    models: ready,
                });
                taken.extend(
                    sections
                        .last()
                        .into_iter()
                        .flat_map(|s| s.models.iter().map(Model::key)),
                );
            }
        }
        let models: Vec<Model> = store
            .models(&agent)
            .iter()
            .filter(|m| !taken.contains(&m.key()))
            .filter(|m| !covered(m))
            // Without a search the recipes are in their own group, not under a provider.
            .filter(|m| !(recipes_on && query.is_empty() && m.recipe().is_some()))
            .map(named)
            .collect();
        // The model's own names lead; its id (which repeats the provider as
        // a prefix), provider and node only describe where it is served.
        let ranked = crate::search::rank_tiered(
            &query,
            &models,
            |m| {
                let mut names = vec![m.label.clone(), m.model.clone()];
                if let Some(info) = m.recipe() {
                    names.push(info.row_title());
                    names.push(info.model_file);
                }
                names
            },
            |m| {
                let mut fields = vec![m.id.clone(), m.provider.clone()];
                if let Some(info) = m.recipe() {
                    fields.push(info.id);
                    fields.extend(Some(info.model_repo).filter(|r| !r.is_empty()));
                }
                fields.extend(m.node.clone());
                fields.extend(m.node_id.clone());
                fields
            },
        );
        if !query.is_empty() {
            // One list, best first: `rank_tiered` orders by match quality, ties
            // in catalog order.
            let models: Vec<Model> = ranked.iter().map(|&(ix, _)| models[ix].clone()).collect();
            sections.push(Section {
                label: String::new(),
                kind: Kind::Flat,
                models,
            });
            return sections;
        }
        // Grouped by provider and node ID: two nodes whose names (or short
        // IDs) read the same stay apart. The name is only the heading.
        // `None`: the Recent group, which no model's key matches.
        let mut keys: Vec<Option<(String, Option<String>)>> = vec![None; sections.len()];
        for (ix, _) in ranked {
            let m = &models[ix];
            let key = Some((m.provider.clone(), m.node_id.clone()));
            match keys.iter().position(|k| *k == key) {
                Some(at) => {
                    sections[at].models.push(m.clone());
                }
                None => {
                    let label = match &m.node {
                        Some(node) => format!("{} · {node}", m.provider),
                        None => m.provider.clone(),
                    };
                    keys.push(key);
                    sections.push(Section {
                        label,
                        kind: Kind::Provider,
                        models: vec![m.clone()],
                    });
                }
            }
        }
        sections
    }

    /// The key shown as chosen.
    fn selected_key(&self, agent: &str, cx: &App) -> Option<String> {
        if let Some(selected) = &self.selected {
            return selected.clone();
        }
        let store = self.store.read(cx);
        match &self.target {
            Some(Target::Session(session)) => store.session_model_key(&session.read(cx).view),
            Some(Target::Launch { mode, .. }) => {
                let mode = mode.as_deref().unwrap_or_else(|| store.prefs().mode());
                store.launch_model(agent, mode).map(Model::key)
            }
            None => None,
        }
    }

    /// The picker's rows: "Recent", then models grouped by provider (and
    /// node), with context size, modalities and mesh node. Shared by the
    /// modal, setup and the delegate dialog.
    pub(crate) fn rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.colours(cx);
        if self.trust_shown() {
            return self.trust_rows(&p, cx);
        }
        if self.details_shown() {
            return self.details_rows(&p, cx);
        }
        if self.preview_shown() {
            return self.preview_rows(&p, cx);
        }
        let groups = self.groups(cx);
        let Some(agent) = self.agent(cx) else {
            return Vec::new();
        };
        let direct = self
            .target
            .as_ref()
            .is_some_and(|t| Self::direct_payer(t, self.store.read(cx), cx));
        if direct {
            let remote: Vec<_> = groups
                .iter()
                .flat_map(|g| &g.shown)
                .filter(|m| m.node_id.is_some())
                .cloned()
                .collect();
            if !remote.is_empty() {
                let store = self.store.clone();
                let agent = agent.clone();
                cx.defer(move |cx| {
                    store.update(cx, |s, cx| s.load_remote_usage(&agent, &remote, cx))
                });
            }
        }
        // The list is built once per frame; the rows, the highlight and its
        // reveal all read this one copy.
        let pickable = Self::pickable_of(&groups);
        // A recipe just added gets the highlight as soon as the list has its row.
        let wanted = self.recipe_ui.wanted.borrow().clone();
        if let Some(key) = wanted
            && pickable.iter().any(|r| r.key == key)
        {
            *self.cursor.borrow_mut() = Some(key);
            *self.recipe_ui.wanted.borrow_mut() = None;
            self.reveal_cursor.set(true);
        }
        let at = self.cursor_at(&pickable, cx);
        // The highlighted model left the list: the highlight goes back to
        // where it starts, and is brought into view like on opening.
        let lost = !pickable.is_empty()
            && self
                .cursor
                .borrow()
                .as_ref()
                .is_some_and(|key| !pickable.iter().any(|r| r.key == *key));
        if lost {
            self.reveal_cursor.set(true);
        }
        let cursor = pickable.get(at).map(|row| row.key.clone());
        // Pin the highlight to the model it is drawn on: a later change of
        // the list (a refresh, a node joining or leaving) leaves it there.
        if cursor.is_some() && *self.cursor.borrow() != cursor {
            *self.cursor.borrow_mut() = cursor.clone();
        }
        let store = self.store.read(cx);
        let refreshing = store
            .runtime(&agent)
            .is_some_and(|rt| rt.pending.contains("models"));
        // Selection keys: the same model on two machines is two rows.
        let selected = self.selected_key(&agent, cx);
        let total = pickable.len();

        // Recent and the flat search list have no provider heading of their
        // own. Where a provider's heading is missing, its shared budget goes
        // on just its first row.
        let mut shared_usage_shown: std::collections::HashSet<_> = groups
            .iter()
            .filter(|g| g.kind == Kind::Provider)
            .map(|g| {
                let m = &g.shown[0];
                (m.provider.clone(), m.node_id.clone())
            })
            .collect();
        let mut rows: Vec<AnyElement> = Vec::new();
        let mut headings = Vec::new();
        let mut models_listed = 0;
        let mut sheet_cap = None;
        for Group {
            label,
            kind,
            shown: models,
            hidden,
        } in groups
        {
            // Only a provider group has a heading usage; the flat search
            // list may be empty.
            let provider = (kind == Kind::Provider).then(|| models[0].provider.clone());
            let node_id = models.first().and_then(|m| m.node_id.clone());
            let account = provider
                .as_ref()
                .filter(|_| node_id.is_none())
                .and_then(|provider| {
                    self.store
                        .read(cx)
                        .runtime(&agent)?
                        .auth_state
                        .accounts
                        .account(provider)
                        .cloned()
                });
            let remote = provider
                .as_ref()
                .filter(|_| direct)
                .zip(node_id.as_deref())
                .and_then(|(provider, peer)| {
                    self.store
                        .read(cx)
                        .remote_provider_usage(&agent, peer, provider)
                });
            if kind != Kind::Flat {
                let heading = Heading {
                    row: rows.len(),
                    label: label.clone(),
                    provider,
                    count: models.len() + hidden,
                    account,
                    remote,
                };
                rows.push(Self::heading(&heading, &p).into_any_element());
                headings.push(heading);
            }
            let shared = kind != Kind::Provider;
            for m in models.iter() {
                let row_key = format!("{label}:{}", m.key());
                let store = self.store.read(cx);
                let usage = if m.node_id.is_none() {
                    if shared && shared_usage_shown.insert((m.provider.clone(), None)) {
                        store
                            .runtime(&agent)
                            .and_then(|rt| rt.auth_state.accounts.account(&m.provider))
                            .and_then(|account| Self::usage_indicator(&row_key, account, &p))
                    } else {
                        None
                    }
                } else if direct {
                    let remote = if shared
                        && shared_usage_shown.insert((m.provider.clone(), m.node_id.clone()))
                    {
                        store.remote_usage(&agent, m)
                    } else {
                        store.remote_model_usage(&agent, m)
                    };
                    remote.and_then(|usage| {
                        let id = kit::keyed("remote-usage", row_key.clone());
                        let selector = format!("remote-usage:{}", m.id);
                        Some(Self::remote_meter(usage, id, selector, 24., &p)?.into_any_element())
                    })
                } else {
                    None
                };
                rows.push(self.model_row(
                    m,
                    &label,
                    RowShape {
                        show_provider: kind == Kind::Flat,
                        selected: selected.as_deref(),
                        cursor: cursor.as_deref(),
                        usage,
                    },
                    &p,
                    cx,
                ));
                models_listed += 1;
                if models_listed == SHEET_MODEL_ROWS {
                    sheet_cap = Some(rows.len() - 1);
                }
            }
            if hidden > 0 {
                rows.push(
                    div()
                        .px_2()
                        .py_1()
                        .text_xs()
                        .text_color(p.dim)
                        .child(format!("{hidden} more — search to narrow down"))
                        .into_any_element(),
                );
            }
        }
        self.sheet_cap.set(sheet_cap);
        *self.headings.borrow_mut() = headings;
        if self.reveal_cursor.take() {
            // Where the highlight starts: in view when the picker opens.
            match pickable.get(at) {
                Some(row) if row.child > SHEET_MODEL_ROWS => self.scroll.scroll_to_item(row.child),
                _ => self.scroll.scroll_to_item(0),
            }
        }
        // Until `pinned_list` frames these rows.
        self.pinned.set(false);
        if total == 0 {
            rows.push(
                div()
                    .p_6()
                    .text_sm()
                    .text_color(p.dim)
                    .text_center()
                    .child(if refreshing {
                        "Loading models…"
                    } else {
                        "No models match your search."
                    })
                    .into_any_element(),
            );
        }
        rows
    }

    fn model_row(
        &self,
        m: &Model,
        label: &str,
        shape: RowShape,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        if let Some(info) = m.recipe() {
            return self.recipe_row(m, &info, label, shape, p, cx);
        }
        let untuned = self.untuned(m, cx);
        let id = m.key();
        let RowShape {
            show_provider,
            selected,
            cursor,
            usage,
        } = shape;
        let is_selected = selected == Some(id.as_str());
        let is_cursor = cursor == Some(id.as_str());
        let hover = p.card_hover;
        let provider = show_provider.then(|| m.provider.clone());
        let row_key = format!("{label}:{id}");
        let hover_key = id.clone();
        let known = !m.modalities.is_empty();
        let modalities: Vec<String> = if known {
            m.modalities.clone()
        } else {
            vec!["text".into()]
        };
        let context_tip = match m.context {
            Some(t) => format!("{t} token context window"),
            None => "Context size unknown".to_string(),
        };
        let detail_color = if is_selected { p.muted } else { p.dim };
        let p = *p;
        h_flex()
            .id(kit::keyed("model-row", row_key.clone()))
            .cursor_pointer()
            .gap_3()
            .px_2p5()
            .py_1p5()
            .rounded(px(8.))
            .cursor_pointer()
            .items_start()
            .when(is_selected, |el| el.bg(p.card))
            .when(is_cursor, |el| el.bg(hover))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap_0p5()
                    .child(
                        h_flex()
                            .gap_1p5()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .truncate()
                                    .when(is_selected, |el| el.text_color(p.accent))
                                    .child(m.label.clone()),
                            )
                            .when(is_selected, |el| {
                                el.child(kit::icon(IconName::Check, 12., p.accent))
                            }),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(p.dim)
                            .font_family(kit::mono_family(cx))
                            .truncate()
                            .child(m.id.clone()),
                    ),
            )
            .child(
                v_flex()
                    .items_end()
                    .gap_1()
                    .flex_none()
                    .text_xs()
                    .text_color(detail_color)
                    .child(
                        h_flex()
                            .gap_2p5()
                            .children(usage)
                            .when_some(provider, |el, provider| {
                                el.child(
                                    h_flex()
                                        .gap_1()
                                        .child(kit::provider_icon(&provider, 11., detail_color))
                                        .child(provider),
                                )
                            })
                            .when_some(m.node.clone(), |el, node| {
                                el.child(
                                    h_flex()
                                        .gap_1()
                                        .child(kit::icon(IconName::Network, 11., detail_color))
                                        .child(div().max_w(px(88.)).truncate().child(node.clone()))
                                        .id(kit::keyed("model-node", row_key.clone()))
                                        .tooltip(move |w, cx| {
                                            kit::wrap_tip(node.clone()).build(w, cx)
                                        }),
                                )
                            })
                            .when(untuned, |el| {
                                el.child(
                                    div()
                                        .id(kit::keyed("model-untuned", row_key.clone()))
                                        .child("Untuned")
                                        .tooltip(move |window, cx| {
                                            kit::wrap_tip(
                                                "No recipe covers this file: it runs with llama.cpp's defaults."
                                                    .to_string(),
                                            )
                                            .build(window, cx)
                                        }),
                                )
                            })
                            .child(
                                h_flex()
                                    .id(kit::keyed("model-ctx", row_key.clone()))
                                    .cursor_pointer()
                                    .gap_1()
                                    .tooltip(move |window, cx| {
                                        kit::wrap_tip(context_tip.clone()).build(window, cx)
                                    })
                                    .child(kit::icon(IconName::Gauge, 12., detail_color))
                                    .child(m.context_short()),
                            ),
                    )
                    .child(
                        h_flex()
                            .gap_1()
                            .children(modalities.into_iter().map(|modality| {
                                let tip = if known {
                                    format!("Supports {modality} input")
                                } else {
                                    "Model modalities unknown".to_string()
                                };
                                div()
                                    .id(kit::keyed(
                                        "model-modality",
                                        format!("{row_key}:{modality}"),
                                    ))
                                    .cursor_pointer()
                                    .tooltip(move |window, cx| {
                                        kit::wrap_tip(tip.clone()).build(window, cx)
                                    })
                                    .child(kit::icon(
                                        kit::modality_icon(&modality),
                                        13.,
                                        detail_color,
                                    ))
                            })),
                    ),
            )
            // The highlight follows the mouse. Not `on_hover`: that fires
            // too when rows scroll under a resting pointer.
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if this.cursor.get_mut().as_deref() != Some(hover_key.as_str()) {
                    *this.cursor.get_mut() = Some(hover_key.clone());
                    // The user moved the highlight: a recipe just added no longer takes it.
                    *this.recipe_ui.wanted.get_mut() = None;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| this.pick(id.clone(), cx)))
            .into_any_element()
    }

    /// A group's heading: icon, label and model count.
    fn heading(h: &Heading, p: &Palette) -> Div {
        let icon: AnyElement = match &h.provider {
            Some(provider) => kit::provider_icon(provider, 12., p.dim),
            None => kit::icon(IconName::Clock, 12., p.dim).into_any_element(),
        };
        h_flex()
            .gap_1p5()
            .px_2()
            .pt_3()
            .pb_1()
            .text_xs()
            .font_semibold()
            .text_color(p.dim)
            .child(icon)
            .child(h.label.clone())
            .child(div().text_color(p.border_strong).child(h.count.to_string()))
            .children(
                h.account
                    .as_ref()
                    .and_then(|account| Self::usage_indicator(h.provider.as_deref()?, account, p)),
            )
            .children(h.remote.clone().and_then(|usage| {
                let id = kit::keyed("remote-heading-usage", h.label.clone());
                let selector = format!("remote-heading-usage:{}", h.label);
                Some(
                    Self::remote_meter(usage, id, selector, 40., p)?
                        .ml_auto()
                        .font_normal(),
                )
            }))
    }

    /// A remote budget's busiest limit: a short bar and its percentage, or an
    /// alert icon once a limit blocks. Sources, limits and resets are in the
    /// tooltip.
    fn remote_meter(
        usage: crate::store::remote_usage::RemoteUsage,
        id: ElementId,
        selector: String,
        bar: f32,
        p: &Palette,
    ) -> Option<Stateful<Div>> {
        use crate::store::accounts::{UsageLevel, percent_label};
        let (_, limit) = usage.headline?;
        let level = UsageLevel::of(&limit);
        let color = kit::usage_color(level, p);
        let tip = usage.details.join("\n");
        let state = if limit.reached { "blocked" } else { "meter" };
        let selector = format!("{selector}:{state}");
        Some(
            h_flex()
                .id(id)
                .debug_selector(move || selector.clone())
                .gap_1p5()
                .whitespace_nowrap()
                .when(limit.reached, |el| {
                    el.child(kit::icon(IconName::CircleAlert, 13., color))
                })
                .when(!limit.reached, |el| {
                    el.child(
                        div()
                            .w(px(bar))
                            .child(kit::usage_bar(limit.used_percent, color, p)),
                    )
                    .child(
                        div()
                            .text_color(if level == UsageLevel::Normal {
                                p.dim
                            } else {
                                color
                            })
                            .child(percent_label(limit.used_percent)),
                    )
                })
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx)),
        )
    }

    /// The provider's busiest limit at the heading's end, coloured as it
    /// nears or reaches its cap; the whole snapshot in its tooltip.
    fn usage_indicator(
        key: &str,
        account: &querymt::plugin::ProviderAccount,
        p: &Palette,
    ) -> Option<AnyElement> {
        use crate::store::accounts::{
            UsageLevel, headline_limit, now_secs, percent_label, summary_lines,
        };
        let limit = headline_limit(account)?;
        let level = UsageLevel::of(limit);
        let color = kit::usage_color(level, p);
        let tip = summary_lines(account, now_secs()).join("\n");
        let key = key.to_owned();
        Some(
            h_flex()
                .id(kit::keyed("model-usage", key.clone()))
                .debug_selector(move || format!("model-usage:{key}"))
                .ml_auto()
                .gap_1p5()
                .font_normal()
                .child(
                    div()
                        .w(px(40.))
                        .child(kit::usage_bar(limit.used_percent, color, p)),
                )
                .child(
                    div()
                        .text_color(if level == UsageLevel::Normal {
                            p.dim
                        } else {
                            color
                        })
                        .child(percent_label(limit.used_percent)),
                )
                .tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
                .into_any_element(),
        )
    }

    /// The heading of the group under the list's top edge once its own has
    /// scrolled off, and how far the next heading pushes it up. Read from
    /// the last layout of the rows (bounds are unscrolled).
    fn sticky_heading(&self) -> Option<(Heading, f32)> {
        let scrolled = -f32::from(self.scroll.offset().y);
        if scrolled <= 0. {
            return None;
        }
        let origin = f32::from(self.scroll.bounds().top());
        let headings = self.headings.borrow();
        let top = |h: &Heading| {
            self.scroll
                .bounds_for_item(h.row)
                .map(|b| (f32::from(b.top()) - origin, f32::from(b.size.height)))
        };
        let at = headings
            .iter()
            .rposition(|h| top(h).is_some_and(|(t, _)| t < scrolled))?;
        let (_, height) = top(&headings[at])?;
        let push = headings
            .get(at + 1)
            .and_then(top)
            .map_or(0., |(next, _)| (next - scrolled - height).min(0.));
        Some((headings[at].clone(), push))
    }

    /// `list` (the rows' scrolling box, tracking [`Self::scroll_handle`],
    /// with `inset` horizontal padding) on a `surface` of that colour: the
    /// heading of the group in view stays pinned at the top, and the rows
    /// fade out at the scrolled edges instead of being cut off. The frame
    /// fills its parent's height.
    pub(crate) fn pinned_list(
        &self,
        list: impl IntoElement,
        surface: Hsla,
        inset: Pixels,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        self.pinned.set(true);
        let p = self.colours(cx);
        let handle = &self.scroll;
        let scrolled = -f32::from(handle.offset().y);
        let below = f32::from(handle.max_offset().y) - scrolled > 0.5;
        let sticky = self.sticky_heading();
        // The offset moves without a render (wheel, smooth scroll):
        // re-render once it changed so the heading and fades follow.
        let watch = {
            let (seen, handle, weak) = (
                self.seen_offset.clone(),
                self.scroll.clone(),
                cx.entity().downgrade(),
            );
            canvas(
                move |_, window, _| {
                    let y = f32::from(handle.offset().y);
                    if (seen.get() - y).abs() > 0.5 {
                        seen.set(y);
                        window.on_next_frame(move |_, cx| {
                            let _ = weak.update(cx, |_, cx| cx.notify());
                        });
                    }
                },
                |_, _, _, _| {},
            )
            .absolute()
            .size_0()
        };
        // Plain divs have no hitbox: the wheel over them reaches the list.
        let fade = |top: bool| {
            div()
                .absolute()
                .left_0()
                .right_0()
                .h(px(EDGE_FADE_H))
                .bg(linear_gradient(
                    if top { 180. } else { 0. },
                    linear_color_stop(surface, 0.),
                    linear_color_stop(surface.opacity(0.), 1.),
                ))
        };
        let top_fade = (scrolled > 0.).then(|| fade(true).top_0());
        let pinned = sticky.map(|(heading, push)| {
            div()
                .absolute()
                .top(px(push))
                .left_0()
                .right_0()
                .debug_selector(|| "model-sticky-heading".into())
                // The list's own horizontal padding.
                .px(inset)
                .bg(surface)
                .child(Self::heading(&heading, &p))
                // The fade hangs under the pinned heading.
                .child(fade(true).top_full().h(px(EDGE_FADE_H)))
        });
        v_flex()
            .id("model-list-frame")
            .relative()
            .flex_1()
            .min_h_0()
            .overflow_hidden()
            .child(list)
            .children(if pinned.is_some() { None } else { top_fade })
            .children(pinned)
            .children(below.then(|| fade(false).bottom_0()))
            .child(watch)
    }

    /// Search field with the refresh button, above the model rows.
    pub(crate) fn search(&self, agent: &str, p: &Palette, cx: &mut Context<Self>) -> Div {
        let refreshing = self
            .store
            .read(cx)
            .runtime(agent)
            .is_some_and(|rt| rt.pending.contains("models"));
        let agent = agent.to_owned();
        h_flex()
            .pl_2p5()
            .pr_1()
            .rounded(px(10.))
            .bg(p.card)
            .border_1()
            .border_color(p.border)
            // Before the field, which takes Cmd/Ctrl+Backspace for its own editing.
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                let keystroke = &event.keystroke;
                if !keystroke.modifiers.secondary(cx) || keystroke.modifiers.shift {
                    return;
                }
                let handled = match keystroke.key.as_str() {
                    "i" if this.recipe_ui.details_allowed.get() && this.recipes_on(cx) => {
                        this.open_details(cx);
                        true
                    }
                    _ => false,
                };
                if handled {
                    cx.stop_propagation();
                }
            }))
            // Cmd/Ctrl+Backspace is the field's own "delete to line / word start": on a downloading
            // recipe it cancels the download instead, otherwise the field edits as usual.
            .capture_action(cx.listener(|this, _: &DeleteToBeginningOfLine, _, cx| {
                if this.cancel_highlighted(cx) {
                    cx.stop_propagation();
                }
            }))
            .capture_action(cx.listener(|this, _: &DeleteToPreviousWordStart, _, cx| {
                if this.cancel_highlighted(cx) {
                    cx.stop_propagation();
                }
            }))
            // Before the field, which would take the arrows for its caret.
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
            .child(kit::icon(IconName::Search, 15., p.dim))
            // In the palette it is drawn in, not the app theme's: the quick
            // panel's is dark whatever the app theme.
            .when(self.palette.is_some(), |el| {
                el.child(kit::input_colours(&self.query, p))
            })
            .child(
                Input::new(&self.query)
                    .appearance(false)
                    .text_color(p.text)
                    .flex_1(),
            )
            .child(if refreshing {
                div()
                    .p_1()
                    .child(kit::spinner("models-refreshing", 14., p.muted))
                    .into_any_element()
            } else {
                let store = self.store.clone();
                kit::icon_button("model-refresh", IconName::RefreshCw, "Refresh models")
                    .on_click(move |_, _, cx| {
                        store.update(cx, |s, cx| s.refresh_models(&agent, cx))
                    })
                    .into_any_element()
            })
    }

    /// Providers whose models the agent could not list, under the search
    /// field: without it a rejected credential is just a missing provider.
    fn listing_errors(&self, agent: &str, p: &Palette, cx: &App) -> Option<Div> {
        let rt = self.store.read(cx).runtime(agent)?;
        if rt.models_state.model_errors.is_empty() {
            return None;
        }
        Some(
            v_flex()
                .debug_selector(|| "model-listing-errors".into())
                .px_4()
                .pt_2()
                .gap_0p5()
                .children(
                    rt.models_state
                        .model_errors
                        .iter()
                        .map(|(provider, error)| {
                            div()
                                .text_xs()
                                .text_color(p.warn)
                                .child(listing_error_line(provider, error))
                        }),
                ),
        )
    }

    /// The reasoning-effort control of the target, if it has one.
    fn reasoning(&self, cx: &App) -> Option<ReasoningControl> {
        match self.target.as_ref()? {
            Target::Session(session) => {
                let v = &session.read(cx).view;
                let r = v.reasoning_option()?;
                Some(ReasoningControl {
                    config_id: Some(r.id.clone()),
                    current: r.current.clone(),
                    choices: r.choices.clone(),
                    pending: v.pending_options.contains(&r.id),
                })
            }
            Target::Launch { .. } if self.launch_reasoning => Some(ReasoningControl {
                config_id: None,
                current: self.store.read(cx).prefs().reasoning().to_string(),
                choices: LAUNCH_REASONING
                    .iter()
                    .map(|(v, l, _)| (v.to_string(), l.to_string()))
                    .collect(),
                pending: false,
            }),
            Target::Launch { .. } => None,
        }
    }

    /// The reasoning-effort footer: one pill per level, with the selected
    /// level's description underneath.
    fn reasoning_footer(
        &self,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<impl IntoElement + use<>> {
        let in_session = matches!(self.target, Some(Target::Session(_)));
        let session = match &self.target {
            Some(Target::Session(session)) => Some(session.clone()),
            _ => None,
        };
        let ReasoningControl {
            config_id,
            current,
            choices,
            pending,
        } = self.reasoning(cx)?;
        let describe = LAUNCH_REASONING
            .iter()
            .find(|(v, _, _)| *v == current)
            .map(|(_, _, d)| d.to_string())
            .unwrap_or_else(|| {
                if in_session {
                    "Adjust reasoning for the next reply.".into()
                } else {
                    "Applied when the session starts.".into()
                }
            });
        let segments = choices.into_iter().enumerate().map(|(ix, (value, label))| {
            let config_id = config_id.clone();
            let session = session.clone();
            let selected = value == current;
            kit::segment(("model-reasoning", ix), selected, p)
                .flex_1()
                .label(label)
                .inactive(pending)
                .on_click(cx.listener(move |this, _, _, cx| {
                    match (&config_id, &session) {
                        (Some(config_id), Some(session)) => this.store.update(cx, |s, cx| {
                            s.set_session_option(session, config_id, &value, cx)
                        }),
                        _ => this
                            .store
                            .update(cx, |s, cx| s.set_launch_reasoning(&value, cx)),
                    }
                }))
        });
        Some(
            v_flex()
                .debug_selector(|| "model-reasoning".into())
                .mx_4()
                .pt_3()
                .gap_1p5()
                .border_t_1()
                .border_color(p.border)
                .child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .font_semibold()
                        .text_color(p.dim)
                        .child(kit::icon(IconName::Brain, 13., p.dim))
                        .child("Reasoning effort")
                        .when(pending, |el| {
                            el.child(kit::spinner("reasoning-pending", 12., p.dim))
                        }),
                )
                .child(kit::segment_bar(p).children(segments))
                .child(div().text_xs().text_color(p.muted).child(describe)),
        )
    }

    /// The picker card: search + refresh, "Recent", models grouped by
    /// provider, the reasoning-effort control and Done.
    pub(crate) fn card(
        &mut self,
        frame: PickerFrame,
        cx: &mut Context<Self>,
    ) -> Option<Stateful<Div>> {
        self.on_query_changed(cx);
        let p = self.colours(cx);
        let agent = self.agent(cx)?;
        let in_session = matches!(self.target, Some(Target::Session(_)));
        let rows = self.rows(cx);
        let search = self.search(&agent, &p, cx);
        let listing_errors = self.listing_errors(&agent, &p, cx);
        let smooth_scroll = self.smooth_scroll.clone();
        // A sheet is the search field and the list and nothing else (design
        // D20): no title, reasoning footer, close button or Done. The model
        // and the effort change by key and in the conversation's header.
        let is_card = matches!(frame, PickerFrame::Card { .. });
        // Only the main window's picker has recipe details (the quick panel's sheet has none).
        self.recipe_ui.details_allowed.set(is_card);
        let action_line = self.recipe_action_text(cx).map(|text| {
            div()
                .px_4()
                .pb_1()
                .text_xs()
                .text_color(p.dim)
                .child(format!("Enter: {text}"))
        });
        let footer = if is_card {
            self.reasoning_footer(&p, cx)
        } else {
            None
        };
        let (framed, probe) = match frame {
            PickerFrame::Card { width, max_h } => (
                v_flex()
                    .id("model-card")
                    .w(width)
                    .max_h(max_h)
                    .rounded(px(16.))
                    .bg(p.popover)
                    .border_1()
                    .border_color(p.border)
                    .when(p.overlay_shadow(), |el| el.shadow_lg()),
                None,
            ),
            // No frame of its own: it lies on the host's surface (design D17).
            PickerFrame::Sheet { probe } => (
                v_flex()
                    .id("model-card")
                    .relative()
                    .w_full()
                    .flex_1()
                    .min_h_0(),
                Some(probe),
            ),
        };
        Some(
            framed
                .on_click(|_, _, cx| cx.stop_propagation())
                .children(probe)
                .when(is_card, |el| {
                    el.child(
                        h_flex()
                            .px_4()
                            .pt_4()
                            .pb_3()
                            .gap_3()
                            .child(
                                v_flex()
                                    .flex_1()
                                    .child(div().font_semibold().child(if in_session {
                                        "Switch model"
                                    } else {
                                        "Choose a model"
                                    }))
                                    .child(
                                        div()
                                            .text_xs()
                                            .text_color(p.dim)
                                            .child("Search by model, provider, or mesh node."),
                                    ),
                            )
                            .child(
                                kit::icon_button("model-close", IconName::X, "Close").on_click(
                                    cx.listener(|this, _, _, cx| {
                                        this.close(cx);
                                    }),
                                ),
                            ),
                    )
                })
                // The sheet's search row takes the title row's top padding.
                .child(div().px_4().when(!is_card, |el| el.pt_4()).child(search))
                .children(listing_errors)
                .child(
                    // The rows are the box's direct children: the keyboard
                    // cursor scrolls to them by index.
                    v_flex()
                        .id("model-list")
                        .flex_1()
                        .min_h_0()
                        .overflow_y_scroll()
                        .track_scroll(&self.scroll)
                        .px_2()
                        .pb(px(LIST_PAD_BOTTOM))
                        .children(rows)
                        .map(|el| smooth_scroll.region("model-list", el))
                        // On the card's own opaque fill, the heading in view
                        // stays pinned and the edges fade. A sheet lies on
                        // its host's surface, which may be see-through.
                        .map(|list| {
                            if is_card && p.popover.a >= 1. {
                                self.pinned_list(list, p.popover, px(8.), cx)
                                    .into_any_element()
                            } else {
                                list.into_any_element()
                            }
                        }),
                )
                .children(action_line)
                .children(footer)
                .when(is_card, |el| {
                    el.child(
                        h_flex().px_4().py_3().justify_end().child(
                            kit::flat_btn("model-done", true, true, &p)
                                .debug_selector(|| "model-done".into())
                                .child("Done")
                                .on_click(cx.listener(|this, _, _, cx| {
                                    this.close(cx);
                                })),
                        ),
                    )
                }),
        )
    }

    /// The rows' scrolling box, to see in tests whether the list scrolls.
    #[cfg(test)]
    pub(crate) fn rows_scroll_for_test(&self) -> ScrollHandle {
        self.scroll.clone()
    }

    /// How tall a sheet laid out `whole` tall needs to be, as a function of
    /// `whole`: it shows the first [`SHEET_MODEL_ROWS`] models without
    /// scrolling (or every row when there are fewer), the rest scroll.
    /// That is `whole`, less the rows' box, plus what those rows and their
    /// padding take. Read after the sheet's layout (the handle holds the
    /// bounds of the last one).
    #[cfg_attr(target_family = "wasm", allow(dead_code))] // used by the desktop-only quick panel
    pub(crate) fn sheet_measure(&self) -> impl Fn(f32) -> f32 + 'static + use<> {
        let (rows, cap) = (self.scroll.clone(), self.sheet_cap.clone());
        move |whole| Self::sheet_height(&rows, cap.get(), whole)
    }

    fn sheet_height(rows: &ScrollHandle, cap: Option<usize>, whole: f32) -> f32 {
        let last = rows.children_count().checked_sub(1);
        let end = match (cap, last) {
            (Some(cap), Some(last)) => Some(cap.min(last)),
            (None, last) => last,
            (Some(_), None) => None,
        };
        let extent = match (
            rows.bounds_for_item(0),
            end.and_then(|e| rows.bounds_for_item(e)),
        ) {
            (Some(first), Some(end)) => f32::from(end.bottom() - first.top()),
            _ => 0.,
        };
        whole - f32::from(rows.bounds().size.height) + extent + LIST_PAD_BOTTOM
    }

    /// The picker over the whole window, as a modal with a scrim.
    pub(crate) fn render_modal(
        &mut self,
        radii: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        if !self.open {
            return None;
        }
        let p = self.colours(cx);
        let card = self.card(
            PickerFrame::Card {
                width: px(620.),
                max_h: px(640.),
            },
            cx,
        )?;
        Some(
            div()
                .id("scrim-model")
                .absolute()
                .inset_0()
                .rounded_tl(radii.top_left)
                .rounded_tr(radii.top_right)
                .rounded_bl(radii.bottom_left)
                .rounded_br(radii.bottom_right)
                .bg(black().opacity(if p.dark { 0.55 } else { 0.28 }))
                .occlude()
                .flex()
                .justify_center()
                .items_center()
                .on_click(cx.listener(|this, _, _, cx| {
                    this.close(cx);
                }))
                .child(card)
                .into_any_element(),
        )
    }
}

impl Render for ModelPicker {
    /// The modal, for hosts that mount the picker as a view.
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.render_modal(Corners::default(), cx)
            .unwrap_or_else(|| div().into_any_element())
    }
}

#[cfg(test)]
mod tests;
