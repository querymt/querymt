//! The options of a recipe: the recipe as written ("Default") and its variants. A row shows
//! the one it stands for on a small button, which opens a menu with all of them and what each
//! changes. The keyboard stays in the search field: the field passes the menu's keys on.

use super::recipes::{pickable_entry, shown_recipe_entries};
use super::*;
use crate::store::recipes::{RecipeInfo, RowState};

/// Popover key of the menu (see [`kit::Dismissed`]).
const MENU: &str = "recipe-options";

/// The open menu.
pub(super) struct OptionMenu {
    /// The entry its row stands for, by selection key.
    pub(super) key: String,
    /// The option the highlight is on.
    at: usize,
}

/// One row of the menu.
struct OptionRow<'a> {
    ix: usize,
    /// The option, by selection key.
    key: &'a str,
    info: &'a RecipeInfo,
    /// The row of the list stands for it.
    current: bool,
    highlighted: bool,
}

/// The name of an option.
fn option_name(info: &RecipeInfo) -> &str {
    info.variant
        .as_ref()
        .map_or("Default", |(_, name)| name.as_str())
}

impl ModelPicker {
    /// The recipe of the entry `key` and its variants, in the menu's order.
    fn options_of(&self, key: &str, cx: &App) -> Vec<(String, RecipeInfo)> {
        let (Some(agent), Some((model, _))) = (self.agent(cx), self.recipe_of_key(key, cx)) else {
            return Vec::new();
        };
        let models = self.store.read(cx).models(&agent);
        shown_recipe_entries(models, std::iter::once(&model))
            .remove(key)
            .unwrap_or_default()
    }

    /// The row has something to choose: more than one option, and one of them can be used.
    pub(super) fn has_options(entries: &[(String, RecipeInfo)]) -> bool {
        entries.len() > 1 && entries.iter().any(|(_, info)| pickable_entry(info))
    }

    /// The options of the open menu, with the one the highlight is on.
    fn open_options(&self, cx: &App) -> Option<(Vec<(String, RecipeInfo)>, usize)> {
        let menu = self.recipe_ui.options.as_ref()?;
        let entries = self.options_of(&menu.key, cx);
        let at = menu.at.min(entries.len().checked_sub(1)?);
        Some((entries, at))
    }

    pub(super) fn options_shown(&self) -> bool {
        self.recipe_ui.options.is_some()
    }

    /// Open the menu of the row that stands for the entry `key`, with the highlight on it.
    fn open_options_of(&mut self, key: String, cx: &mut Context<Self>) -> bool {
        let entries = self.options_of(&key, cx);
        if !Self::has_options(&entries) {
            return false;
        }
        if let (Some(agent), Some((model, _))) = (self.agent(cx), self.recipe_of_key(&key, cx)) {
            self.store
                .update(cx, |s, cx| s.load_recipe_settings(&agent, &model, cx));
        }
        let at = entries.iter().position(|(entry, _)| *entry == key);
        *self.cursor.get_mut() = Some(key.clone());
        self.recipe_ui.options = Some(OptionMenu {
            key,
            at: at.unwrap_or(0),
        });
        cx.notify();
        true
    }

    /// Right at the end of the search text: the menu of the highlighted recipe.
    pub(super) fn open_highlighted_options(&mut self, cx: &mut Context<Self>) -> bool {
        if self.trust_shown() || self.details_shown() || self.preview_shown() {
            return false;
        }
        self.highlighted_recipe(cx)
            .is_some_and(|(key, _)| self.open_options_of(key, cx))
    }

    /// Escape, Left, or a click elsewhere: true when a menu was open.
    pub(crate) fn close_options(&mut self, cx: &mut Context<Self>) -> bool {
        let was = self.recipe_ui.options.take().is_some();
        if was {
            cx.notify();
        }
        was
    }

    /// Up and Down in the menu, around its ends.
    pub(super) fn move_option(&mut self, down: bool, cx: &mut Context<Self>) {
        let Some((entries, at)) = self.open_options(cx) else {
            return;
        };
        let len = entries.len();
        let to = if down { at + 1 } else { at + len - 1 } % len;
        if let Some(menu) = self.recipe_ui.options.as_mut() {
            menu.at = to;
        }
        // Under the menu's title.
        self.recipe_ui.options_scroll.scroll_to_item(to + 1);
        cx.notify();
    }

    /// Enter in the menu.
    pub(super) fn choose_highlighted_option(&mut self, cx: &mut Context<Self>) {
        if let Some((mut entries, at)) = self.open_options(cx) {
            let (key, info) = entries.swap_remove(at);
            self.choose_option(key, info, cx);
        }
    }

