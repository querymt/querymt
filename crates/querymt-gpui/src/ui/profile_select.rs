//! Searchable selects of the Start composer's Options (Profile, Target), in
//! the app's select style (trigger like the settings pill selects, menu like
//! the session search): the search fuzzy-matches name, id and description,
//! so long lists (dozens of mesh hosts) stay quick to pick from.

use gpui_kit::assets::IconName;
use gpui_kit::base::{Align, ElementExt as _, Placement, Positioner};
use gpui_kit::component::input::InputState;
use gpui_kit::component::{h_flex, v_flex, window_paddings};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::{QmtApp, kit};
use crate::store::launch::OWNER_DEFAULT_PROFILE;
use crate::store::types::provider::{DEFAULT_PROFILE, Profile};
use crate::theme::Palette;

#[derive(Clone, Debug, PartialEq)]
pub struct ProfileItem {
    pub id: String,
    pub name: String,
    pub description: String,
    /// Leading icon of the row (targets: this machine or a mesh host).
    pub icon: Option<IconName>,
    /// Greyed out and not selectable; the description says why.
    pub disabled: bool,
}

/// A select of the Options popover.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum OptionMenu {
    Profile,
    Target,
}

impl OptionMenu {
    /// Popover key (see [`kit::Dismissed`]).
    fn key(self) -> &'static str {
        match self {
            Self::Profile => "profile-menu",
            Self::Target => "target-menu",
        }
    }

    fn placeholder(self) -> &'static str {
        match self {
            Self::Profile => "Search by name, ID or description",
            Self::Target => "Search hosts by name or ID",
        }
    }

    fn empty(self) -> &'static str {
        match self {
            Self::Profile => "No matching profiles",
            Self::Target => "No matching hosts",
        }
    }

    /// Mono tag at the end of a row: a profile's id, or a host's short peer
    /// id (enough to tell hosts with the same name apart). The search still
    /// matches the whole id.
    fn tag(self, id: &str) -> Option<String> {
        match self {
            Self::Profile => Some(id.to_owned()),
            Self::Target if id == LOCAL_TARGET => None,
            Self::Target => Some(crate::util::short_peer(id)),
        }
    }
}

/// Id of "Local" among the targets.
const LOCAL_TARGET: &str = "local";

/// "Default profile" first, then the agent's own profiles, as in the desktop
/// app; empty when the agent reports no profiles.
fn profile_items(profiles: &[Profile]) -> Vec<ProfileItem> {
    if profiles.is_empty() {
        return Vec::new();
    }
    let default = ProfileItem {
        id: DEFAULT_PROFILE.into(),
        name: "Default profile".into(),
        description: "Use the agent default.".into(),
        icon: None,
        disabled: false,
    };
    std::iter::once(default)
        .chain(
            profiles
                .iter()
                .filter(|p| p.id != DEFAULT_PROFILE)
                .map(|p| ProfileItem {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    description: p.description.clone(),
                    icon: None,
                    disabled: false,
                }),
        )
        .collect()
}

/// "Owner default" first, then the mesh peer's own profiles.
fn peer_profile_items(profiles: &[Profile]) -> Vec<ProfileItem> {
    let default = ProfileItem {
        id: OWNER_DEFAULT_PROFILE.into(),
        name: "Owner default".into(),
        description: "Use the peer's active profile.".into(),
        icon: None,
        disabled: false,
    };
    std::iter::once(default)
        .chain(profiles.iter().map(|p| ProfileItem {
            id: p.id.clone(),
            name: p.name.clone(),
            description: p.description.clone(),
            icon: None,
            disabled: false,
        }))
        .collect()
}

/// Items matching `query`, best first; equal scores keep the list order.
/// Items that cannot be selected come after all others.
fn search(items: Vec<ProfileItem>, query: &str) -> Vec<ProfileItem> {
    let ranked = crate::search::rank_tiered(
        query,
        &items,
        |p| vec![p.name.clone()],
        |p| vec![p.id.clone(), p.description.clone()],
    );
    let mut slots: Vec<Option<ProfileItem>> = items.into_iter().map(Some).collect();
    let mut found: Vec<ProfileItem> = ranked
        .into_iter()
        .filter_map(|(i, _)| slots[i].take())
        .collect();
    found.sort_by_key(|item| item.disabled);
    found
}

