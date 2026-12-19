//! The transcript's right-click menu: Copy (with a selection), Quote and
//! Quote with comment (with a selection that ends in an agent reply) and
//! Select all on text, and Open link / Copy link on a link.
//!
//! It opens on the right button's release: a link only reports itself then
//! (to [`TextView::on_link_click`]), and the menu needs to know whether it
//! was pressed on one. At most one is open in the app; the view it belongs
//! to draws it (see [`menu_for`]).

use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, TextSelection};
use gpui_kit::component::Icon;
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::text::TextViewState;
use gpui_kit::*;

use super::session_pane::SessionPane;

struct OpenMenu {
    /// The text view it belongs to, by its id in `window`.
    view: SharedString,
    window: AnyWindowHandle,
    at: Point<Pixels>,
    menu: Entity<PopupMenu>,
    _dismiss: Subscription,
}

#[derive(Default)]
struct TextMenus {
    open: Option<OpenMenu>,
}

impl Global for TextMenus {}

pub(super) enum MenuLink {
    Url(SharedString),
    Session {
        id: SharedString,
        open: Box<dyn Fn(&mut App)>,
    },
}

/// Open the menu of text view `view` (whose state is `state`) at `at`; `link`
/// is the link it was opened on, `quote` the pane that quotes the selection
/// when it ends in this view and the view is an agent reply.
pub(crate) fn open(
    view: SharedString,
    state: Entity<TextViewState>,
    at: Point<Pixels>,
    (link, quote): (Option<MenuLink>, Option<WeakEntity<SessionPane>>),
    window: &mut Window,
    cx: &mut App,
) {
    // Pressing the menu clears the window's selection: copy what was
    // selected when it opened, exactly as Ctrl+C would.
    let selected = TextSelection::selected_text(window, cx);
    // Escape gives the focus back to where it was.
    let previous = window.focused(cx);
    // The open menu does not keep its document alive.
    let state = state.downgrade();
    let menu = PopupMenu::build(window, cx, move |mut menu, _, _| {
        // Restores the focus on dismiss; the items run their own handlers,
        // so no action is dispatched to it.
        if let Some(previous) = previous {
            menu = menu.action_context(previous);
        }
        if let Some(link) = link {
            let (item, copy_label, copy) = match link {
                MenuLink::Url(url) => {
                    let copy = url.clone();
                    (
                        PopupMenuItem::new("Open link")
                            .icon(Icon::new(IconName::ExternalLink))
                            .on_click(move |_, _, cx| cx.open_url(&url)),
                        "Copy link",
                        copy,
                    )
                }
                MenuLink::Session { id, open } => (
                    PopupMenuItem::new("Open session")
                        .icon(Icon::new(IconName::ArrowUpRight))
                        .on_click(move |_, _, cx| open(cx)),
                    "Copy session ID",
                    id,
                ),
            };
            menu = menu
                .item(item)
                .item(
                    PopupMenuItem::new(copy_label)
                        .icon(Icon::new(IconName::Link))
                        .on_click(move |_, _, cx| {
                            cx.write_to_clipboard(ClipboardItem::new_string(copy.to_string()))
                        }),
                )
                .separator();
        }
        if !selected.trim().is_empty() {
            let copy = selected.clone();
            menu = menu.item(
                PopupMenuItem::new("Copy")
                    .icon(Icon::new(IconName::Copy))
                    .on_click(move |_, _, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()))
                    }),
            );
            if let Some(pane) = &quote {
                // "Quote" as Alt+click on the pill, "Quote with comment"
                // as a plain click.
                let item = |label: &'static str, comment: bool| {
                    let (pane, text) = (pane.clone(), selected.clone());
                    PopupMenuItem::new(label)
                        .icon(Icon::new(IconName::Quote))
                        .on_click(move |_, window, cx| {
                            let _ =
                                pane.update(cx, |pane, cx| pane.quote(&text, comment, window, cx));
                            TextSelection::clear(window, cx);
                        })
                };
                menu = menu
                    .item(item("Quote", false))
                    .item(item("Quote with comment", true));
            }
        }
        menu.item(
            PopupMenuItem::new("Select all")
                .icon(Icon::new(IconName::TextCursor))
                .on_click(move |_, window, cx| {
                    TextSelection::clear(window, cx);
                    let _ = state.update(cx, |state, cx| state.select_all(cx));
                }),
        )
    });
    menu.focus_handle(cx).focus(window, cx);
    let dismiss = window.subscribe(&menu, cx, |menu, _: &DismissEvent, window, cx| {
        let menus = cx.default_global::<TextMenus>();
        // Not a newer menu that replaced it.
        if menus.open.as_ref().is_some_and(|open| open.menu == menu) {
            menus.open = None;
        }
        window.refresh();
    });
    cx.default_global::<TextMenus>().open = Some(OpenMenu {
        view,
        window: window.window_handle(),
        at,
        menu,
        _dismiss: dismiss,
    });
    window.refresh();
}

/// The menu text view `view` has open in `window`, to draw over it.
pub(crate) fn menu_for(view: &str, window: &Window, cx: &App) -> Option<AnyElement> {
    let open = cx.try_global::<TextMenus>()?.open.as_ref()?;
    if open.view != view || open.window != window.window_handle() {
        return None;
    }
    Some(
        deferred(
            anchored()
                .position(open.at)
                .snap_to_window_with_margin(px(8.))
                .child(
                    // A press on it keeps the selection it acts on shown.
                    div()
                        .debug_selector(|| "text-menu".into())
                        .child(open.menu.clone())
                        .keep_text_selection("text-menu-keep"),
                ),
        )
        .with_priority(1)
        .into_any_element(),
    )
}

/// What a click on a link does: the right button opens the menu, the left
/// and middle ones (and a tap or a key) open the link, as the view does
/// without a handler. `state` is weak: the view's state stores this
/// handler, and a document already dropped has no menu to open.
pub(crate) fn link_click(
    view: &SharedString,
    state: &WeakEntity<TextViewState>,
    url: &SharedString,
    event: &ClickEvent,
    window: &mut Window,
    cx: &mut App,
) {
    match event {
        ClickEvent::Mouse(click) if click.up.button == MouseButton::Right => {
            if let Some(state) = state.upgrade() {
                open(
                    view.clone(),
                    state,
                    click.up.position,
                    (Some(MenuLink::Url(url.clone())), None),
                    window,
                    cx,
                );
            }
        }
        ClickEvent::Mouse(click)
            if !matches!(click.up.button, MouseButton::Left | MouseButton::Middle) => {}
        ClickEvent::Touch(touch) if touch.long_press => {}
        _ => cx.open_url(url),
    }
}
