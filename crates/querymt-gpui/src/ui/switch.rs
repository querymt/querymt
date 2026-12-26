//! The on/off switch. The kit's own is drawn in fixed pixels at every
//! interface size; this one has its look and behaviour, from the same base
//! parts, in the interface's unit ([`rpx`]).

use super::kit::{rem_scale, rpx, ui_px};
use gpui_kit::base::{Switch as BaseSwitch, SwitchThumb, SwitchTrack, spring};
use gpui_kit::component::{ActiveTheme as _, StyledExt as _, ThemeStyled as _};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    App, Background, ElementId, FocusHandle, IntoElement, ParentElement as _, RenderOnce,
    SharedString, Styled as _, Window, div, px,
};

type OnClick = Box<dyn Fn(&bool, &mut Window, &mut App)>;

#[derive(IntoElement)]
pub struct Switch {
    id: ElementId,
    checked: bool,
    disabled: bool,
    small: bool,
    label: Option<SharedString>,
    on_click: Option<OnClick>,
}

impl Switch {
    pub fn new(id: impl Into<ElementId>) -> Self {
        Self {
            id: id.into(),
            checked: false,
            disabled: false,
            small: false,
            label: None,
            on_click: None,
        }
    }

    pub fn checked(mut self, checked: bool) -> Self {
        self.checked = checked;
        self
    }

    pub fn disabled(mut self, disabled: bool) -> Self {
        self.disabled = disabled;
        self
    }

    pub fn small(mut self) -> Self {
        self.small = true;
        self
    }

    /// Words after the switch, which toggle it too and name it.
    pub fn label(mut self, label: impl Into<SharedString>) -> Self {
        self.label = Some(label.into());
        self
    }

    pub fn on_click(mut self, f: impl Fn(&bool, &mut Window, &mut App) + 'static) -> Self {
        self.on_click = Some(Box::new(f));
        self
    }
}

impl RenderOnce for Switch {
    fn render(self, window: &mut Window, cx: &mut App) -> impl IntoElement {
        let (width, height, thumb) = if self.small {
            (28., 16., 12.)
        } else {
            (36., 20., 16.)
        };
        // Left of the thumb: a 1 px border (the focus ring colours it) and
        // the rest as padding.
        const INSET: f32 = 2.;
        let focus: FocusHandle = window
            .use_keyed_state(self.id.clone(), cx, |_, cx| cx.focus_handle())
            .read(cx)
            .clone();
        let focus_visible = focus.is_focused(window) && window.last_input_was_keyboard();
        // In design pixels, so that a change of the interface size does not
        // move the thumb.
        let travel = if self.checked {
            width - thumb - INSET * 2.
        } else {
            0.
        };
        let theme = cx.theme();
        let motion = theme.motion_tokens().spring_move;
        let (on, off): (Background, Background) =
            (theme.tokens.primary.into(), theme.tokens.switch.into());
        let knob: Background = theme.tokens.switch_thumb.into();
        let (clear, checked, disabled) = (theme.transparent, self.checked, self.disabled);
        let faded = if checked { on } else { off }.opacity(0.5);
        let at = spring(
            (self.id.clone(), "thumb"),
            px(travel),
            motion.with_travel(!disabled),
            window,
            cx,
        ) * rem_scale(cx);
        let padding = (ui_px(cx, INSET) - px(1.)).max(px(0.));
        BaseSwitch::new(self.id.clone())
            .checked(checked)
            .disabled(disabled)
            .styles(|styles| styles.disabled(|style| style.cursor_not_allowed()))
            .cursor_pointer()
            .when_some(self.label.clone(), |el, label| {
                el.accessibility_label(label)
            })
            .when_some(self.on_click, |el, on_click| {
                el.on_change(move |next, _, window, cx| on_click(&next, window, cx))
            })
            .track_focus(&focus)
            .h_flex()
            .gap_2()
            .items_start()
            .child(
                SwitchTrack::new((self.id, "track"))
                    .checked(checked)
                    .disabled(disabled)
                    .w(rpx(width))
                    .h(rpx(height))
                    .flex_shrink_0()
                    .rounded_full()
                    .h_flex()
                    .border_1()
                    .border_color(clear)
                    .p(padding)
                    .when(!checked, |el| el.bg(off))
                    .styles(|styles| {
                        styles
                            .checked(|style| style.bg(on))
                            .disabled(|style| style.bg(faded))
                    })
                    .when(focus_visible, |el| el.focus_ring_style(window, cx))
                    .child(
                        SwitchThumb::new(checked)
                            .rounded_full()
                            .size(rpx(thumb))
                            .left(at)
                            .bg(knob),
                    ),
            )
            .when_some(self.label, |el, label| {
                el.child(
                    div()
                        .min_w_0()
                        .line_height(rpx(height))
                        .text_sm()
                        .child(label),
                )
            })
    }
}