/// Gap between the menu and the window edge.
const MENU_MARGIN: f32 = 8.;
/// Bounds of the scrolling row list (about 3 to 9 rows).
const MIN_LIST_H: f32 = 96.;
const MAX_LIST_H: f32 = 280.;

/// The searchable selects of the Start Options (Profile, Target): the open
/// one, its search and highlighted row, and where the menu was placed. One
/// menu is open at a time. It holds no `Context`: the page methods call it,
/// then notify and talk to the store.
pub(super) struct OptionSelect {
    /// The open select.
    pub(super) menu: Option<OptionMenu>,
    pub(super) query: Entity<InputState>,
    pub(super) cursor: usize,
    pub(super) scroll: ScrollHandle,
    /// Last painted trigger bounds per select and window height, to place the menu.
    pub(super) triggers: [Bounds<Pixels>; 2],
    pub(super) viewport_h: Pixels,
    /// Width of the window without its frame, which the menu keeps inside.
    pub(super) room_w: Pixels,
    /// Where the open select menu was placed (it overhangs the Options panel).
    pub(super) menu_bounds: std::rc::Rc<std::cell::Cell<Bounds<Pixels>>>,
}

impl OptionSelect {
    pub(super) fn new(window: &mut Window, cx: &mut App) -> Self {
        Self::with_query(
            cx.new(|cx| {
                InputState::new(window, cx).placeholder("Search by name, ID or description")
            }),
        )
    }

    fn with_query(query: Entity<InputState>) -> Self {
        Self {
            menu: None,
            query,
            cursor: 0,
            scroll: ScrollHandle::new(),
            triggers: Default::default(),
            viewport_h: px(0.),
            room_w: px(0.),
            menu_bounds: Default::default(),
        }
    }

    /// A menu is open.
    pub(super) fn has_overlay(&self) -> bool {
        self.menu.is_some()
    }

    /// Typing in the search starts again at the first row.
    pub(super) fn reset_cursor(&mut self) {
        self.cursor = 0;
        self.scroll.scroll_to_item(0);
    }

    /// Move the highlighted row down or up among `len` rows, wrapping.
    /// Whether it moved (there is no row to move to when `len` is 0).
    pub(super) fn step_cursor(&mut self, down: bool, len: usize) -> bool {
        if len == 0 {
            return false;
        }
        self.cursor = if down {
            (self.cursor + 1) % len
        } else {
            (self.cursor + len - 1) % len
        };
        self.scroll.scroll_to_item(self.cursor);
        true
    }
}

/// What a select shows.
struct Choices {
    agent: String,
    /// Profile select for a mesh peer: its profiles are listed.
    peer: Option<String>,
    selected: String,
    items: Vec<ProfileItem>,
}

impl QmtApp {
    fn choices(&self, menu: OptionMenu, cx: &App) -> Option<Choices> {
        match menu {
            OptionMenu::Profile => self.profile_choices(cx),
            OptionMenu::Target => self.target_choices(cx),
        }
    }

    fn profile_choices(&self, cx: &App) -> Option<Choices> {
        let store = self.store.read(cx);
        let agent = store.primary_agent()?;
        if let Some(peer) = store.launch_state().target.clone() {
            let profiles = store
                .peer_profiles(&agent, &peer)
                .map(|p| p.profiles.as_slice())
                .unwrap_or_default();
            return Some(Choices {
                selected: store
                    .launch_state()
                    .remote_profile
                    .clone()
                    .unwrap_or_else(|| OWNER_DEFAULT_PROFILE.into()),
                items: peer_profile_items(profiles),
                agent,
                peer: Some(peer),
            });
        }
        let items = profile_items(store.profiles(&agent));
        (!items.is_empty()).then(|| Choices {
            selected: store.launch_profile(&agent).to_string(),
            agent,
            peer: None,
            items,
        })
    }

    /// Local, then the agent's mesh hosts; only when there is a host.
    fn target_choices(&self, cx: &App) -> Option<Choices> {
        let store = self.store.read(cx);
        let agent = store.primary_agent()?;
        let targets = store.launch_targets(&agent);
        if targets.len() < 2 {
            return None;
        }
        let items = targets
            .into_iter()
            .map(|t| ProfileItem {
                id: t.node_id.clone().unwrap_or_else(|| LOCAL_TARGET.into()),
                name: t.label,
                description: if t.denied {
                    "Does not share sessions with you".into()
                } else if t.unavailable {
                    "Unavailable · not reachable on the mesh".into()
                } else {
                    t.detail
                },
                icon: Some(if t.node_id.is_some() {
                    IconName::Network
                } else {
                    IconName::Monitor
                }),
                disabled: t.denied,
            })
            .collect();
        Some(Choices {
            selected: store
                .launch_state()
                .target
                .clone()
                .unwrap_or_else(|| LOCAL_TARGET.into()),
            agent,
            peer: None,
            items,
        })
    }

