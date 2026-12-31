//! Shared title editor for the sidebar, Sessions list and session header.

use gpui_kit::assets::IconName;
use gpui_kit::component::dialog::{DialogEntrance, DialogFooter};
use gpui_kit::component::input::{InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit;
use crate::session::open::SessionKey;
use crate::store::AgentsStore;
use crate::theme::palette;

const EDIT_TITLE: &str = "Edit title";
const REGENERATE_TITLE: &str = "Regenerate title";

#[derive(Clone)]
pub(super) struct TitleMenuRow {
    store: Entity<AgentsStore>,
    key: SessionKey,
}

impl TitleMenuRow {
    pub(super) fn new(
        store: &Entity<AgentsStore>,
        key: SessionKey,
        local: bool,
        cx: &App,
    ) -> Option<Self> {
        (local && store.read(cx).offers_title_edit(&key, cx)).then(|| Self {
            store: store.clone(),
            key,
        })
    }

    pub(super) fn panel<T: 'static>(
        self,
        dismiss: fn(&mut T),
        cx: &mut Context<T>,
    ) -> Stateful<Div> {
        let app = cx.entity().downgrade();
        let close = move |cx: &mut App| {
            let _ = app.update(cx, |app, cx| {
                dismiss(app);
                cx.notify();
            });
        };
        let busy = self.store.read(cx).title_pending(&self.key);
        kit::menu_item("edit-title", IconName::Pencil, EDIT_TITLE, palette(cx))
            .debug_selector(|| "edit-title".into())
            .when(busy, |row| row.opacity(0.5).cursor_default())
            .child(self.regenerate_button(close.clone(), cx))
            .when(!busy, |row| {
                row.on_click(move |_, window, cx| {
                    close(cx);
                    self.edit(window, cx);
                })
            })
    }

    pub(super) fn popup(self, cx: &mut Context<PopupMenu>) -> PopupMenuItem {
        let menu = cx.entity().downgrade();
        let row = self.clone();
        PopupMenuItem::element(move |_, cx| {
            let menu = menu.clone();
            let close = move |cx: &mut App| {
                let _ = menu.update(cx, |_, cx| cx.emit(DismissEvent));
            };
            h_flex()
                .flex_1()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "edit-title".into())
                        .child(EDIT_TITLE),
                )
                .child(row.regenerate_button(close, cx))
        })
        .icon(Icon::new(IconName::Pencil))
        .accessibility_label(EDIT_TITLE)
        .on_click(move |_, window, cx| {
            let row = self.clone();
            window.defer(cx, move |window, cx| row.edit(window, cx));
        })
    }

    /// The trailing button of the row: closes the menu and acts at once.
    fn regenerate_button(&self, close: impl Fn(&mut App) + 'static, cx: &App) -> Stateful<Div> {
        let store = self.store.read(cx);
        let offered = store.offers_title_regeneration(&self.key, cx);
        let busy = store.title_pending(&self.key);
        let tooltip = if !offered {
            "No title model is set up for this agent"
        } else if busy {
            "A title change is pending"
        } else {
            REGENERATE_TITLE
        };
        let row = self.clone();
        div()
            .id("regenerate-title-slot")
            .ml_auto()
            .flex_none()
            .debug_selector(|| "regenerate-title".into())
            // A click on the disabled button must not open the editor.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                kit::row_icon_button(
                    "regenerate-title",
                    IconName::RefreshCw,
                    tooltip,
                    palette(cx),
                    cx,
                )
                .size(kit::rpx(22.))
                .accessibility_label(REGENERATE_TITLE)
                .disabled(busy || !offered)
                .on_click(move |_, window, cx| {
                    cx.stop_propagation();
                    close(cx);
                    row.regenerate(window, cx);
                }),
            )
    }

    fn regenerate(&self, window: &mut Window, cx: &mut App) {
        let request = self
            .store
            .update(cx, |store, cx| store.regenerate_title(self.key.clone(), cx));
        window
            .spawn(cx, async move |cx| {
                let (kind, title, text) = match request.await {
                    Ok(None) => return,
                    Ok(Some(generated)) => (
                        NotificationType::Info,
                        "Your title was kept",
                        format!("Reset it in Edit title to show the new one: {generated}"),
                    ),
                    Err(error) => (
                        NotificationType::Error,
                        "Could not regenerate the title",
                        error,
                    ),
                };
                let _ =
                    cx.update(|window, cx| {
                        let selector = format!("title-notice:{text}");
                        let notice = Notification::new().with_type(kind).title(title).content(
                            move |_, _, _| {
                                let selector = selector.clone();
                                div()
                                    .debug_selector(move || selector.clone())
                                    .text_sm()
                                    .child(text.clone())
                                    .into_any_element()
                            },
                        );
                        window.push_notification(notice, cx);
                    });
            })
            .detach();
    }

    fn edit(&self, window: &mut Window, cx: &mut App) {
        let state = self.store.read(cx);
        if !state.offers_title_edit(&self.key, cx) || state.title_pending(&self.key) {
            return;
        }
        let mut initial = state.effective_title(&self.key, cx);
        // Nobody typed a title with line breaks (`submit` refuses them), and
        // the input would join its lines without a space.
        if initial.contains(['\n', '\r']) {
            initial = crate::util::title_line(&initial);
        }
        let dialog = cx
            .new(|cx| TitleDialog::new(self.store.clone(), self.key.clone(), initial, window, cx));
        let focus_input = std::cell::Cell::new(true);
        window.open_dialog(cx, move |builder, window, cx| {
            let form = dialog.read(cx);
            if focus_input.replace(false) {
                form.input.focus_handle(cx).focus(window, cx);
            }
            kit::dialog(builder, 454., cx)
                .title(EDIT_TITLE)
                .centered()
                .entrance(DialogEntrance::None)
                .keyboard(true)
                .on_ok(|_, _, _| false)
                .overlay_closable(true)
                .close_button(true)
                .child(dialog.clone())
        });
    }
}

