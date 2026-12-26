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
//! picks (`recent_models`, or the delegate's own), ten rows at most; then the
//! sources follow (`store::model_sources`): each provider, this machine, each
//! other machine, and the recipes to download. The highlight is a selection
//! key, not a row number, so it survives a changed list; the mouse moves it,
//! and it starts on the first recent row that is not the current model. While
//! searching, the matches of every source are listed best first: those ready
//! to use and those to download; a recent pick does not move up.

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{
    DeleteToBeginningOfLine, DeleteToPreviousWordStart, IndentInline, InputEvent, InputState,
    MoveDown, MoveLeft, MoveRight, MoveUp, OutdentInline,
};
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::kit::{self, ButtonExt as _};
use super::smooth_scroll::SmoothScroll;
use crate::session::open::{OpenSession, SessionKey};
use crate::store::model_sources::Source;
use crate::store::prefs::{LAUNCH_REASONING, RECENT_MODELS};
use crate::store::{AgentsStore, Model};
use crate::theme::{Palette, palette};

mod card;
mod column;
mod details;
mod options;
mod recipes;
mod rows;
mod search;

use rows::{Heading, RowShape};
#[cfg(test)]
use search::listing_error_line;

/// Rows shown per source before "N more" (searching shows everything), where all sources
/// are in one list.
const GROUP_ROW_LIMIT: usize = 40;

/// The same where the list shows one source.
const SOURCE_ROW_LIMIT: usize = 200;

/// With fewer recent models than this, models of the sources fill the list.
const FEW_RECENT: usize = 5;

/// Rows the list has then.
const FILLED_ROWS: usize = 8;

/// Label of the recent group.
const RECENT: &str = "Recent";

/// Height of the fades at the list's scrolled edges.
const EDGE_FADE_H: f32 = 14.;

/// Why the reasoning effort has no effect with `model`, when that is known; asks for the
/// recipe's settings when they are needed for it. Every place where the effort can be changed
/// is inactive then, and the effort chosen before is kept.
pub(crate) fn effort_unused(
    store: &Entity<AgentsStore>,
    agent: &str,
    model: Option<&Model>,
    cx: &mut App,
) -> Option<String> {
    let model = model?;
    if store.read(cx).wants_recipe_settings(agent, model) {
        let (store, agent, model) = (store.clone(), agent.to_owned(), model.clone());
        cx.defer(move |cx| store.update(cx, |s, cx| s.load_recipe_settings(&agent, &model, cx)));
    }
    store.read(cx).effort_unused(agent, model)
}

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
    /// target has already been changed, and the picker has closed unless
    /// another option of the model in use was chosen.
    Picked { key: String },
}

/// How [`ModelPicker::card`] is framed.
pub(crate) enum PickerFrame {
    /// A card of its own, with the column of sources (the main window's
    /// dialog).
    Card,
    /// No frame: it fills what it is placed in and lies on that surface (the
    /// quick panel, design D17). `probe` (a measuring canvas of the host,
    /// absolutely placed) goes over the whole sheet; see
    /// [`ModelPicker::sheet_height`].
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "not used by the web build")
    )]
    // used by the desktop-only quick panel
    Sheet { probe: AnyElement },
}

/// Space under the last row, inside the rows' scrolling box.
const LIST_PAD_BOTTOM: f32 = 8.;

/// Model rows a sheet makes room for; the rest scroll (search narrows them).
#[cfg_attr(
    target_family = "wasm",
    allow(dead_code, reason = "used by the desktop-only quick panel")
)]
const SHEET_MODEL_ROWS: usize = 5;

pub(crate) struct ModelPicker {
    store: Entity<AgentsStore>,
    /// Search field.
    query: Entity<InputState>,
    open: bool,
    /// The last frame was the main window's dialog: it has the column of
    /// sources and offers a recipe's details.
    is_dialog: Cell<bool>,
    #[cfg(test)]
    one_list_for_test: bool,
    /// The source the list shows without a search; `None`: "Recent".
    source: Option<Source>,
    /// The source the matches of the search are narrowed to; `None`: all.
    narrowed: Option<Source>,
    /// Scroll position of the column, and whether to scroll the shown
    /// source into view at the next frame.
    column_scroll: ScrollHandle,
    reveal_source: Cell<bool>,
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
    /// The sources whose recipes listed apart were shown or hidden by the user
    /// ([`Self::apart_open`]).
    apart_toggled: Vec<Source>,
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

/// What a group of the list holds.
#[derive(Clone, PartialEq, Eq, Debug)]
enum Kind {
    /// The recently used models.
    Recent,
    /// Models of the sources, under a few recent ones.
    AlsoReady,
    /// The models of a source.
    Source(Source),
    /// The recipes a source lists apart, under a row that shows and hides them.
    Apart(Source),
    /// The matches of a search that can be used now.
    Ready,
    /// The matches of a search that must be downloaded first.
    ToDownload,
    /// The saved recipe a pasted link names, without a heading.
    Saved,
}

/// One group as the list shows it.
struct Group {
    label: String,
    kind: Kind,
    /// The label is a heading over the models. Not when the column says what they are.
    headed: bool,
    /// The models listed, at most [`GROUP_ROW_LIMIT`] unless searching; none while the
    /// recipes listed apart are hidden.
    shown: Vec<Model>,
    /// Models left out, for the "N more" row.
    hidden: usize,
}

/// A row that can be highlighted.
struct Pickable {
    /// The model's selection key, or the row that shows a source's recipes listed apart.
    key: String,
    /// Index among the list's children (headings and "N more" rows count).
    child: usize,
    /// In the recent group.
    recent: bool,
    /// The row shows and hides the recipes this source lists apart.
    apart: Option<Source>,
}

impl EventEmitter<ModelPickerEvent> for ModelPicker {}

impl ModelPicker {
    /// The search field.
    #[cfg(test)]
    pub(crate) fn query_for_test(&self) -> &Entity<InputState> {
        &self.query
    }