    /// Loading or error line of a mesh peer's profiles, under the picker. That
    /// the peer does not share its sessions is said in the composer.
    pub(super) fn peer_profiles_note(&self, p: &Palette, cx: &mut Context<Self>) -> Option<Div> {
        let store = self.store.read(cx);
        let agent = store.primary_agent()?;
        let peer = store.launch_state().target.clone()?;
        if store.launch_target_denied(&agent).is_some() {
            return None;
        }
        let state = store.peer_profiles(&agent, &peer)?;
        if state.loading {
            return Some(
                h_flex()
                    .gap_1p5()
                    .text_xs()
                    .text_color(p.muted)
                    .child(kit::spinner("peer-profiles-spin", 12., p.muted))
                    .child("Loading the peer's profiles…"),
            );
        }
        let error = state.error.clone()?;
        Some(
            h_flex()
                .gap_1p5()
                .text_xs()
                .text_color(p.danger)
                .child(kit::icon(IconName::CircleAlert, 12., p.danger))
                .child(div().flex_1().min_w_0().child(error))
                .child(
                    kit::flat_btn("peer-profiles-retry", true, true, p)
                        .h(kit::rpx(26.))
                        .child("Retry")
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.store
                                .update(cx, |s, cx| s.load_peer_profiles(&agent, &peer, cx))
                        })),
                ),
        )
    }

    /// Items of the open select matching its search query.
    fn matched_items(&self, cx: &App) -> Vec<ProfileItem> {
        let Some(menu) = self.start.select.menu else {
            return Vec::new();
        };
        let query = self.start.select.query.read(cx).value().to_string();
        self.choices(menu, cx)
            .map_or_else(Vec::new, |c| search(c.items, &query))
    }

    pub(super) fn open_option_menu(
        &mut self,
        menu: OptionMenu,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        let selected = self.choices(menu, cx).map(|c| c.selected);
        self.start.select.menu = Some(menu);
        self.start.select.query.update(cx, |s, cx| {
            s.set_value(SharedString::default(), window, cx);
            s.set_placeholder(menu.placeholder(), window, cx);
            s.focus(window, cx);
        });
        self.start.select.cursor = self
            .matched_items(cx)
            .iter()
            .position(|p| Some(&p.id) == selected.as_ref() && !p.disabled)
            .unwrap_or(0);
        self.start
            .select
            .scroll
            .scroll_to_item(self.start.select.cursor);
        cx.notify();
    }

    pub(super) fn close_option_menu(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if self.start.select.menu.take().is_some() {
            self.app_focus.focus(window, cx);
            cx.notify();
        }
    }

    fn pick_item(&mut self, id: &str, window: &mut Window, cx: &mut Context<Self>) {
        let Some(menu) = self.start.select.menu else {
            return;
        };
        match (menu, self.choices(menu, cx)) {
            (OptionMenu::Profile, Some(Choices { peer: Some(_), .. })) => {
                let id = id.to_owned();
                self.store
                    .update(cx, |s, cx| s.set_launch_remote_profile(Some(id), cx));
            }
            (OptionMenu::Profile, Some(Choices { agent, .. })) => {
                self.store
                    .update(cx, |s, cx| s.set_launch_profile(&agent, id, cx));
            }
            (OptionMenu::Target, Some(Choices { agent, .. })) => {
                let node = (id != LOCAL_TARGET).then(|| id.to_owned());
                self.store
                    .update(cx, |s, cx| s.set_launch_target(&agent, node, cx));
                // A peer's paths are completed from its sessions.
                self.start.workspace.update(cx, |_, cx| cx.notify());
            }
            (_, None) => {}
        }
        self.close_option_menu(window, cx);
    }

    /// Enter in the search box picks the highlighted row.
    pub(super) fn pick_option_at_cursor(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        if let Some(item) = self.matched_items(cx).get(self.start.select.cursor)
            && !item.disabled
        {
            let id = item.id.clone();
            self.pick_item(&id, window, cx);
        }
    }

    fn move_option_cursor(&mut self, down: bool, cx: &mut Context<Self>) {
        // Rows that cannot be selected are at the end.
        let items = self.matched_items(cx);
        let len = items.iter().filter(|i| !i.disabled).count();
        if self.start.select.step_cursor(down, len) {
            cx.notify();
        }
    }

    /// The Profile row of the Options popover, when the agent has profiles.
    pub(super) fn profile_picker(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.option_select(OptionMenu::Profile, p, cx)
    }

    /// The Target row of the Options popover, when the agent has mesh hosts.
    pub(super) fn target_picker(&self, p: &Palette, cx: &mut Context<Self>) -> Option<AnyElement> {
        self.option_select(OptionMenu::Target, p, cx)
    }

    fn option_select(
        &self,
        menu: OptionMenu,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let choices = self.choices(menu, cx)?;
        let open = self.start.select.menu == Some(menu);
        let current = choices.items.iter().find(|i| i.id == choices.selected);
        let label = current.map_or_else(|| choices.selected.clone(), |i| i.name.clone());
        let icon = current.and_then(|i| i.icon).unwrap_or(IconName::FileCog);
        // Same trigger as the settings pill selects (auth method).
        let trigger = kit::action_btn(
            match menu {
                OptionMenu::Profile => "opt-profile",
                OptionMenu::Target => "opt-target",
            },
            true,
            true,
            p,
        )
        .w_full()
        .justify_start()
        .when(open, |el| el.border_color(p.border_strong))
        .child(kit::icon(icon, 14., p.muted))
        .child(div().flex_1().min_w_0().truncate().child(label))
        .child(kit::icon(
            if open {
                IconName::ChevronUp
            } else {
                IconName::ChevronDown
            },
            13.,
            p.muted,
        ))
        .on_click(cx.listener(move |this, ev: &ClickEvent, window, cx| {
            if this.dismissed.closed_by(menu.key(), ev) {
                return;
            }
            if this.start.select.menu == Some(menu) {
                this.close_option_menu(window, cx);
            } else {
                this.open_option_menu(menu, window, cx);
            }
        }));

        // Below the trigger, flipped above it when the window is too short,
        // and kept inside the window either way.
        let trigger_bounds = self.start.select.triggers[menu as usize];
        let list = open.then(|| {
            let positioner = Positioner::side(trigger_bounds)
                .placement(Placement::Bottom)
                .align(Align::Start)
                .offset(kit::ui_px(cx, 4.))
                .margin(kit::ui_px(cx, MENU_MARGIN))
                .on_position({
                    let bounds = self.start.select.menu_bounds.clone();
                    move |pos| bounds.set(pos.bounds)
                });
            deferred(positioner.child(self.render_option_menu(menu, &choices.selected, p, cx)))
                .with_priority(2)
        });
        let this = cx.entity().downgrade();
        Some(
            div()
                .w_full()
                .child(trigger)
                .children(list)
                .on_prepaint(move |bounds, window, cx| {
                    let viewport = window.viewport_size();
                    let frame = window_paddings(window);
                    let room_w = viewport.width - frame.left - frame.right;
                    let _ = this.update(cx, |this, cx| {
                        let select = &mut this.start.select;
                        let slot = &mut select.triggers[menu as usize];
                        if *slot != bounds
                            || select.viewport_h != viewport.height
                            || select.room_w != room_w
                        {
                            *slot = bounds;
                            select.viewport_h = viewport.height;
                            select.room_w = room_w;
                            if select.menu == Some(menu) {
                                cx.notify();
                            }
                        }
                    });
                })
                .into_any_element(),
        )
    }

    /// Row-list height that lets the menu fit on the roomier side of the trigger.
    fn option_list_max_h(&self, menu: OptionMenu, cx: &App) -> Pixels {
        let trigger = self.start.select.triggers[menu as usize];
        let below = self.start.select.viewport_h - trigger.bottom();
        let above = trigger.top();
        // Search box, paddings, gap, offset, window margin and frame inset.
        let chrome = kit::ui_px(cx, 32. + 8. + 4. + 2. + 4. + MENU_MARGIN + 16.);
        (below.max(above) - chrome).clamp(kit::ui_px(cx, MIN_LIST_H), kit::ui_px(cx, MAX_LIST_H))
    }

    fn render_option_menu(
        &self,
        menu: OptionMenu,
        selected: &str,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let hover = p.card_hover;
        let rows: Vec<AnyElement> =
            self.matched_items(cx)
                .into_iter()
                .enumerate()
                .map(|(ix, item)| {
                    let checked = item.id == selected;
                    let id = item.id.clone();
                    let disabled = item.disabled;
                    let name = div()
                        .max_w(kit::rpx(180.))
                        .truncate()
                        .text_color(if disabled { p.dim } else { p.text })
                        .font_weight(if checked {
                            FontWeight::SEMIBOLD
                        } else {
                            FontWeight::MEDIUM
                        })
                        .child(item.name);
                    let description = div()
                        .text_size(kit::rpx(11.2))
                        .text_color(p.dim)
                        .child(item.description);
                    h_flex()
                        .id(kit::keyed(
                            match menu {
                                OptionMenu::Profile => "opt-profile-row",
                                OptionMenu::Target => "opt-target-row",
                            },
                            item.id.clone(),
                        ))
                        .debug_selector(|| format!("opt-row-{}", item.id))
                        .flex_none()
                        .px_2()
                        .gap_3()
                        .rounded(kit::rpx(6.))
                        .text_size(kit::rpx(12.))
                        .children(item.icon.map(|icon| kit::icon(icon, 13., p.dim)))
                        .map(|el| {
                            if disabled {
                                // The reason below the name, never cut off.
                                el.min_h(kit::rpx(30.)).py_1().cursor_default().child(
                                    v_flex().flex_1().min_w_0().child(name).child(description),
                                )
                            } else {
                                el.h(kit::rpx(30.))
                                    .cursor_pointer()
                                    .hover(move |s| s.bg(hover))
                                    .when(ix == self.start.select.cursor, |el| el.bg(hover))
                                    .child(name.flex_none())
                                    .child(description.flex_1().min_w_0().truncate())
                            }
                        })
                        .children(menu.tag(&item.id).map(|tag| {
                            div()
                                .flex_none()
                                .max_w(kit::rpx(110.))
                                .truncate()
                                .font_family(kit::mono_family(cx))
                                .text_size(kit::rpx(11.))
                                .text_color(p.dim)
                                .child(tag)
                        }))
                        .child(
                            div()
                                .flex_none()
                                .debug_selector(|| format!("opt-check-{}", item.id))
                                .child(kit::icon(IconName::Check, 13., p.accent))
                                .when(!checked, |el| el.invisible()),
                        )
                        .when(!disabled, |el| {
                            el.on_click(cx.listener(move |this, _, window, cx| {
                                this.pick_item(&id, window, cx)
                            }))
                        })
                        .into_any_element()
                })
                .collect();
        let empty = rows.is_empty();

        v_flex()
            .id(("opt-menu", menu as usize))
            .debug_selector(|| "opt-menu".into())
            .w(kit::rpx(460.))
            .max_w((self.start.select.room_w - kit::ui_px(cx, MENU_MARGIN * 2.)).max(px(0.)))
            .p_1()
            .gap_1()
            .rounded(kit::rpx(10.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border)
            .shadow_lg()
            .occlude()
            .on_mouse_down_out(cx.listener(move |this, ev: &MouseDownEvent, window, cx| {
                this.dismissed.record(menu.key(), ev);
                this.close_option_menu(window, cx);
            }))
            .capture_key_down(cx.listener(|this, ev: &KeyDownEvent, window, cx| {
                match ev.keystroke.key.as_str() {
                    "up" => this.move_option_cursor(false, cx),
                    "down" => this.move_option_cursor(true, cx),
                    "escape" => this.close_option_menu(window, cx),
                    _ => return,
                }
                cx.stop_propagation();
            }))
            // Search box like the session list's.
            .child(
                h_flex()
                    .h(kit::rpx(32.))
                    .px_2p5()
                    .gap_2()
                    .rounded(kit::rpx(8.))
                    .bg(p.card)
                    .border_1()
                    .border_color(p.border)
                    .child(kit::icon(IconName::Search, 14., p.dim))
                    .child(
                        kit::small_input(&self.start.select.query)
                            .appearance(false)
                            .flex_1(),
                    ),
            )
            .child(
                v_flex()
                    .id(("opt-list", menu as usize))
                    .max_h(self.option_list_max_h(menu, cx))
                    .overflow_y_scroll()
                    .track_scroll(&self.start.select.scroll)
                    .children(rows)
                    .when(empty, |el| {
                        el.child(
                            div()
                                .py_3()
                                .text_center()
                                .text_size(kit::rpx(12.))
                                .text_color(p.dim)
                                .child(menu.empty()),
                        )
                    })
                    .map(|el| self.smooth_scroll.region("option-list", el)),
            )
    }
}