    /// Take the option `key`. On the disk it is used at once: another option of the model in
    /// use leaves the picker open. Otherwise only the row changes: a download starts with its
    /// button or Enter, never here.
    fn choose_option(&mut self, key: String, info: RecipeInfo, cx: &mut Context<Self>) {
        let Some(agent) = self.agent(cx) else { return };
        if !pickable_entry(&info) {
            return;
        }
        self.recipe_ui.options = None;
        let ready = self.store.read(cx).recipe_row_state(&agent, &info) == RowState::Ready;
        let entries = self.options_of(&key, cx);
        let in_use = self
            .selected_key(&agent, cx)
            .is_some_and(|used| entries.iter().any(|(entry, _)| *entry == used));
        // A provider build that is not trusted is asked about first, as on the row.
        if ready && (!in_use || info.untrusted_pin().is_some()) {
            self.activate_recipe(key, info, cx);
            return;
        }
        self.mark_option(key.clone(), &entries, &info, cx);
        if ready {
            self.use_model(key, true, cx);
        }
    }

    /// The row of its recipe stands for the entry `key` from now on, and that is what a
    /// download of the recipe that already runs for this target chooses when it ends (the
    /// options of a recipe share its files).
    fn mark_option(
        &mut self,
        key: String,
        entries: &[(String, RecipeInfo)],
        info: &RecipeInfo,
        cx: &mut Context<Self>,
    ) {
        let marked = &mut self.recipe_ui.marked;
        marked.retain(|m| !entries.iter().any(|(entry, _)| entry == m));
        marked.push(key.clone());
        *self.cursor.get_mut() = Some(key.clone());
        if let Some(agent) = self.agent(cx)
            && let Some(target) = self.pick_target(cx)
        {
            self.store.update(cx, |s, _| {
                s.change_pending_pick(&agent, &info.id, &target, key)
            });
        }
        cx.notify();
    }

    /// What Enter does in the open menu, in words, and whether it does anything.
    pub(super) fn option_action(&self, cx: &App) -> Option<String> {
        let (entries, at) = self.open_options(cx)?;
        let (_, info) = &entries[at];
        let agent = self.agent(cx)?;
        let name = option_name(info);
        Some(if !pickable_entry(info) {
            self.recipe_action(info, None, cx)
        } else if self.store.read(cx).recipe_row_state(&agent, info) == RowState::Ready {
            format!("Enter: Use with “{name}”")
        } else {
            format!("Enter: Choose “{name}”")
        })
    }