    /// The key of the highlighted row, as last drawn.
    #[cfg(test)]
    pub(crate) fn highlight_for_test(&self) -> Option<String> {
        self.cursor.borrow().clone()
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
        let query = cx.new(|cx| {
            InputState::new(window, cx).placeholder("Search models, providers, machines…")
        });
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
                            this.recipe_ui.options = None;
                            this.apart_toggled.clear();
                            if value.trim().is_empty() {
                                this.narrowed = None;
                            }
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
            is_dialog: Cell::new(false),
            #[cfg(test)]
            one_list_for_test: false,
            source: None,
            narrowed: None,
            column_scroll: ScrollHandle::new(),
            reveal_source: Cell::new(false),
            target: None,
            launch_reasoning: true,
            recent: None,
            selected: None,
            cursor: RefCell::new(None),
            reveal_cursor: Cell::new(false),
            palette: None,
            scroll: ScrollHandle::new(),
            sheet_cap: Rc::new(Cell::new(None)),
            apart_toggled: Vec::new(),
            headings: RefCell::default(),
            seen_offset: Rc::default(),
            pinned: Cell::new(false),
            smooth_scroll,
            recipe_ui: recipes::RecipeUi::default(),
            _subs: subs,
        }
    }

    /// Show the reasoning-effort control for launch targets too (default).
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn with_launch_reasoning(mut self, shown: bool) -> Self {
        self.launch_reasoning = shown;
        self
    }

    /// Paint with `palette` instead of the app's.
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn set_palette(&mut self, palette: Option<Palette>) {
        self.palette = palette;
    }

