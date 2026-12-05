//! One title menu row and editor for the sidebar, Sessions catalog and session header.

use gpui_kit::assets::IconName;
use gpui_kit::component::dialog::{DialogEntrance, DialogFooter};
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::menu::{PopupMenu, PopupMenuItem};
use gpui_kit::component::notification::{Notification, NotificationType};
use gpui_kit::component::{Disableable as _, Icon, WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit;
use crate::session::open::SessionKey;
use crate::store::{AgentsStore, titles::TitleCommand};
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
        let close = move |_: &ClickEvent, _: &mut Window, cx: &mut App| {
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
                row.on_click(move |event, window, cx| {
                    close(event, window, cx);
                    self.edit(window, cx);
                })
            })
    }

    pub(super) fn popup(self, cx: &mut Context<PopupMenu>) -> PopupMenuItem {
        let menu = cx.entity().downgrade();
        let row = self.clone();
        cx.observe(&self.store, |_, _, cx| cx.notify()).detach();
        PopupMenuItem::element(move |_, cx| {
            let menu = menu.clone();
            h_flex()
                .flex_1()
                .gap_2()
                .child(
                    div()
                        .debug_selector(|| "edit-title".into())
                        .child(EDIT_TITLE),
                )
                .child(row.regenerate_button(
                    move |_, _, cx| {
                        let _ = menu.update(cx, |_, cx| cx.emit(DismissEvent));
                    },
                    cx,
                ))
        })
        .icon(Icon::new(IconName::Pencil))
        .accessibility_label(EDIT_TITLE)
        .on_click(move |_, window, cx| {
            // Let the menu release focus before the editor takes it.
            let row = self.clone();
            window.defer(cx, move |window, cx| row.edit(window, cx));
        })
    }

    fn regenerate_button(
        &self,
        dismiss: impl Fn(&ClickEvent, &mut Window, &mut App) + 'static,
        cx: &App,
    ) -> Stateful<Div> {
        let state = self.store.read(cx);
        let supported = state.offers_title_regeneration(&self.key, cx);
        let busy = state.title_pending(&self.key);
        let tooltip = if !supported {
            "This agent can't regenerate titles"
        } else if busy {
            "A title change is already pending"
        } else {
            REGENERATE_TITLE
        };
        let row = self.clone();
        div()
            .id("regenerate-title-slot")
            .ml_auto()
            .flex_none()
            .debug_selector(|| "regenerate-title".into())
            // The disabled button must not fall through to the Edit row either.
            .on_click(|_, _, cx| cx.stop_propagation())
            .child(
                kit::row_icon_button(
                    "regenerate-title",
                    IconName::RefreshCw,
                    tooltip,
                    palette(cx),
                    cx,
                )
                .size(px(22.))
                .accessibility_label(REGENERATE_TITLE)
                .disabled(busy || !supported)
                .on_click(move |event, window, cx| {
                    cx.stop_propagation();
                    dismiss(event, window, cx);
                    row.regenerate(window, cx);
                }),
            )
    }

    fn regenerate(&self, window: &mut Window, cx: &mut App) {
        let request = self.store.update(cx, |store, cx| {
            store.change_title(self.key.clone(), TitleCommand::Regenerate, cx)
        });
        window
            .spawn(cx, async move |cx| {
                if let Err(error) = request.await {
                    let _ = cx.update(|window, cx| {
                        let selector = format!("title-regeneration-error:{error}");
                        window.push_notification(
                            Notification::new()
                                .with_type(NotificationType::Error)
                                .title("Could not regenerate title")
                                .content(move |_, _, _| {
                                    let selector = selector.clone();
                                    div()
                                        .debug_selector(move || selector.clone())
                                        .text_sm()
                                        .child(error.clone())
                                        .into_any_element()
                                }),
                            cx,
                        );
                    });
                }
            })
            .detach();
    }

    fn edit(&self, window: &mut Window, cx: &mut App) {
        let state = self.store.read(cx);
        if !state.offers_title_edit(&self.key, cx) || state.title_pending(&self.key) {
            return;
        }
        let initial = state.effective_title(&self.key, cx);
        let dialog = cx
            .new(|cx| TitleDialog::new(self.store.clone(), self.key.clone(), initial, window, cx));
        let focus_input = std::cell::Cell::new(true);
        window.open_dialog(cx, move |builder, window, cx| {
            let form = dialog.read(cx);
            let idle = !form.pending;
            if focus_input.replace(false) {
                form.input.focus_handle(cx).focus(window, cx);
            }
            builder
                .title(EDIT_TITLE)
                .width(px(454.))
                .centered()
                .entrance(DialogEntrance::None)
                .keyboard(idle)
                // PressEnter submits the edit; the dialog closes only after the commit.
                .on_ok(|_, _, _| false)
                .overlay_closable(idle)
                .close_button(idle)
                .child(dialog.clone())
        });
    }
}

pub(super) fn regeneration_spinner(id: &'static str, color: Hsla) -> impl IntoElement {
    div()
        .flex_none()
        .debug_selector(move || id.into())
        .child(kit::spinner(id, 12., color))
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
        let command = if reset {
            TitleCommand::Set(None)
        } else {
            let value = self.input.read(cx).value();
            let title = value.trim();
            if title.is_empty()
                || title.chars().count() > 80
                || title
                    .chars()
                    .any(|c| c.is_control() || matches!(c, '\u{2028}' | '\u{2029}'))
            {
                self.error = Some("Enter a single-line title of 1 to 80 characters.".into());
                cx.notify();
                return;
            }
            TitleCommand::Set(Some(title.into()))
        };
        self.pending = true;
        self.error = None;
        let key = self.key.clone();
        let request = self
            .store
            .update(cx, |s, cx| s.change_title(key, command, cx));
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
        let busy = self.pending;
        v_flex()
            .gap_3()
            .child(Input::new(&self.input).disabled(busy))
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
                            kit::flat_btn("title-reset", !busy, false, &p)
                                .mr_auto()
                                .debug_selector(|| "title-reset".into())
                                .child("Use automatic title")
                                .on_click(
                                    cx.listener(|form, _, window, cx| {
                                        form.submit(true, window, cx)
                                    }),
                                ),
                        )
                        .child(
                            kit::flat_btn("title-cancel", !busy, false, &p)
                                .child("Cancel")
                                .when(!busy, |el| {
                                    el.on_click(|_, window, cx| window.close_dialog(cx))
                                }),
                        )
                        .child(
                            kit::accent_btn("title-submit", !busy, false, &p)
                                .debug_selector(|| "title-submit".into())
                                .gap_2()
                                .when(busy, |el| {
                                    el.child(
                                        div()
                                            .debug_selector(|| "title-pending".into())
                                            .child(kit::spinner("title-pending", 12., p.muted)),
                                    )
                                })
                                .child(if busy { "Saving..." } else { "Save" })
                                .on_click(cx.listener(|form, _, window, cx| {
                                    form.submit(false, window, cx)
                                })),
                        ),
                ),
            )
    }
}