#[cfg(test)]
mod tests {
    // Not a glob: `gpui_kit::*` would shadow the `#[test]` attribute.
    use super::{OptionMenu, OptionSelect, ProfileItem, profile_items, search};

    #[gpui_kit::test]
    fn option_select_moves_the_cursor_within_the_filtered_rows(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::component::input::InputState;
        let (query, _) = cx.add_window_view(InputState::new);
        let mut select = OptionSelect::with_query(query);
        assert!(!select.has_overlay());
        select.menu = Some(OptionMenu::Profile);
        assert!(select.has_overlay());

        // Down wraps at the last filtered row, up wraps at the first.
        assert!(select.step_cursor(true, 3));
        assert!(select.step_cursor(true, 3));
        assert_eq!(select.cursor, 2);
        assert!(select.step_cursor(true, 3));
        assert_eq!(select.cursor, 0);
        assert!(select.step_cursor(false, 3));
        assert_eq!(select.cursor, 2);

        // The search narrows the list: the cursor starts again, and with no
        // row left it stays put.
        select.reset_cursor();
        assert_eq!(select.cursor, 0);
        assert!(select.step_cursor(true, 1));
        assert_eq!(select.cursor, 0, "one row: the cursor wraps onto itself");
        assert!(!select.step_cursor(true, 0));
        assert_eq!(select.cursor, 0);
    }

