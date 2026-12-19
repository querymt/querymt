//! The floating Quote pill under a selection in an agent reply (change
//! `add-message-quotes`, design D4). A click quotes the selection with a
//! comment, Alt+click without one.
//!
//! The reply view the left button was last released in draws it (see
//! `md::Kept::quote_end`), at the caret box of the end of its selection,
//! once the drag is over. It is drawn like the text menu: deferred,
//! anchored, and kept from clearing the selection it acts on.

use gpui_kit::assets::IconName;
use gpui_kit::base::{ElementExt as _, TextSelection};
use gpui_kit::component::h_flex;
use gpui_kit::component::text::{CaretAffinity, TextViewState};
use gpui_kit::*;

use super::kit;
use super::session_pane::SessionPane;
use crate::theme::Palette;

/// The pill for the selection of `state`, when it has one, the drag is
/// over and the end of the selection is painted.
pub(super) fn pill(
    state: &Entity<TextViewState>,
    pane: WeakEntity<SessionPane>,
    p: &Palette,
    cx: &App,
) -> Option<AnyElement> {
    let state = state.read(cx);
    if state.is_selecting() {
        return None;
    }
    let range = state
        .selected_source_range()
        .filter(|r| !r.is_empty() && !state.selected_text().trim().is_empty())?;
    let caret = state.bounds_for_source_offset(range.end, CaretAffinity::Upstream)?;
    let at = point(caret.left(), caret.bottom() + px(4.));
    let (hover, text) = (p.card_hover, p.text);
    let button = h_flex()
        .id("quote-pill")
        // Findable by a film scene (inert in a release build).
        .test_support()
        .debug_selector(|| "quote-pill".into())
        .h(px(28.))
        .px(px(10.))
        .gap(px(6.))
        .items_center()
        .rounded_full()
        .bg(p.surface)
        .border_1()
        .border_color(p.border)
        .shadow_md()
        .text_size(kit::rpx(12.5))
        .font_weight(FontWeight::MEDIUM)
        .text_color(p.text)
        .cursor_pointer()
        .hover(move |s| s.bg(hover).text_color(text))
        .tooltip(|window, cx| {
            kit::tip_with_stroke("Quote without comment", "alt").build(window, cx)
        })
        // Pressing it leaves the focus where it is (Alt+click moves nothing).
        .on_mouse_down(MouseButton::Left, |_, window, cx| {
            window.prevent_default();
            cx.stop_propagation();
        })
        .child(kit::icon(IconName::Quote, 14., p.muted))
        .child("Quote")
        .on_click(move |ev, window, cx| {
            let text = TextSelection::selected_text(window, cx);
            let comment = !ev.modifiers().alt;
            let _ = pane.update(cx, |pane, cx| pane.quote(&text, comment, window, cx));
            TextSelection::clear(window, cx);
            window.refresh();
        });
    Some(
        deferred(
            anchored()
                .position(at)
                .snap_to_window_with_margin(px(8.))
                // A press on it keeps the selection it quotes.
                .child(div().child(button).keep_text_selection("quote-pill-keep")),
        )
        .with_priority(1)
        .into_any_element(),
    )
}