    /// The colours the picker paints with: its own, else the app's.
    fn colours(&self, cx: &App) -> Palette {
        self.palette.unwrap_or_else(|| *palette(cx))
    }

    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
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
        self.source = None;
        self.reveal_source.set(true);
        self.recipe_ui.preview = None;
        self.recipe_ui.details = None;
        self.recipe_ui.marked.clear();
        self.recipe_ui.options = None;
        self.recipe_ui.trust = None;
        self.recipe_ui.trust_seq += 1;
        self.recipe_ui.preview_seq += 1;
        *self.cursor.get_mut() = None;
        self.clear_query(window, cx);
        self.query.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Close the picker; true when it was open.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) -> bool {
        // Escape in a menu or a recipe's details goes back to the list first.
        if self.close_options(cx) {
            return true;
        }
        if self.open && (self.leave_trust(cx) || self.leave_details(cx)) {
            return true;
        }
        *self.recipe_ui.wanted.borrow_mut() = None;
        let was = std::mem::replace(&mut self.open, false);
        if was {
            self.recipe_ui.marked.clear();
            self.recipe_ui.trust_seq += 1;
            self.recipe_ui.preview_seq += 1;
            cx.notify();
        }
        was
    }

    fn searching(&self, cx: &App) -> bool {
        !self.query.read(cx).value().trim().is_empty()
    }

    /// Whether the recipes `source` lists apart are shown. At first only in a search and
    /// only those of this machine, which can be downloaded all the same.
    fn apart_open(&self, source: &Source, cx: &App) -> bool {
        let at_first = self.searching(cx) && *source == Source::Download;
        at_first != self.apart_toggled.contains(source)
    }

    /// Show or hide the recipes `source` lists apart.
    fn toggle_apart(&mut self, source: Source, cx: &mut Context<Self>) {
        match self.apart_toggled.iter().position(|s| *s == source) {
            Some(at) => {
                self.apart_toggled.remove(at);
            }
            None => self.apart_toggled.push(source.clone()),
        }
        // The first of the recipes shown come into view with the row.
        let pickable = self.pickable(cx);
        if let Some(at) = pickable
            .iter()
            .position(|r| r.apart.as_ref() == Some(&source))
        {
            let to = pickable[at + 1..].iter().take(3).next_back();
            self.scroll
                .scroll_to_item(to.unwrap_or(&pickable[at]).child);
        }
        cx.notify();
    }

    /// Empty the search field; the highlight goes back to where it starts.
    pub(crate) fn clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query
            .update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
        // The field's change event (if any) is not a new search by the user.
        self.recipe_ui.seen_value.clear();
        self.apart_toggled.clear();
        self.recipe_ui.options = None;
        self.recipe_ui.marked.clear();
        self.narrowed = None;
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
        self.use_model(key, false, cx);
    }

    /// [`Self::pick`] of a model that can be chosen now. The picker closes, unless `stay`.
    fn use_model(&mut self, key: String, stay: bool, cx: &mut Context<Self>) {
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
        }
        self.open &= stay;
        cx.emit(ModelPickerEvent::Picked { key });
        cx.notify();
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
            if let Kind::Apart(source) = &group.kind {
                out.push(Pickable {
                    key: format!("apart:{source:?}"),
                    child,
                    recent: false,
                    apart: Some(source.clone()),
                });
            }
            if group.headed || matches!(group.kind, Kind::Apart(_)) {
                child += 1;
            }
            for m in &group.shown {
                out.push(Pickable {
                    key: m.key(),
                    child,
                    recent: group.kind == Kind::Recent,
                    apart: None,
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
        let first = pickable.iter().position(|r| r.apart.is_none()).unwrap_or(0);
        if self.searching(cx) {
            return first;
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
            .unwrap_or(first)
    }

    /// Up and Down in the search field; wraps around. False when there is
    /// nothing to move over.
    fn move_cursor(&mut self, down: bool, cx: &mut Context<Self>) -> bool {
        if self.trust_shown() {
            self.move_trust_choice(cx);
            return true;
        }
        if self.options_shown() {
            self.move_option(down, cx);
            return true;
        }
        if self.details_shown() {
            // Nothing to choose there: the arrows scroll.
            let step = kit::ui_px(cx, if down { -48. } else { 48. });
            let y = (self.scroll.offset().y + step).clamp(-self.scroll.max_offset().y, px(0.));
            self.scroll.set_offset(point(px(0.), y));
            cx.notify();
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

    /// Tab and Shift+Tab in the one list: the highlight goes to the first model of the next
    /// or previous group, around the ends, with the group's heading at the list's top.
    fn jump_source(&mut self, back: bool, cx: &mut Context<Self>) {
        // Nothing to jump over in the details, the question or the preview.
        let groups = self.groups(cx);
        let pickable = Self::pickable_of(&groups);
        let mut row = 0;
        let mut firsts = Vec::new();
        for group in &groups {
            match group.kind {
                Kind::Apart(_) => row += 1,
                _ => firsts.push(row),
            }
            row += group.shown.len();
        }
        let Some(last) = firsts.len().checked_sub(1) else {
            return;
        };
        let at = self.cursor_at(&pickable, cx);
        let group = firsts.iter().rposition(|first| *first <= at).unwrap_or(0);
        let to = match (back, group) {
            (true, 0) => last,
            (true, group) => group - 1,
            (false, group) if group == last => 0,
            (false, group) => group + 1,
        };
        let Some(row) = pickable.get(firsts[to]) else {
            return;
        };
        *self.recipe_ui.wanted.get_mut() = None;
        self.recipe_ui.options = None;
        *self.cursor.get_mut() = Some(row.key.clone());
        self.scroll
            .scroll_to_top_of_item(row.child.saturating_sub(1));
        cx.notify();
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
        if self.options_shown() {
            self.choose_highlighted_option(cx);
            return;
        }
        if self.details_shown() {
            return;
        }
        if self.preview_shown() {
            self.enter_preview(window, cx);
            return;
        }
        let pickable = self.pickable(cx);
        let at = self.cursor_at(&pickable, cx);
        if let Some(row) = pickable.into_iter().nth(at) {
            match row.apart {
                Some(source) => self.toggle_apart(source, cx),
                None => self.pick(row.key, cx),
            }
        }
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
    #[cfg_attr(
        target_family = "wasm",
        allow(dead_code, reason = "used by the desktop-only quick panel")
    )]
    pub(crate) fn sheet_measure(&self, cx: &App) -> impl Fn(f32) -> f32 + 'static + use<> {
        let (rows, cap) = (self.scroll.clone(), self.sheet_cap.clone());
        let pad = LIST_PAD_BOTTOM * kit::rem_scale(cx);
        move |whole| Self::sheet_height(&rows, cap.get(), whole, pad)
    }

    fn sheet_height(rows: &ScrollHandle, cap: Option<usize>, whole: f32, pad: f32) -> f32 {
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
        whole - f32::from(rows.bounds().size.height) + extent + pad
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
        let card = self.card(PickerFrame::Card, cx)?;
        Some(
            div()
                .id("scrim-model")
                .absolute()
                .inset_0()
                .p_4()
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