    /// The menu is wider than a small window at a large interface size: it
    /// narrows to it, keeps its margins, and its rows their name, tag and
    /// check mark; a row is chosen with the keyboard and the mouse.
    #[gpui_kit::test]
    fn the_menu_keeps_inside_a_narrow_window(cx: &mut gpui_kit::TestAppContext) {
        use crate::ui::test_window::{fit, scroll, settle};
        use gpui_kit::{AppContext as _, Modifiers, VisualTestContext, px};
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::launch::peer_fixture();
        let profiles = (0..8).map(|i| {
            let id = format!("team-profile-{i}");
            profile(&id, &format!("Backend reviewer {i}"), "Reviews changes")
        });
        crate::store::launch::profiles_for_test(&mut store, profiles.collect());
        let store = cx.update(|cx| cx.new(|_| store));
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| crate::ui::QmtApp::new(store.clone(), window, cx))
        });
        let chosen = |cx: &mut gpui_kit::TestAppContext| {
            store.read_with(cx, |s, _| s.launch_profile("test-agent").to_string())
        };
        for at in [
            (16., 1300., 860.),
            (16., 900., 560.),
            (24., 900., 560.),
            (28., 900., 560.),
            (32., 900., 560.),
            (32., 900., 700.),
            (32., 1300., 860.),
        ] {
            let (ui, width, height) = at;
            let open = |cx: &mut gpui_kit::TestAppContext| {
                cx.update_window(handle, |_, window, cx| {
                    app.update(cx, |app, cx| {
                        app.go(crate::ui::Page::Start, cx);
                        app.start.options_open = true;
                        app.open_option_menu(OptionMenu::Profile, window, cx);
                    })
                })
                .unwrap();
                settle(cx, handle);
            };
            let bounds = |cx: &mut gpui_kit::TestAppContext, id: &'static str| {
                VisualTestContext::from_window(handle, cx)
                    .debug_bounds(id)
                    .unwrap_or_else(|| panic!("{at:?}: {id}"))
            };
            fit(cx, handle, &app, at);
            cx.update(|cx| {
                store.update(cx, |s, cx| {
                    s.set_launch_profile("test-agent", DEFAULT_PROFILE, cx)
                })
            });
            open(cx);
            let menu = bounds(cx, "opt-menu");
            // The menu is put on a whole pixel.
            let margin = px(super::MENU_MARGIN * ui / 16. - 1.);
            assert!(
                menu.left() >= margin && menu.right() <= px(width) - margin,
                "{at:?}: {menu:?}"
            );
            assert!(
                menu.top() >= margin && menu.bottom() <= px(height) - margin,
                "{at:?}: {menu:?}"
            );
            if ui == 16. {
                assert_eq!(menu.size.width, px(460.));
            }
            let (row, check) = (
                bounds(cx, "opt-row-default"),
                bounds(cx, "opt-check-default"),
            );
            assert!(row.is_contained_within(&menu), "{at:?}: {row:?}");
            assert!(check.is_contained_within(&row), "{at:?}: {check:?}");
            let size = px(13. * ui / 16.);
            assert!(
                (check.size.width - size).abs() < px(1.),
                "{at:?}: {check:?}"
            );

            // The keyboard: down one row.
            VisualTestContext::from_window(handle, cx).simulate_keystrokes("down enter");
            settle(cx, handle);
            assert_eq!(chosen(cx), "team-profile-0", "{at:?}");

            // The mouse: the last row, scrolled to.
            open(cx);
            let menu = bounds(cx, "opt-menu");
            let first = bounds(cx, "opt-row-default");
            scroll(cx, handle, first.center(), 3000.);
            let last = bounds(cx, "opt-row-team-profile-7");
            assert!(last.is_contained_within(&menu), "{at:?}: {last:?}");
            VisualTestContext::from_window(handle, cx)
                .simulate_click(last.center(), Modifiers::none());
            settle(cx, handle);
            assert_eq!(chosen(cx), "team-profile-7", "{at:?}");
        }
    }

    #[test]
    fn host_rows_end_with_the_short_peer_id() {
        assert_eq!(
            OptionMenu::Target
                .tag("12D3KooWAbCdEfGhIjKlMnOpWxYz1234")
                .as_deref(),
            Some("12D3KooWAbCd\u{2026}WxYz1234")
        );
        assert_eq!(OptionMenu::Target.tag("short").as_deref(), Some("short"));
        assert_eq!(OptionMenu::Target.tag("local"), None);
        assert_eq!(OptionMenu::Profile.tag("dev").as_deref(), Some("dev"));
    }

    #[test]
    fn hosts_match_fuzzily_by_name_and_any_part_of_the_peer_id() {
        let host = |id: &str, name: &str| ProfileItem {
            id: id.into(),
            name: name.into(),
            description: "No active sessions".into(),
            icon: None,
            disabled: false,
        };
        let hosts = || {
            vec![
                host("local", "Local"),
                host("12D3KooWThorAAAA9f3e01bc", "thor"),
                host("12D3KooWFlkrBBBB77aa42de", "flkr"),
                host("12D3KooWPhoneCCCC5c5c0011", "Nothing phone (1)"),
            ]
        };
        let names =
            |q: &str| -> Vec<String> { search(hosts(), q).into_iter().map(|h| h.name).collect() };
        // Name, fuzzily: letters in order, gaps allowed.
        assert_eq!(names("thr"), ["thor"]);
        assert_eq!(names("nth phn"), ["Nothing phone (1)"]);
        // Any part of the peer id: the tail shown in the row, or the middle.
        assert_eq!(names("77aa42de"), ["flkr"]);
        assert_eq!(names("9f3e"), ["thor"]);
        assert_eq!(names("cccc5c"), ["Nothing phone (1)"]);
    }
    use crate::store::types::provider::{DEFAULT_PROFILE, Profile};

    fn profile(id: &str, name: &str, description: &str) -> Profile {
        Profile {
            id: id.into(),
            name: name.into(),
            description: description.into(),
        }
    }

    fn names(query: &str) -> Vec<String> {
        let items = profile_items(&[
            profile("cdr", "Coder Delegate", "Writes code"),
            profile("def-qmcp", "def-qmcp", "QueryMT MCP tools"),
            profile("speech", "Default (Speech)", "Voice conversation"),
        ]);
        search(items, query).into_iter().map(|p| p.name).collect()
    }

    #[test]
    fn search_matches_name_id_and_description() {
        assert_eq!(names("").len(), 4);
        assert_eq!(names("")[0], "Default profile");
        assert_eq!(names("cdr"), ["Coder Delegate"]);
        assert_eq!(names("voice"), ["Default (Speech)"]);
        assert_eq!(names("qmcp").first().map(String::as_str), Some("def-qmcp"));
        assert!(names("zzz").is_empty());
    }

    #[test]
    fn no_profiles_means_no_picker_items() {
        assert!(profile_items(&[]).is_empty());
        assert_eq!(
            profile_items(&[profile("a", "A", "")])[0].id,
            DEFAULT_PROFILE
        );
    }
}
