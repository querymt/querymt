//! The model picker: search, "Recent in <Mode>", models grouped by provider
//! with context size, input modalities and mesh node, and the reasoning-effort
//! control (design D12).
//!
//! One component serves the main window (Start, Session, Setup and the
//! delegate dialog) and the quick panel. What a pick does depends on its
//! [`Target`]: a session's model is set by the picker itself; for a launch
//! the picker only reports the choice, so the caller decides where it goes
//! (Start, setup and the quick panel make it the launch mode's model).
//!
//! The target also names the agent mode (`gpui-mode-models`). With no search
//! the first group is the current model, then the mode's recently used
//! models and those of other modes (naming the mode), five rows at most. The
//! highlight is a selection key, not a row number, so it survives a changed
//! list; the mouse moves it, and it starts on the first recent row that is
//! not the current model. While searching, matches are one flat list without
//! headings, recent models scored up by a percentage (`MODE_BONUS`).

use gpui_kit::assets::IconName;
use gpui_kit::component::input::{Input, InputEvent, InputState, MoveDown, MoveUp};
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use super::kit::{self, ButtonExt as _};
use super::smooth_scroll::SmoothScroll;
use crate::session::open::OpenSession;
use crate::store::{AgentsStore, LAUNCH_REASONING, Model};
use crate::theme::{Palette, palette};

/// Rows shown per provider group before "N more" (searching shows everything).
const GROUP_ROW_LIMIT: usize = 40;

/// Label of the recently used models' group where no mode applies.
const RECENT: &str = "Recent";

/// Most rows of the recent group, the current model included.
const RECENT_ROWS: usize = 5;