/// Shown beside the unchanged title while a new one is generated.
pub(super) fn pending_mark(
    store: &AgentsStore,
    agent: &str,
    session: &str,
    id: &'static str,
    color: Hsla,
) -> Option<Div> {
    store
        .title_regenerating(&SessionKey::new(agent, session))
        .then(|| {
            div()
                .flex_none()
                .debug_selector(move || id.into())
                .child(kit::spinner(id, 12., color))
        })
}

struct TitleDialog {
    store: Entity<AgentsStore>,
    key: SessionKey,
    input: Entity<InputState>,
    pending: bool,
    error: Option<String>,
    _input_sub: Subscription,
}

impl TitleDialog {
    fn new(
        store: Entity<AgentsStore>,
        key: SessionKey,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = cx.new(|cx| {
            InputState::new(window, cx)
                .placeholder("Session title")
                .default_value(initial)
        });
        let sub = cx.subscribe_in(&input, window, |this, _, event, window, cx| {
            if matches!(event, InputEvent::PressEnter { .. }) {
                this.submit(false, window, cx);
            }
        });
        Self {
            store,
            key,
            input,
            pending: false,
            error: None,
            _input_sub: sub,
        }
    }

    fn submit(&mut self, reset: bool, window: &mut Window, cx: &mut Context<Self>) {
        if self.pending {
            return;
        }
        let title = if reset {
            None
        } else {
            let input = self.input.read(cx).value();
            let title = input.trim();
            if title.is_empty()
                || title.chars().count() > 80
                || input
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                self.error = Some("Enter a single-line title of 1 to 80 characters.".into());
                cx.notify();
                return;
            }
            Some(title.to_owned())
        };
        self.pending = true;
        self.error = None;
        let key = self.key.clone();
        let request = self
            .store
            .update(cx, |store, cx| store.change_title(key, title, cx));
        cx.notify();
        cx.spawn_in(window, async move |this, cx| {
            let result = request.await;
            let _ = this.update_in(cx, |form, window, cx| match result {
                Ok(()) => window.close_dialog(cx),
                Err(err) => {
                    form.pending = false;
                    form.error = Some(err);
                    cx.notify();
                }
            });
        })
        .detach();
    }
}

impl Render for TitleDialog {
    fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let p = *palette(cx);
        let idle = !self.pending;
        v_flex()
            .gap_3()
            .child(kit::input(&self.input).disabled(!idle))
            .when_some(self.error.clone(), |el, error| {
                let selector = format!("title-error:{error}");
                el.child(
                    div()
                        .debug_selector(move || selector.clone())
                        .text_sm()
                        .text_color(p.danger)
                        .child(error),
                )
            })
            .child(
                DialogFooter::new().child(
                    h_flex()
                        .w_full()
                        .gap_2()
                        .justify_end()
                        .child(
                            kit::flat_btn("title-reset", idle, false, &p)
                                .mr_auto()
                                .debug_selector(|| "title-reset".into())
                                .child("Reset to default")
                                .on_click(
                                    cx.listener(|form, _, window, cx| {
                                        form.submit(true, window, cx)
                                    }),
                                ),
                        )
                        .child(
                            kit::flat_btn("title-cancel", true, false, &p)
                                .debug_selector(|| "title-cancel".into())
                                .child("Cancel")
                                .on_click(|_, window, cx| window.close_dialog(cx)),
                        )
                        .child(
                            kit::accent_btn("title-submit", idle, false, &p)
                                .debug_selector(|| "title-submit".into())
                                .child(if idle { "Save" } else { "Saving..." })
                                .on_click(cx.listener(|form, _, window, cx| {
                                    form.submit(false, window, cx)
                                })),
                        ),
                ),
            )
    }
}
