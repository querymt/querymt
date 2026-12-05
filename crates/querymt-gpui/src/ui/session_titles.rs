//! One title dialog for the sidebar, Sessions catalog and open-session header.

use gpui_kit::assets::IconName;
use gpui_kit::component::dialog::DialogFooter;
use gpui_kit::component::input::{Input, InputEvent, InputState};
use gpui_kit::component::{WindowExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::kit;
use crate::session::open::SessionKey;
use crate::store::{AgentsStore, titles::TitleCommand};
use crate::theme::palette;

#[derive(Clone, Copy)]
pub(super) enum TitleAction {
    Edit,
    Regenerate,
}

impl TitleAction {
    pub(super) const ALL: [Self; 2] = [Self::Edit, Self::Regenerate];

    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Edit => "Edit title",
            Self::Regenerate => "Regenerate title",
        }
    }

    pub(super) fn id(self) -> &'static str {
        match self {
            Self::Edit => "edit-title",
            Self::Regenerate => "regenerate-title",
        }
    }

    pub(super) fn icon(self) -> IconName {
        match self {
            Self::Edit => IconName::Pencil,
            Self::Regenerate => IconName::RefreshCw,
        }
    }

    pub(super) fn open(
        self,
        store: Entity<AgentsStore>,
        key: SessionKey,
        window: &mut Window,
        cx: &mut App,
    ) {
        let state = store.read(cx);
        if !state.offers_title_actions(&key, cx) || state.title_pending(&key) {
            return;
        }
        let initial = state.effective_title(&key, cx);
        let dialog = cx.new(|cx| TitleDialog::new(self, store, key, initial, window, cx));
        let focus_input = std::cell::Cell::new(true);
        window.open_dialog(cx, move |builder, window, cx| {
            let form = dialog.read(cx);
            let idle = !form.pending;
            if focus_input.replace(false)
                && let Some(input) = &form.input
            {
                input.focus_handle(cx).focus(window, cx);
            }
            builder
                .title(self.label())
                .width(px(454.))
                .centered()
                .keyboard(idle)
                .overlay_closable(idle)
                .close_button(idle)
                .child(dialog.clone())
        });
    }
}

struct TitleDialog {
    store: Entity<AgentsStore>,
    key: SessionKey,
    input: Option<Entity<InputState>>,
    pending: bool,
    error: Option<String>,
    _input_sub: Option<Subscription>,
}

impl TitleDialog {
    fn new(
        action: TitleAction,
        store: Entity<AgentsStore>,
        key: SessionKey,
        initial: String,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        let input = matches!(action, TitleAction::Edit).then(|| {
            cx.new(|cx| {
                InputState::new(window, cx)
                    .placeholder("Session title")
                    .default_value(initial)
            })
        });
        let sub = input.as_ref().map(|input| {
            cx.subscribe_in(input, window, |this, _, event, window, cx| {
                if matches!(event, InputEvent::PressEnter { .. }) {
                    this.submit(false, window, cx);
                }
            })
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
        let command = match (&self.input, reset) {
            (Some(_), true) => TitleCommand::Set(None),
            (Some(input), false) => {
                let value = input.read(cx).value();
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
            }
            (None, _) => TitleCommand::Regenerate,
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
        let edit = self.input.is_some();
        v_flex().gap_3()
            .when_some(self.input.clone(), |el, input| {
                el.child(Input::new(&input).disabled(busy))
            })
            .when(!edit, |el| {
                el.child(div().text_sm().text_color(p.muted)
                    .child("Generate a replacement for the current title. The current title stays until a replacement is ready."))
            })
            .when_some(self.error.clone(), |el, error| {
                let selector = format!("title-error:{error}");
                el.child(div().debug_selector(move || selector.clone()).text_sm().text_color(p.danger).child(error))
            })
            .child(DialogFooter::new().child(h_flex().w_full().gap_2().justify_end()
                .when(edit, |el| el.child(
                    kit::flat_btn("title-reset", !busy, false, &p).mr_auto()
                        .debug_selector(|| "title-reset".into()).child("Use automatic title")
                        .on_click(cx.listener(|form, _, window, cx| form.submit(true, window, cx)))
                ))
                .child(kit::flat_btn("title-cancel", !busy, false, &p).child("Cancel")
                    .when(!busy, |el| el.on_click(|_, window, cx| window.close_dialog(cx))))
                .child(kit::accent_btn("title-submit", !busy, false, &p)
                    .debug_selector(|| "title-submit".into()).gap_2()
                    .when(busy, |el| el.child(div().debug_selector(|| "title-pending".into())
                        .child(kit::spinner("title-pending", 12., p.muted))))
                    .child(match (edit, busy) {
                        (true, false) => "Save",
                        (true, true) => "Saving...",
                        (false, false) => "Regenerate title",
                        (false, true) => "Regenerating...",
                    })
                    .on_click(cx.listener(|form, _, window, cx| form.submit(false, window, cx))))))
    }
}