/// While searching, a recent model of the current mode scores this many
/// percent more (`B1`), less 1 per place in the mode's list; a model recently
/// used in another mode scores `OTHER_MODE_BONUS` percent more (`B2`). The
/// bonus is proportional, so a scattered match (a much lower score) cannot
/// overtake a contiguous one on the bonus alone: `gpt5` scores 75 on `gpt-5`
/// and 67 on `gemini-pro-t5`, so `B1` must stay below 12. The current mode's
/// bonus (10 down to 6) always exceeds another mode's (5).
const MODE_BONUS: u64 = 10;
const OTHER_MODE_BONUS: u64 = 5;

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
    Launch {
        agent: String,
        local: bool,
        mode: Option<String>,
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

    /// The agent mode the pick is for: a session's current mode, or the
    /// launch mode.
    pub(crate) fn mode(&self, cx: &App) -> Option<String> {
        match self {
            Self::Session(session) => session.read(cx).view.mode.clone(),
            Self::Launch { mode, .. } => mode.clone(),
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
    /// Per model, the other mode its row names (id, label).
    modes: Vec<Option<(String, String)>>,
}

/// One group as the list shows it.
struct Group {
    label: String,
    kind: Kind,
    /// The models listed, at most [`GROUP_ROW_LIMIT`] unless searching.
    shown: Vec<Model>,
    modes: Vec<Option<(String, String)>>,
    /// Models left out, for the "N more" row.
    hidden: usize,
}

/// How a model row differs from its neighbours.
struct RowShape<'a> {
    /// The other mode a recent row comes from (id, label).
    other_mode: Option<(String, String)>,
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

    pub(crate) fn new(
        store: Entity<AgentsStore>,
        smooth_scroll: SmoothScroll,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let query = cx
            .new(|cx| InputState::new(window, cx).placeholder("Search models, providers, nodes…"));
        let subs =
            vec![
                cx.subscribe_in(&query, window, |this, _, ev: &InputEvent, _, cx| match ev {
                    InputEvent::PressEnter { .. } => this.pick_cursor(cx),
                    InputEvent::Change => {
                        // A new list: the highlight starts again.
                        *this.cursor.get_mut() = None;
                        this.reveal_cursor.set(true);
                        cx.notify();
                    }
                    _ => {}
                }),
            ];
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
        *self.cursor.get_mut() = None;
        self.clear_query(window, cx);
        self.query.update(cx, |s, cx| s.focus(window, cx));
        cx.notify();
    }

    /// Close the picker; true when it was open.
    pub(crate) fn close(&mut self, cx: &mut Context<Self>) -> bool {
        let was = std::mem::replace(&mut self.open, false);
        if was {
            cx.notify();
        }
        was
    }

    /// Empty the search field; the highlight goes back to where it starts.
    pub(crate) fn clear_query(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        self.query
            .update(cx, |s, cx| s.set_value(SharedString::default(), window, cx));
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
        self.sections(cx)
            .into_iter()
            .map(|section| {
                let Section {
                    label,
                    kind,
                    mut models,
                    mut modes,
                } = section;
                let shown = if kind == Kind::Provider {
                    models.len().min(GROUP_ROW_LIMIT)
                } else {
                    models.len()
                };
                let hidden = models.len() - shown;
                models.truncate(shown);
                modes.truncate(shown);
                Group {
                    label,
                    kind,
                    shown: models,
                    modes,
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
        let pickable = self.pickable(cx);
        let len = pickable.len();
        if len == 0 {
            return false;
        }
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
    fn pick_cursor(&mut self, cx: &mut Context<Self>) {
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
        let mode = self.target.as_ref().and_then(|t| t.mode(cx));
        let store = self.store.read(cx);
        // Rows and headings name a node by its name, else its short peer id.
        let named = |m: &Model| Model {
            node: store.model_node_name(&agent, m),
            ..m.clone()
        };
        let mut sections: Vec<Section> = Vec::new();
        let mut taken = std::collections::HashSet::new();
        if query.is_empty() {
            // The current model first, then the delegate's own recent models
            // or the mode's, then the other modes'.
            let mut models: Vec<Model> = Vec::new();
            let mut modes: Vec<Option<(String, String)>> = Vec::new();
            let current = self
                .selected_key(&agent, cx)
                .and_then(|key| crate::store::find_model(store.models(&agent), &key).cloned());
            if let Some(current) = current {
                models.push(named(&current));
                modes.push(None);
            }
            let candidates: Vec<(Model, Option<String>)> = match &self.recent {
                Some(recent) => recent.iter().map(|m| (m.clone(), None)).collect(),
                None => store
                    .mode_recent_models(&agent, mode.as_deref())
                    .into_iter()
                    .map(|(m, other)| (m.clone(), other.map(str::to_owned)))
                    .collect(),
            };
            for (m, other) in candidates {
                if models.len() == RECENT_ROWS {
                    break;
                }
                if models.iter().any(|x| x.key() == m.key()) {
                    continue;
                }
                models.push(named(&m));
                modes.push(other.map(|id| {
                    let label = self.mode_label(&id, cx);
                    (id, label)
                }));
            }
            if !models.is_empty() {
                taken.extend(models.iter().map(Model::key));
                let label = match &mode {
                    Some(mode) => format!("Recent in {}", self.mode_label(mode, cx)),
                    None => RECENT.to_string(),
                };
                sections.push(Section {
                    label,
                    kind: Kind::Recent,
                    models,
                    modes,
                });
            }
        }
        let models: Vec<Model> = store
            .models(&agent)
            .iter()
            .filter(|m| !taken.contains(&m.key()))
            .map(named)
            .collect();
        // The model's own names lead; its id (which repeats the provider as
        // a prefix), provider and node only describe where it is served.
        let mut ranked = crate::search::rank_tiered(
            &query,
            &models,
            |m| vec![m.label.clone(), m.model.clone()],
            |m| {
                let mut fields = vec![m.id.clone(), m.provider.clone()];
                fields.extend(m.node.clone());
                fields.extend(m.node_id.clone());
                fields
            },
        );
        if !query.is_empty() {
            // One list, best first. Recently used models score more: the
            // current mode's most, by place in its list, then other modes'.
            let (own, all) = store.recent_keys(&agent, mode.as_deref());
            let bonus = |m: &Model| -> u64 {
                let key = m.key();
                if let Some(place) = own.iter().position(|k| *k == key) {
                    100 + MODE_BONUS.saturating_sub(place as u64)
                } else if all.contains(&key) {
                    100 + OTHER_MODE_BONUS
                } else {
                    100
                }
            };
            let mut scaled: Vec<(usize, u64)> = ranked
                .iter()
                .map(|&(ix, score)| (ix, u64::from(score) * bonus(&models[ix])))
                .collect();
            scaled.sort_by(|a, b| b.1.cmp(&a.1).then(a.0.cmp(&b.0)));
            ranked = scaled.into_iter().map(|(ix, s)| (ix, s as u32)).collect();
            let models: Vec<Model> = ranked.iter().map(|&(ix, _)| models[ix].clone()).collect();
            let modes = vec![None; models.len()];
            sections.push(Section {
                label: String::new(),
                kind: Kind::Flat,
                models,
                modes,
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
                    sections[at].modes.push(None);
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
                        modes: vec![None],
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
                let mode = mode.as_deref().unwrap_or_else(|| store.prefs.mode());
                store.launch_model(agent, mode).map(Model::key)
            }
            None => None,
        }
    }

    /// The name of agent mode `id`: the session's own label for it, else
    /// the launch modes', else the id.
    fn mode_label(&self, id: &str, cx: &App) -> String {
        let from_session = match &self.target {
            Some(Target::Session(session)) => session
                .read(cx)
                .view
                .mode_option()
                .and_then(|o| o.choices.into_iter().find(|(value, _)| value == id))
                .map(|(_, label)| label),
            _ => None,
        };
        from_session
            .or_else(|| {
                crate::store::LAUNCH_MODES
                    .iter()
                    .find(|(mode, ..)| *mode == id)
                    .map(|(_, label, _)| label.to_string())
            })
            .unwrap_or_else(|| id.to_string())
    }

    /// The picker's rows: "Recent", then models grouped by provider (and
    /// node), with context size, modalities and mesh node. Shared by the
    /// modal, setup and the delegate dialog.
    pub(crate) fn rows(&self, cx: &mut Context<Self>) -> Vec<AnyElement> {
        let p = self.colours(cx);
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
            modes,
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
            for (m, other_mode) in models.iter().zip(modes) {
                let row_key = format!("{label}:{}", m.key());
                let store = self.store.read(cx);
                let usage = if m.node_id.is_none() {
                    if shared && shared_usage_shown.insert((m.provider.clone(), None)) {
                        store
                            .runtime(&agent)
                            .and_then(|rt| rt.accounts.account(&m.provider))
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
                        other_mode,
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
        let id = m.key();
        let RowShape {
            other_mode,
            show_provider,
            selected,
            cursor,
            usage,
        } = shape;
        let is_selected = selected == Some(id.as_str());
        let is_cursor = cursor == Some(id.as_str());
        let hover = p.card_hover;
        let mode_word = other_mode.map(|(mode, label)| {
            let tone = kit::mode_tone(crate::store::LAUNCH_MODES.iter().map(|m| m.0), &mode, p);
            (label, tone)
        });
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
                            .when_some(mode_word, |el, (word, tone)| {
                                el.child(div().text_color(tone).child(word))
                            })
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
                current: self.store.read(cx).prefs.reasoning().to_string(),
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
        let p = self.colours(cx);
        let agent = self.agent(cx)?;
        let in_session = matches!(self.target, Some(Target::Session(_)));
        let rows = self.rows(cx);
        let search = self.search(&agent, &p, cx);
        let smooth_scroll = self.smooth_scroll.clone();
        // A sheet is the search field and the list and nothing else (design
        // D20): no title, reasoning footer, close button or Done. The model
        // and the effort change by key and in the conversation's header.
        let is_card = matches!(frame, PickerFrame::Card { .. });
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
mod tests {
    use crate::session::SessionView;
    use crate::store::AgentsStore;
    use crate::ui::{Page, QmtApp};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext};
    use serde_json::json;

    struct Rig {
        handle: AnyWindowHandle,
        app: Entity<QmtApp>,
        requests: async_channel::Receiver<String>,
    }

    /// A window on `page` with the fixture's models, the picker open.
    fn rig(
        cx: &mut TestAppContext,
        bulk: usize,
        page: Page,
        setup: impl FnOnce(&mut AgentsStore),
    ) -> Rig {
        rig_with(cx, bulk, page, setup, |_| {})
    }

    /// [`rig`], with `edit` applied to the Session page's view.
    fn rig_with(
        cx: &mut TestAppContext,
        bulk: usize,
        page: Page,
        setup: impl FnOnce(&mut AgentsStore),
        edit: impl FnOnce(&mut SessionView),
    ) -> Rig {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::launch::models_fixture(bulk);
        let (_rpc, requests) = store.rpc_for_test("test-agent");
        setup(&mut store);
        let (handle, app) = cx.update(|cx| {
            let store = cx.new(|cx| {
                let mut store = store;
                if page == Page::Session {
                    let mut view = SessionView::new("test-agent", "s", "/w", "t");
                    edit(&mut view);
                    store.install_main_for_test(view, cx);
                }
                store
            });
            gpui_kit::open_window(Default::default(), cx, |window, cx| {
                cx.new(|cx| QmtApp::new(store, window, cx))
            })
            .unwrap()
        });
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, cx| {
                app.go(page, cx);
                app.aim_model_picker(cx);
                app.open_model_picker(window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        Rig {
            handle,
            app,
            requests,
        }
    }

    fn picker(cx: &mut TestAppContext, rig: &Rig) -> Entity<super::ModelPicker> {
        rig.app.read_with(cx, |app, _| app.model_picker.clone())
    }

    fn search(cx: &mut TestAppContext, rig: &Rig, text: &str) {
        let picker = picker(cx, rig);
        cx.update_window(rig.handle, |_, window, cx| {
            let query = picker.read(cx).query.clone();
            query.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
            window.render_frame(cx);
        })
        .unwrap();
    }

    fn keys(cx: &mut TestAppContext, rig: &Rig, keys: &str) {
        VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(keys);
    }

    /// Ids of the listed models, in order.
    fn listed(cx: &mut TestAppContext, rig: &Rig) -> Vec<String> {
        picker(cx, rig).read_with(cx, |picker, cx| {
            picker
                .groups(cx)
                .into_iter()
                .flat_map(|g| g.shown.into_iter().map(|m| m.id))
                .collect()
        })
    }

    fn headings(cx: &mut TestAppContext, rig: &Rig) -> Vec<String> {
        picker(cx, rig).read_with(cx, |picker, cx| {
            picker.groups(cx).into_iter().map(|g| g.label).collect()
        })
    }

    /// Position of the keyboard among the pickable rows.
    fn cursor(cx: &mut TestAppContext, rig: &Rig) -> usize {
        picker(cx, rig).read_with(cx, |picker, cx| {
            let pickable = picker.pickable(cx);
            picker.cursor_at(&pickable, cx)
        })
    }

    /// Selection key (the id: the fixture has no nodes) of the highlighted model.
    fn highlighted(cx: &mut TestAppContext, rig: &Rig) -> String {
        picker(cx, rig).read_with(cx, |picker, cx| {
            let pickable = picker.pickable(cx);
            let at = picker.cursor_at(&pickable, cx);
            pickable[at].key.clone()
        })
    }

    fn is_open(cx: &mut TestAppContext, rig: &Rig) -> bool {
        picker(cx, rig).read_with(cx, |picker, _| picker.is_open())
    }

    #[gpui_kit::test]
    fn model_search_cases(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |_| {});
        let first = |cx: &mut TestAppContext, q: &str| {
            search(cx, &rig, q);
            listed(cx, &rig)
        };
        assert_eq!(
            first(cx, "anthropic sonnet"),
            ["anthropic/claude-sonnet-4-5"]
        );
        assert_eq!(first(cx, "sonnet 4.5")[0], "anthropic/claude-sonnet-4-5");
        let gpt = first(cx, "gpt5");
        assert_eq!(gpt[0], "openai/gpt-5");
        assert!(!gpt.contains(&"google/gemini-2.5-pro".to_string()));
        assert_eq!(first(cx, "cl son")[0], "anthropic/claude-sonnet-4-5");
        assert_eq!(first(cx, "sonet")[0], "anthropic/claude-sonnet-4-5");
        assert!(first(cx, "zzzzzz").is_empty());
        // Groups follow their best match, and Recent is hidden while searching.
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                s.choose_launch_model("test-agent", "build", "openai/o3".into(), cx)
            })
        });
        search(cx, &rig, "");
        assert_eq!(headings(cx, &rig)[0], "Recent in Build");
        search(cx, &rig, "o3");
        assert!(!headings(cx, &rig).contains(&"Recent in Build".to_string()));
    }

    #[gpui_kit::test]
    fn picker_opens_on_the_current_model(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |s| {
            s.prefs
                .launch_models
                .insert("test-agent".into(), "openai/gpt-5-mini".into());
        });
        // Nothing else was used recently: the current model leads the recent
        // group, is highlighted, and its row is in view.
        assert_eq!(highlighted(cx, &rig), "openai/gpt-5-mini");
        assert!(row_in_view(cx, &rig));
    }

    /// Regression: `op` listed an openrouter model first, on the provider's
    /// name alone (`openrouter` begins with it), above `claude-opus-*`.
    #[gpui_kit::test]
    fn a_name_match_beats_a_provider_match(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |store| {
            crate::store::launch::add_models_for_test(
                store,
                json!([
                    { "id": "openrouter/thinkingmachines/inkling-2-mini",
                      "label": "Inkling 2 Mini", "provider": "openrouter" },
                    { "id": "anthropic/claude-opus-4",
                      "label": "Claude Opus 4", "provider": "anthropic" },
                ]),
            )
        });
        search(cx, &rig, "op");
        let found = listed(cx, &rig);
        assert_eq!(found[0], "anthropic/claude-opus-4", "{found:?}");
        // Still listed, through its provider, below the name match.
        assert!(
            found.contains(&"openrouter/thinkingmachines/inkling-2-mini".to_string()),
            "{found:?}"
        );
        // The provider alone still finds all of its models.
        search(cx, &rig, "openrouter");
        assert_eq!(
            listed(cx, &rig),
            ["openrouter/thinkingmachines/inkling-2-mini"]
        );
    }

    #[gpui_kit::test]
    fn within_a_provider_the_better_name_leads(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |store| {
            crate::store::launch::add_models_for_test(
                store,
                json!([
                    { "id": "openrouter/thinkingmachines/inkling-2-mini",
                      "label": "Inkling 2 Mini", "provider": "openrouter" },
                    { "id": "openrouter/anthropic/claude-opus-4",
                      "label": "Claude Opus 4", "provider": "openrouter" },
                ]),
            )
        });
        search(cx, &rig, "op");
        let found = listed(cx, &rig);
        // Both openrouter models match through the provider, but only the
        // opus has `op` in its own name: it leads the flat list, and the
        // inkling, matching on the provider alone, comes after it.
        let at = |id: &str| found.iter().position(|f| f == id).expect(id);
        assert_eq!(found[0], "openrouter/anthropic/claude-opus-4", "{found:?}");
        assert!(
            at("openrouter/anthropic/claude-opus-4")
                < at("openrouter/thinkingmachines/inkling-2-mini"),
            "{found:?}"
        );
        // One list: no group headings while searching.
        assert_eq!(headings(cx, &rig), [String::new()]);
    }

    #[gpui_kit::test]
    fn search_highlights_the_first_result(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |s| {
            s.prefs
                .launch_models
                .insert("test-agent".into(), "openai/gpt-5-mini".into());
        });
        keys(cx, &rig, "down");
        keys(cx, &rig, "g p t");
        let first = listed(cx, &rig)[0].clone();
        assert_eq!(highlighted(cx, &rig), first);
        assert_eq!(cursor(cx, &rig), 0);
    }

    #[gpui_kit::test]
    fn down_skips_headings_and_wraps(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |s| {
            s.prefs
                .launch_models
                .insert("test-agent".into(), "anthropic/claude-sonnet-4-5".into());
        });
        let all = listed(cx, &rig);
        assert_eq!(highlighted(cx, &rig), all[0]);
        // Last of the Anthropic group, then the first of the next group.
        keys(cx, &rig, "down");
        assert_eq!(highlighted(cx, &rig), all[1]);
        keys(cx, &rig, "down");
        assert_eq!(highlighted(cx, &rig), all[2]);
        // Back up and around.
        keys(cx, &rig, "up up up");
        assert_eq!(highlighted(cx, &rig), *all.last().unwrap());
        keys(cx, &rig, "down");
        assert_eq!(highlighted(cx, &rig), all[0]);
        // The arrows did not reach the text field.
        let picker = picker(cx, &rig);
        picker.read_with(cx, |picker, cx| {
            assert!(picker.query.read(cx).value().is_empty())
        });
    }

    #[gpui_kit::test]
    fn hidden_rows_are_not_reachable(cx: &mut TestAppContext) {
        let rig = rig(cx, 45, Page::Start, |_| {});
        let listed_all = listed(cx, &rig);
        let bulk = listed_all
            .iter()
            .filter(|id| id.starts_with("bulk/"))
            .count();
        assert_eq!(bulk, super::GROUP_ROW_LIMIT);
        let hidden: Vec<usize> = picker(cx, &rig).read_with(cx, |picker, cx| {
            picker.groups(cx).iter().map(|g| g.hidden).collect()
        });
        assert_eq!(hidden.iter().filter(|h| **h == 5).count(), 1);
        // Walk the whole list: only listed models are visited, then it wraps.
        let total = listed_all.len();
        let mut seen = std::collections::HashSet::new();
        for _ in 0..total {
            seen.insert(highlighted(cx, &rig));
            keys(cx, &rig, "down");
        }
        assert_eq!(seen.len(), total);
        assert!(!seen.contains("bulk/m44"));
    }

    /// A mesh peer's provider shares its host account and provider-wide
    /// quotas on the heading, once; a row shows only a quota set on that
    /// model, and an alert icon once it blocks. The search list has no
    /// headings: the shared budget goes on the provider's first row.
    /// Launching on another node: that node pays, so neither shows this
    /// machine's budget.
    #[gpui_kit::test]
    fn remote_usage_sits_on_the_provider_unless_set_per_model(cx: &mut TestAppContext) {
        const HEADING: &str = "remote-heading-usage:provider \u{b7} \
            inference-gpu-worker-07.eu-central-1.research.example.test:meter";
        const SHOWN: [&str; 2] = [
            "remote-usage:provider/model-0:meter",
            "remote-usage:provider/model-2:blocked",
        ];
        const HIDDEN: [&str; 3] = [
            "remote-usage:provider/model-1:meter",
            "remote-usage:provider/model-1:blocked",
            "remote-usage:provider/model-2:meter",
        ];
        let rig = rig(cx, 0, Page::Start, |s| {
            crate::store::remote_usage::fixtures::seed(s, "test-agent", crate::util::now_ms())
        });
        let shown = |cx: &mut TestAppContext, selector: &'static str| {
            VisualTestContext::from_window(rig.handle, cx)
                .debug_bounds(selector)
                .is_some()
        };
        assert!(shown(cx, HEADING), "the provider heading carries it");
        for selector in SHOWN {
            assert!(shown(cx, selector), "{selector}");
        }
        for selector in HIDDEN {
            assert!(!shown(cx, selector), "{selector}");
        }

        // Searching: no heading, so the provider's first row carries what
        // the heading did; the other rows keep only their own quotas.
        search(cx, &rig, "provider/model");
        assert!(!shown(cx, HEADING), "the search list has no headings");
        let first = listed(cx, &rig)[0].clone();
        assert_eq!(first, "provider/model-1");
        for selector in SHOWN {
            assert!(shown(cx, selector), "{selector}");
        }
        assert!(shown(cx, "remote-usage:provider/model-1:meter"));
        for selector in &HIDDEN[1..] {
            assert!(!shown(cx, selector), "{selector}");
        }

        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.store.update(cx, |s, cx| {
                    s.set_launch_target("test-agent", Some("thor-id".into()), cx)
                });
                app.open_model_picker(window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        search(cx, &rig, "provider/model");
        assert_eq!(listed(cx, &rig).len(), 3, "the rows are still listed");
        for selector in SHOWN {
            assert!(!shown(cx, selector), "{selector} while another node pays");
        }
    }

    #[gpui_kit::test]
    fn recent_keeps_one_shared_budget_when_the_provider_heading_is_gone(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |s| {
            crate::store::remote_usage::fixtures::seed(s, "test-agent", crate::util::now_ms());
        });
        let store = rig.app.read_with(cx, |app, _| app.store.clone());
        let recent = store.read_with(cx, |store, _| {
            let models = store.models("test-agent");
            ["model-1", "model-0", "model-2"]
                .map(|id| models.iter().find(|m| m.model == id).unwrap().key())
        });
        let set_recent = |cx: &mut TestAppContext, count| {
            cx.update_window(rig.handle, |_, window, cx| {
                store.update(cx, |s, cx| {
                    s.prefs
                        .recent_models
                        .insert("test-agent".into(), recent[..count].to_vec());
                    cx.notify();
                });
                window.render_frame(cx);
            })
            .unwrap();
        };
        const SHARED: &str = "remote-usage:provider/model-1:meter";
        const HEADING: &str = "remote-heading-usage:provider \u{b7} \
            inference-gpu-worker-07.eu-central-1.research.example.test:meter";
        set_recent(cx, 1);
        let mut visual = VisualTestContext::from_window(rig.handle, cx);
        assert!(visual.debug_bounds(HEADING).is_some());
        assert!(visual.debug_bounds(SHARED).is_none());

        set_recent(cx, 3);
        let mut visual = VisualTestContext::from_window(rig.handle, cx);
        assert!(visual.debug_bounds(HEADING).is_none());
        assert!(visual.debug_bounds(SHARED).is_some());
        assert!(
            visual
                .debug_bounds("remote-usage:provider/model-2:blocked")
                .is_some()
        );
    }

    #[gpui_kit::test]
    fn local_account_usage_moves_from_heading_to_first_recent_row(cx: &mut TestAppContext) {
        use crate::store::accounts::AccountEntry;
        use querymt::plugin::{ProviderAccount, UsageLimit};

        const FIRST: &str = "anthropic/claude-sonnet-4-5";
        const SECOND: &str = "anthropic/claude-haiku-4-5";
        const HEADING: &str = "model-usage:anthropic";
        const FIRST_ROW: &str = "model-usage:Recent in Build:anthropic/claude-sonnet-4-5";
        const SECOND_ROW: &str = "model-usage:Recent in Build:anthropic/claude-haiku-4-5";
        let rig = rig(cx, 0, Page::Start, |store| {
            let mut account = ProviderAccount::new();
            account.push_limit(UsageLimit::new("weekly", 100.));
            store
                .runtime_mut_for_test("test-agent")
                .accounts
                .by_provider
                .insert("anthropic".into(), AccountEntry::Ok(account));
            store
                .prefs
                .recent_models
                .insert("test-agent".into(), vec![FIRST.into()]);
        });
        let shown = |cx: &mut TestAppContext, selector| {
            VisualTestContext::from_window(rig.handle, cx)
                .debug_bounds(selector)
                .is_some()
        };
        assert!(shown(cx, HEADING));
        assert!(!shown(cx, FIRST_ROW));

        cx.update_window(rig.handle, |_, window, cx| {
            let store = rig.app.read(cx).store.clone();
            store.update(cx, |store, cx| {
                store
                    .prefs
                    .recent_models
                    .insert("test-agent".into(), vec![FIRST.into(), SECOND.into()]);
                cx.notify();
            });
            window.render_frame(cx);
        })
        .unwrap();
        assert!(!shown(cx, HEADING));
        assert!(shown(cx, FIRST_ROW));
        assert!(!shown(cx, SECOND_ROW));
    }

    #[gpui_kit::test]
    fn a_nameless_node_shows_its_short_peer_id(cx: &mut TestAppContext) {
        let peer = "12D3KooWAbCdEfGhIjKlMnOpQrStUvWxYz1234";
        let named = "12D3KooWZyXwVuTsRqPoNmLkJiHgFeDcBa9876";
        let rig = rig(cx, 0, Page::Start, |store| {
            crate::store::launch::add_models_for_test(
                store,
                json!([
                    { "id": "codex/gpt-6.2-sol", "label": "gpt-6.2-sol",
                      "provider": "codex", "node_id": peer },
                    { "id": "codex/gpt-6.2-luna", "label": "gpt-6.2-luna",
                      "provider": "codex", "node_id": named },
                ]),
            );
            crate::store::launch::set_mesh_nodes_for_test(store, &[(named, "peer-beta")]);
        });
        let heads = headings(cx, &rig);
        assert!(
            heads.contains(&"codex · 12D3KooWAbCd\u{2026}WxYz1234".to_string()),
            "{heads:?}"
        );
        // The mesh's own name wins over the id.
        assert!(
            heads.contains(&"codex · peer-beta".to_string()),
            "{heads:?}"
        );
        // The full id still finds it.
        search(cx, &rig, peer);
        assert_eq!(listed(cx, &rig), ["codex/gpt-6.2-sol"]);
    }

    /// Two nodes with the same name keep a group each: the groups follow
    /// the node ID, the name is only the heading.
    #[gpui_kit::test]
    fn nodes_with_the_same_name_stay_apart(cx: &mut TestAppContext) {
        let (a, b) = (
            "12D3KooWAbCdEfGhIjKlMnOpQrStUvWxYz1234",
            "12D3KooWZyXwVuTsRqPoNmLkJiHgFeDcBa9876",
        );
        let rig = rig(cx, 0, Page::Start, |store| {
            crate::store::launch::add_models_for_test(
                store,
                json!([
                    { "id": "codex/gpt-6.2-sol", "label": "gpt-6.2-sol",
                      "provider": "codex", "node_id": a, "node_label": "peer-twin" },
                    { "id": "codex/gpt-6.2-luna", "label": "gpt-6.2-luna",
                      "provider": "codex", "node_id": b, "node_label": "peer-twin" },
                ]),
            );
        });
        let twins = headings(cx, &rig)
            .into_iter()
            .filter(|h| h == "codex · peer-twin")
            .count();
        assert_eq!(twins, 2);
    }

    #[gpui_kit::test]
    fn the_heading_in_view_stays_pinned(cx: &mut TestAppContext) {
        let rig = rig(cx, 30, Page::Start, |_| {});
        let picker = picker(cx, &rig);
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        };
        // At the top nothing is pinned.
        draw(cx);
        assert!(picker.read_with(cx, |p, _| p.sticky_heading()).is_none());
        // Into the long `bulk` group: its heading is pinned at the top.
        let (row, label) = picker.read_with(cx, |p, _| {
            let h = p.headings.borrow();
            let bulk = h.iter().find(|h| h.label == "bulk").unwrap();
            (bulk.row, bulk.label.clone())
        });
        let scroll = picker.read_with(cx, |p, _| p.scroll.clone());
        let origin = scroll.bounds().top();
        let top = scroll.bounds_for_item(row + 3).unwrap().top() - origin;
        scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), -top));
        draw(cx);
        draw(cx);
        let (heading, push) = picker
            .read_with(cx, |p, _| p.sticky_heading())
            .expect("pinned heading");
        assert_eq!(heading.label, label);
        assert_eq!(push, 0.);
        assert!(
            VisualTestContext::from_window(rig.handle, cx)
                .debug_bounds("model-sticky-heading")
                .is_some()
        );
    }

    #[gpui_kit::test]
    fn highlight_scrolls_into_view(cx: &mut TestAppContext) {
        let rig = rig(cx, 30, Page::Start, |_| {});
        for _ in 0..20 {
            keys(cx, &rig, "down");
        }
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        picker(cx, &rig).read_with(cx, |picker, cx| {
            let pickable = picker.pickable(cx);
            let ix = pickable[picker.cursor_at(&pickable, cx)].child;
            let list = picker.scroll.bounds();
            let row = picker.scroll.bounds_for_item(ix).expect("row laid out");
            let offset = picker.scroll.offset().y;
            let (top, bottom) = (row.top() + offset, row.bottom() + offset);
            assert!(
                top >= list.top() && bottom <= list.bottom(),
                "row {row:?} at offset {offset:?} not in {list:?}"
            );
        });
    }

    /// Moving up keeps the row below the pinned heading, not under it.
    #[gpui_kit::test]
    fn moving_up_clears_the_pinned_heading(cx: &mut TestAppContext) {
        let rig = rig(cx, 30, Page::Start, |_| {});
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        };
        for _ in 0..25 {
            keys(cx, &rig, "down");
        }
        draw(cx);
        let mut scrolled_up = 0;
        let mut last = picker(cx, &rig).read_with(cx, |p, _| p.scroll.offset().y);
        for _ in 0..22 {
            keys(cx, &rig, "up");
            draw(cx);
            draw(cx);
            picker(cx, &rig).read_with(cx, |picker, cx| {
                let pickable = picker.pickable(cx);
                let ix = pickable[picker.cursor_at(&pickable, cx)].child;
                let list = picker.scroll.bounds();
                let row = picker.scroll.bounds_for_item(ix).expect("row laid out");
                let offset = picker.scroll.offset().y;
                if offset > last {
                    scrolled_up += 1;
                }
                last = offset;
                let top = row.top() + offset;
                // The pinned heading covers the top of the list.
                let covered = picker
                    .sticky_heading()
                    .map_or(gpui_kit::px(0.), |(h, push)| {
                        let height = picker
                            .scroll
                            .bounds_for_item(h.row)
                            .map_or(gpui_kit::px(0.), |b| b.size.height);
                        height + gpui_kit::px(push)
                    });
                assert!(
                    top >= list.top() + covered,
                    "row {ix} at {top:?} under the heading (to {:?})",
                    list.top() + covered
                );
            });
        }
        assert!(scrolled_up > 0, "moving up never scrolled");
    }

    /// Moving down across a group boundary scrolls the next group's first
    /// row (and its heading) into view.
    #[gpui_kit::test]
    fn moving_down_shows_the_next_groups_first_row(cx: &mut TestAppContext) {
        let rig = rig(cx, 30, Page::Start, |_| {});
        let draw = |cx: &mut TestAppContext| {
            cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        };
        draw(cx);
        let mut firsts = 0;
        for _ in 0..12 {
            keys(cx, &rig, "down");
            draw(cx);
            draw(cx);
            picker(cx, &rig).read_with(cx, |picker, cx| {
                let pickable = picker.pickable(cx);
                let ix = pickable[picker.cursor_at(&pickable, cx)].child;
                let list = picker.scroll.bounds();
                let row = picker.scroll.bounds_for_item(ix).expect("row laid out");
                let offset = picker.scroll.offset().y;
                let (top, bottom) = (row.top() + offset, row.bottom() + offset);
                if picker.headings.borrow().iter().any(|h| h.row + 1 == ix) {
                    firsts += 1;
                }
                assert!(
                    top >= list.top() && bottom <= list.bottom(),
                    "row {ix} ({top:?}..{bottom:?}) not in {list:?}"
                );
            });
        }
        assert!(firsts >= 3, "crossed {firsts} group boundaries");
    }

    #[gpui_kit::test]
    fn enter_picks_the_highlighted_model(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Session, |_| {});
        search(cx, &rig, "gpt");
        keys(cx, &rig, "down enter");
        cx.run_until_parked();
        let request: serde_json::Value =
            serde_json::from_str(&rig.requests.try_recv().unwrap()).unwrap();
        assert_eq!(request["method"], "session/set_config_option");
        assert_eq!(request["params"]["configId"], "model");
        assert_eq!(request["params"]["value"], "openai/gpt-5-mini");
        assert!(!is_open(cx, &rig));
    }

    #[gpui_kit::test]
    fn enter_with_no_results_does_nothing(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Session, |_| {});
        search(cx, &rig, "zzzzzz");
        keys(cx, &rig, "enter");
        cx.run_until_parked();
        assert!(rig.requests.try_recv().is_err());
        assert!(is_open(cx, &rig));
    }

    /// model-picker / Enter on the Start page: the pick is the launch mode's model.
    #[gpui_kit::test]
    fn enter_on_the_start_page(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |s| s.prefs.launch_mode = "plan".into());
        search(cx, &rig, "sonnet");
        keys(cx, &rig, "enter");
        rig.app.read_with(cx, |app, cx| {
            let store = app.store.read(cx);
            let model = store.launch_model("test-agent", "plan").unwrap();
            assert_eq!(model.id, "anthropic/claude-sonnet-4-5");
            assert_eq!(
                store.prefs.mode_models["test-agent"]["plan"],
                ["anthropic/claude-sonnet-4-5"]
            );
            assert!(!store.prefs.mode_models["test-agent"].contains_key("build"));
        });
        assert!(!is_open(cx, &rig));
    }

    const SONNET: &str = "anthropic/claude-sonnet-4-5";
    const GPT5: &str = "openai/gpt-5";
    const MINI: &str = "openai/gpt-5-mini";
    const O3: &str = "openai/o3";

    /// Record uses, oldest first: `(mode, key)`.
    fn uses(store: &mut AgentsStore, uses: &[(&str, &str)]) {
        for (mode, key) in uses {
            store.note_model_use("test-agent", Some(mode), key);
        }
    }

    /// A session in `mode` on `model` (the Session page).
    fn in_mode(mode: &'static str, model: Option<&'static str>) -> impl FnOnce(&mut SessionView) {
        move |view| {
            view.mode = Some(mode.into());
            view.model = model.map(str::to_owned);
        }
    }

    /// The first group: its heading, and per row the id and the other mode named.
    fn first_group(cx: &mut TestAppContext, rig: &Rig) -> (String, Vec<(String, Option<String>)>) {
        picker(cx, rig).read_with(cx, |picker, cx| {
            let group = picker.groups(cx).into_iter().next().expect("a group");
            let rows = group
                .shown
                .iter()
                .zip(group.modes)
                .map(|(m, mode)| (m.id.clone(), mode.map(|(_, label)| label)))
                .collect();
            (group.label, rows)
        })
    }

    /// The scroller's rows' bounds fit inside the scroller (after a frame).
    fn row_in_view(cx: &mut TestAppContext, rig: &Rig) -> bool {
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        picker(cx, rig).read_with(cx, |picker, cx| {
            let pickable = picker.pickable(cx);
            let child = pickable[picker.cursor_at(&pickable, cx)].child;
            let list = picker.scroll.bounds();
            let row = picker.scroll.bounds_for_item(child).expect("row laid out");
            let offset = picker.scroll.offset().y;
            row.top() + offset >= list.top() && row.bottom() + offset <= list.bottom()
        })
    }

    #[gpui_kit::test]
    fn recent_group_in_plan_mode(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            0,
            Page::Session,
            |s| {
                uses(
                    s,
                    &[
                        ("build", O3),
                        ("build", MINI),
                        ("plan", GPT5),
                        ("plan", SONNET),
                    ],
                );
            },
            in_mode("plan", Some(MINI)),
        );
        let (heading, rows) = first_group(cx, &rig);
        assert_eq!(heading, "Recent in Plan");
        let ids: Vec<&str> = rows.iter().map(|(id, _)| id.as_str()).collect();
        assert_eq!(ids, [MINI, SONNET, GPT5, O3]);
        assert_eq!(
            rows[3].1.as_deref(),
            Some("Build"),
            "the other mode is named"
        );
        assert!(rows[..3].iter().all(|(_, mode)| mode.is_none()));
        // The highlight starts on the previous model, not the current one.
        assert_eq!(highlighted(cx, &rig), SONNET);
    }

    #[gpui_kit::test]
    fn recent_group_on_the_start_page(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |s| {
            s.prefs.launch_mode = "review".into();
            s.prefs
                .launch_models
                .insert("test-agent".into(), GPT5.into());
            uses(s, &[("build", O3)]);
        });
        let (heading, rows) = first_group(cx, &rig);
        assert_eq!(heading, "Recent in Review");
        assert_eq!(
            rows,
            [
                (GPT5.to_string(), None),
                (O3.to_string(), Some("Build".to_string()))
            ]
        );
    }

    #[gpui_kit::test]
    fn recent_group_in_the_delegate_dialog(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |_| {});
        // What the delegate dialog sets: no mode, its own recent models and route.
        let models = rig.app.read_with(cx, |app, cx| {
            let store = app.store.read(cx);
            [O3, GPT5]
                .iter()
                .map(|id| {
                    store
                        .models("test-agent")
                        .iter()
                        .find(|m| m.id == *id)
                        .unwrap()
                        .clone()
                })
                .collect::<Vec<_>>()
        });
        picker(cx, &rig).update(cx, |picker, _| {
            picker.set_target(Some(super::Target::Launch {
                agent: "test-agent".into(),
                local: true,
                mode: None,
            }));
            picker.set_overrides(Some(models), Some(Some(MINI.into())));
        });
        let (heading, rows) = first_group(cx, &rig);
        assert_eq!(heading, "Recent");
        assert_eq!(
            rows,
            [
                (MINI.to_string(), None),
                (O3.to_string(), None),
                (GPT5.to_string(), None)
            ]
        );
    }

    #[gpui_kit::test]
    fn recent_model_is_not_repeated_under_its_provider(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            0,
            Page::Session,
            |s| uses(s, &[("plan", SONNET)]),
            in_mode("plan", Some(MINI)),
        );
        let (_, rows) = first_group(cx, &rig);
        assert!(rows.iter().any(|(id, _)| id == SONNET));
        let all = listed(cx, &rig);
        assert_eq!(all.iter().filter(|id| *id == SONNET).count(), 1, "{all:?}");
        assert_eq!(all.iter().filter(|id| *id == MINI).count(), 1, "{all:?}");
    }

    #[gpui_kit::test]
    fn no_recent_group(cx: &mut TestAppContext) {
        let rig = rig_with(cx, 0, Page::Session, |_| {}, in_mode("build", None));
        picker(cx, &rig).read_with(cx, |picker, cx| {
            let first = picker.groups(cx).into_iter().next().unwrap();
            assert_eq!(first.kind, super::Kind::Provider);
            assert_eq!(first.label, "anthropic");
        });
    }

    #[gpui_kit::test]
    fn picker_opens_on_the_previous_model(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            0,
            Page::Session,
            |s| uses(s, &[("build", SONNET), ("build", MINI)]),
            in_mode("build", Some(MINI)),
        );
        assert_eq!(highlighted(cx, &rig), SONNET);
        keys(cx, &rig, "enter");
        cx.run_until_parked();
        let request: serde_json::Value =
            serde_json::from_str(&rig.requests.try_recv().unwrap()).unwrap();
        assert_eq!(request["params"]["configId"], "model");
        assert_eq!(request["params"]["value"], SONNET);
    }

    #[gpui_kit::test]
    fn the_current_model_is_in_view_when_the_picker_opens(cx: &mut TestAppContext) {
        let rig = rig(cx, 30, Page::Start, |s| {
            s.prefs
                .launch_models
                .insert("test-agent".into(), "bulk/m25".into());
        });
        assert_eq!(highlighted(cx, &rig), "bulk/m25");
        assert!(row_in_view(cx, &rig));
    }

    /// The scroll position of an earlier opening does not hide the highlight
    /// of the next one.
    #[gpui_kit::test]
    fn highlight_is_in_view_when_the_picker_opens(cx: &mut TestAppContext) {
        let rig = rig(cx, 30, Page::Start, |_| {});
        let scroll = picker(cx, &rig).read_with(cx, |p, _| p.scroll.clone());
        scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), -gpui_kit::px(900.)));
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.model_picker.update(cx, |picker, cx| {
                    picker.close(cx);
                });
                app.open_model_picker(window, cx);
            });
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert!(row_in_view(cx, &rig));
        assert_eq!(scroll.offset().y, gpui_kit::px(0.), "back at the top");
    }

    #[gpui_kit::test]
    fn refresh_while_open(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |_| {});
        for _ in 0..10 {
            if highlighted(cx, &rig) == GPT5 {
                break;
            }
            keys(cx, &rig, "down");
        }
        assert_eq!(highlighted(cx, &rig), GPT5);
        // A refresh brings three models that sort above it.
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                crate::store::launch::add_models_for_test(
                    s,
                    json!([
                        { "id": "new/a", "label": "New A", "provider": "new" },
                        { "id": "new/b", "label": "New B", "provider": "new" },
                        { "id": "new/c", "label": "New C", "provider": "new" },
                    ]),
                );
                s.runtime_mut_for_test("test-agent").models.rotate_right(3);
                cx.notify();
            })
        });
        assert_eq!(highlighted(cx, &rig), GPT5);
        keys(cx, &rig, "enter");
        rig.app.read_with(cx, |app, cx| {
            let model = app
                .store
                .read(cx)
                .launch_model("test-agent", "build")
                .unwrap();
            assert_eq!(model.id, GPT5);
        });
    }

    #[gpui_kit::test]
    fn highlighted_model_disappears(cx: &mut TestAppContext) {
        let key = crate::store::model_key("codex/remote", Some("peer-thor"));
        let rig = rig(cx, 0, Page::Start, |store| {
            crate::store::launch::add_models_for_test(
                store,
                json!([{ "id": "codex/remote", "label": "Remote", "provider": "codex",
                         "node_id": "peer-thor", "node_label": "thor" }]),
            )
        });
        picker(cx, &rig).update(cx, |picker, _| *picker.cursor.get_mut() = Some(key.clone()));
        assert_eq!(highlighted(cx, &rig), key);
        // `thor` leaves the mesh.
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                s.runtime_mut_for_test("test-agent")
                    .models
                    .retain(|m| m.node_id.is_none());
                cx.notify();
            })
        });
        // Back where it starts when the picker opens: the current model.
        assert_eq!(highlighted(cx, &rig), SONNET);
        assert_eq!(cursor(cx, &rig), 0);
        // Drawn there, it stays there when `thor` comes back.
        assert!(is_open(cx, &rig));
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                crate::store::launch::add_models_for_test(
                    s,
                    json!([{ "id": "codex/remote", "label": "Remote", "provider": "codex",
                             "node_id": "peer-thor", "node_label": "thor" }]),
                );
                cx.notify();
            })
        });
        assert_eq!(highlighted(cx, &rig), SONNET);
    }

    /// When the highlighted model leaves a scrolled list, the row the
    /// highlight returns to is brought into view.
    #[gpui_kit::test]
    fn the_returned_highlight_is_in_view(cx: &mut TestAppContext) {
        let key = crate::store::model_key("codex/remote", Some("peer-thor"));
        let rig = rig(cx, 30, Page::Start, |store| {
            crate::store::launch::add_models_for_test(
                store,
                json!([{ "id": "codex/remote", "label": "Remote", "provider": "codex",
                         "node_id": "peer-thor", "node_label": "thor" }]),
            )
        });
        picker(cx, &rig).update(cx, |picker, _| *picker.cursor.get_mut() = Some(key.clone()));
        let scroll = picker(cx, &rig).read_with(cx, |p, _| p.scroll.clone());
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), -gpui_kit::px(900.)));
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                s.runtime_mut_for_test("test-agent")
                    .models
                    .retain(|m| m.node_id.is_none());
                cx.notify();
            })
        });
        cx.update_window(rig.handle, |_, window, cx| {
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
        assert_eq!(highlighted(cx, &rig), SONNET);
        assert!(row_in_view(cx, &rig));
    }

    /// The position (window coordinates) of the middle of the model row `n`.
    fn row_centre(
        cx: &mut TestAppContext,
        rig: &Rig,
        n: usize,
    ) -> gpui_kit::Point<gpui_kit::Pixels> {
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        picker(cx, rig).read_with(cx, |picker, cx| {
            let child = picker.pickable(cx)[n].child;
            picker
                .scroll
                .bounds_for_item(child)
                .expect("row laid out")
                .center()
        })
    }

    fn move_mouse(cx: &mut TestAppContext, rig: &Rig, at: gpui_kit::Point<gpui_kit::Pixels>) {
        VisualTestContext::from_window(rig.handle, cx).simulate_mouse_move(
            at,
            None,
            gpui_kit::Modifiers::none(),
        );
        cx.run_until_parked();
    }

    #[gpui_kit::test]
    fn hover_then_enter(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |_| {});
        assert_eq!(cursor(cx, &rig), 0);
        let fourth = picker(cx, &rig).read_with(cx, |p, cx| p.pickable(cx)[3].key.clone());
        let at = row_centre(cx, &rig, 3);
        move_mouse(cx, &rig, at);
        // One highlight, on the row under the mouse (the fill follows it).
        assert_eq!(highlighted(cx, &rig), fourth);
        assert_eq!(cursor(cx, &rig), 3);
        keys(cx, &rig, "enter");
        rig.app.read_with(cx, |app, cx| {
            let model = app
                .store
                .read(cx)
                .launch_model("test-agent", "build")
                .unwrap();
            assert_eq!(model.key(), fourth);
        });
    }

    #[gpui_kit::test]
    fn arrow_keys_with_a_resting_mouse(cx: &mut TestAppContext) {
        let rig = rig(cx, 30, Page::Start, |_| {});
        let at = row_centre(cx, &rig, 1);
        move_mouse(cx, &rig, at);
        assert_eq!(cursor(cx, &rig), 1);
        for _ in 0..3 {
            keys(cx, &rig, "down");
        }
        // The list scrolled under the resting mouse; the highlight is three
        // models further down, not on the row under the mouse.
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(cursor(cx, &rig), 4);
    }

    /// Models for the search ranking tests: `claude-sonnet-4` ahead of the
    /// fixture's `claude-sonnet-4-5` in the catalog.
    fn with_sonnet_4(store: &mut AgentsStore) {
        crate::store::launch::add_models_for_test(
            store,
            json!([{ "id": "anthropic/claude-sonnet-4", "label": "Claude Sonnet 4",
                     "provider": "anthropic" }]),
        );
        store
            .runtime_mut_for_test("test-agent")
            .models
            .rotate_right(1);
    }

    #[gpui_kit::test]
    fn one_list_across_providers(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |store| {
            let mut extra = vec![json!({ "id": "openrouter/anthropic/claude-sonnet-4-5",
                "label": "Claude Sonnet 4.5", "provider": "openrouter" })];
            extra.extend((0..10).map(|i| {
                json!({ "id": format!("openrouter/vendor/songbird-{i}"),
                        "label": format!("Songbird {i}"), "provider": "openrouter" })
            }));
            crate::store::launch::add_models_for_test(store, json!(extra));
        });
        search(cx, &rig, "sonnet 4 5");
        let found = listed(cx, &rig);
        let mut first_two = found[..2].to_vec();
        first_two.sort();
        assert_eq!(
            first_two,
            [
                "anthropic/claude-sonnet-4-5",
                "openrouter/anthropic/claude-sonnet-4-5"
            ],
            "{found:?}"
        );
        // One list, no heading, and every row names its provider.
        picker(cx, &rig).read_with(cx, |picker, cx| {
            let groups = picker.groups(cx);
            assert_eq!(groups.len(), 1);
            assert_eq!(groups[0].kind, super::Kind::Flat);
        });
        assert_eq!(headings(cx, &rig), [String::new()]);
    }

    #[gpui_kit::test]
    fn recent_model_first_among_similar_matches(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |store| {
            with_sonnet_4(store);
            uses(store, &[("build", SONNET)]);
        });
        search(cx, &rig, "sonnet");
        assert_eq!(listed(cx, &rig)[0], SONNET);
        // Without the use, the shorter name leads.
        let plain = rig_without_use(cx);
        assert_eq!(plain[0], "anthropic/claude-sonnet-4", "{plain:?}");
    }

    /// Search `sonnet` with no recent model: the ids, best first.
    fn rig_without_use(cx: &mut TestAppContext) -> Vec<String> {
        let rig = rig(cx, 0, Page::Start, with_sonnet_4);
        search(cx, &rig, "sonnet");
        listed(cx, &rig)
    }

    #[gpui_kit::test]
    fn current_modes_recent_model_before_another_modes(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            0,
            Page::Session,
            |store| {
                // `claude-sonnet-4-5` is ahead in the catalog.
                with_sonnet_4(store);
                store
                    .runtime_mut_for_test("test-agent")
                    .models
                    .rotate_left(1);
                uses(
                    store,
                    &[("build", SONNET), ("plan", "anthropic/claude-sonnet-4")],
                );
            },
            in_mode("plan", Some(MINI)),
        );
        search(cx, &rig, "sonnet");
        let found = listed(cx, &rig);
        let at = |id: &str| found.iter().position(|f| f == id).expect(id);
        assert!(at("anthropic/claude-sonnet-4") < at(SONNET), "{found:?}");
    }

    #[gpui_kit::test]
    fn a_loose_recent_match_does_not_overtake(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |store| {
            crate::store::launch::add_models_for_test(
                store,
                json!([{ "id": "google/gemini-pro-t5", "label": "Gemini Pro T5",
                         "provider": "google" }]),
            );
            uses(store, &[("build", "google/gemini-pro-t5")]);
        });
        search(cx, &rig, "gpt5");
        let found = listed(cx, &rig);
        let at = |id: &str| found.iter().position(|f| f == id).expect(id);
        assert!(at(GPT5) < at("google/gemini-pro-t5"), "{found:?}");
    }

    /// Whether the page's prompt (Start's or the session's) has the focus.
    fn prompt_focused(cx: &mut TestAppContext, rig: &Rig) -> bool {
        cx.update_window(rig.handle, |_, window, cx| {
            let app = rig.app.read(cx);
            let prompt = if app.page == Page::Session {
                app.pane.read(cx).prompt.clone()
            } else {
                app.prompt.clone()
            };
            gpui_kit::Focusable::focus_handle(&prompt, cx).is_focused(window)
        })
        .unwrap()
    }

    #[gpui_kit::test]
    fn picking_a_model_returns_focus_to_the_prompt(cx: &mut TestAppContext) {
        for page in [Page::Start, Page::Session] {
            let rig = rig(cx, 0, page, |_| {});
            assert!(!prompt_focused(cx, &rig), "the picker's search has focus");
            search(cx, &rig, "sonnet");
            keys(cx, &rig, "enter");
            assert!(prompt_focused(cx, &rig), "{page:?}: prompt after picking");
        }
    }

    #[gpui_kit::test]
    fn escape_closes_the_picker_and_focuses_the_prompt(cx: &mut TestAppContext) {
        for page in [Page::Start, Page::Session] {
            let rig = rig(cx, 0, page, |_| {});
            keys(cx, &rig, "escape");
            assert!(!is_open(cx, &rig));
            assert!(prompt_focused(cx, &rig), "{page:?}: prompt after Esc");
        }
    }

    #[gpui_kit::test]
    fn escape_closes_the_options_and_focuses_the_prompt(cx: &mut TestAppContext) {
        for page in [Page::Start, Page::Session] {
            let rig = rig(cx, 0, page, |_| {});
            // Closed first: its closing hands the focus to the prompt.
            rig.app.update(cx, |app, cx| {
                app.model_picker.update(cx, |picker, cx| {
                    picker.close(cx);
                })
            });
            cx.run_until_parked();
            cx.update_window(rig.handle, |_, window, cx| {
                rig.app.update(cx, |app, cx| {
                    app.options_open = page == Page::Start;
                    app.pane
                        .update(cx, |pane, _| pane.options_open = page == Page::Session);
                    // A click on the Options button leaves the shell focused.
                    app.app_focus.focus(window, cx);
                });
                window.render_frame(cx);
            })
            .unwrap();
            assert!(!prompt_focused(cx, &rig));
            keys(cx, &rig, "escape");
            rig.app.read_with(cx, |app, cx| {
                assert!(!app.options_open && !app.pane.read(cx).options_open)
            });
            assert!(prompt_focused(cx, &rig), "{page:?}: prompt after Esc");
        }
    }

    #[gpui_kit::test]
    fn a_read_only_session_keeps_focus_on_the_shell(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            0,
            Page::Session,
            |_| {},
            |view| {
                view.access = Some(crate::session::SessionAccess {
                    reason: None,
                    owner_session_id: None,
                })
            },
        );
        keys(cx, &rig, "escape");
        assert!(!prompt_focused(cx, &rig));
        cx.update_window(rig.handle, |_, window, cx| {
            assert!(rig.app.read(cx).app_focus.is_focused(window));
        })
        .unwrap();
    }
}