    /// The button of the row that stands for the entry `key`, with its menu when it is open.
    pub(super) fn option_button(
        &self,
        key: &str,
        entries: &[(String, RecipeInfo)],
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Option<Div> {
        if !Self::has_options(entries) {
            return None;
        }
        let (_, info) = entries.iter().find(|(entry, _)| entry == key)?;
        let name = option_name(info).to_string();
        let open = self
            .recipe_ui
            .options
            .as_ref()
            .is_some_and(|menu| entries.iter().any(|(entry, _)| *entry == menu.key));
        let (fill, tip, clicked) = (p.card_hover, format!("Option: {name}"), key.to_string());
        let button = h_flex()
            .id(kit::keyed("recipe-options", key.to_string()))
            .role(Role::Button)
            .aria_label(format!("Options of {}", info.title))
            .flex_none()
            .h(kit::rpx(20.))
            .max_w(kit::rpx(210.))
            .pl_1p5()
            .pr_1()
            .gap_1()
            .rounded(kit::rpx(6.))
            .border_1()
            .border_color(p.border_strong)
            .text_xs()
            .text_color(p.text)
            .cursor_pointer()
            .when(open || info.variant.is_some(), |el| el.bg(p.chip))
            .hover(move |s| s.bg(fill))
            .child(div().min_w_0().truncate().child(name))
            .child(kit::icon(IconName::ChevronDown, 11., p.dim))
            .when(!open, |el| {
                el.tooltip(move |window, cx| {
                    kit::tip_with_stroke(tip.clone(), "right").build(window, cx)
                })
            })
            .on_click(cx.listener(move |this, ev: &ClickEvent, _, cx| {
                cx.stop_propagation();
                if !this.recipe_ui.dismissed.closed_by(MENU, ev) {
                    this.open_options_of(clicked.clone(), cx);
                }
            }))
            .test_support();
        let menu = open.then(|| {
            div().absolute().top_full().left_0().child(
                deferred(
                    anchored()
                        .snap_to_window_with_margin(kit::ui_px(cx, 8.))
                        .child(self.option_menu(key, entries, p, cx)),
                )
                .with_priority(1),
            )
        });
        Some(div().relative().flex_none().child(button).children(menu))
    }

    fn option_menu(
        &self,
        current: &str,
        entries: &[(String, RecipeInfo)],
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let at = self.recipe_ui.options.as_ref().map_or(0, |menu| menu.at);
        let title = entries.first().map(|(_, info)| info.title.clone());
        let rows: Vec<AnyElement> = entries
            .iter()
            .enumerate()
            .map(|(ix, (key, info))| {
                let row = OptionRow {
                    ix,
                    key,
                    info,
                    current: key == current,
                    highlighted: ix == at,
                };
                self.option_row(row, p, cx)
            })
            .collect();
        v_flex()
            .id("recipe-option-menu")
            .debug_selector(|| "recipe-option-menu".into())
            .role(Role::Menu)
            .mt_1()
            .w(kit::rpx(360.))
            // Fits the smallest window at the largest text size; longer menus scroll.
            .max_h(kit::rpx(304.))
            .overflow_y_scroll()
            .track_scroll(&self.recipe_ui.options_scroll)
            .p_1()
            .rounded(kit::rpx(10.))
            .bg(p.surface)
            .border_1()
            .border_color(p.border_strong)
            .when(p.overlay_shadow(), |el| el.shadow_lg())
            .occlude()
            .on_mouse_down_out(cx.listener(|this, ev: &MouseDownEvent, _, cx| {
                if this.close_options(cx) {
                    this.recipe_ui.dismissed.record(MENU, ev);
                }
            }))
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                div()
                    .px_2()
                    .pt_1()
                    .pb_1()
                    .text_xs()
                    .font_semibold()
                    .text_color(p.dim)
                    .truncate()
                    .children(title),
            )
            .children(rows)
    }

    fn option_row(&self, row: OptionRow, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let OptionRow {
            ix,
            key,
            info,
            current,
            highlighted,
        } = row;
        let supported = pickable_entry(info);
        let store = self.store.read(cx);
        let settings = self
            .agent(cx)
            .and_then(|agent| store.option_settings(&agent, info));
        let (line, color) = if !supported {
            (Some(self.recipe_action(info, None, cx)), p.danger)
        } else if info.variant.is_none() {
            (
                Some("The recipe as its author wrote it.".to_string()),
                p.dim,
            )
        } else if info.is_peer() {
            let node = self.recipe_node_name(key, cx);
            let node = node.as_deref().unwrap_or("The other machine");
            (
                Some(format!("{node} does not say what this changes.")),
                p.dim,
            )
        } else {
            (settings.as_ref().and_then(|s| s.sentence()), p.dim)
        };
        let tip = settings.map(|s| s.text()).filter(|text| !text.is_empty());
        let (key, clicked) = (key.to_string(), info.clone());
        h_flex()
            .id(kit::keyed("recipe-option", key.clone()))
            .role(Role::MenuItem)
            .aria_label(option_name(info).to_string())
            .aria_selected(current)
            .items_start()
            .gap_1p5()
            .px_2()
            .py_1()
            .rounded(kit::rpx(7.))
            .when(highlighted, |el| el.bg(p.card_hover))
            .when(supported, |el| el.cursor_pointer())
            .child(
                h_flex()
                    .flex_none()
                    .w(kit::rpx(14.))
                    .h(kit::rpx(20.))
                    .when(current, |el| {
                        el.child(kit::icon(IconName::Check, 13., p.accent))
                    }),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_sm()
                            .font_medium()
                            .when(!supported, |el| el.text_color(p.dim))
                            .child(option_name(info).to_string()),
                    )
                    .children(line.map(|line| div().text_xs().text_color(color).child(line))),
            )
            .when_some(tip, |el, tip| {
                el.tooltip(move |window, cx| kit::wrap_tip(tip.clone()).build(window, cx))
            })
            .on_mouse_move(cx.listener(move |this, _, _, cx| {
                if let Some(menu) = this.recipe_ui.options.as_mut()
                    && menu.at != ix
                {
                    menu.at = ix;
                    cx.notify();
                }
            }))
            .on_click(cx.listener(move |this, _, _, cx| {
                cx.stop_propagation();
                this.choose_option(key.clone(), clicked.clone(), cx);
            }))
            .test_support()
            .into_any_element()
    }
}
