//! When a message was written and an answer finished, in room the rows
//! already have: no time changes a row's height, so none is in its signature.

use super::*;
use crate::clock::{Clock, took};
use crate::session::{Finished, ItemTimes, Taken};

/// Key of the copied flash of a time: apart from every row's own key, whose
/// copy button must not flash with it.
fn copied_key(id: &str) -> String {
    format!("time:{id}")
}

/// Text as quiet as a time, on one line of its own size: never taller than
/// the buttons beside it.
fn quiet(words: impl Into<SharedString>, p: &Palette) -> Div {
    div()
        .flex_none()
        .text_size(rems(0.75))
        .line_height(relative(1.))
        .whitespace_nowrap()
        .text_color(p.dim)
        .child(words.into())
}

/// A time: quiet, its exact date in the tooltip, copied by a click. It is no
/// text of the transcript, so neither a selection nor a copy contains it.
pub(super) fn time_label(
    id: &str,
    (what, words): (&'static str, String),
    ms: i64,
    (clock, copied): (&Clock, Option<&str>),
    (weak, p): (&WeakEntity<SessionPane>, &Palette),
) -> Stateful<Div> {
    let key = copied_key(id);
    let copied = copied == Some(key.as_str());
    let (tip, click) = (clock.clone(), clock.clone());
    let (weak, dim, hover) = (weak.clone(), p.dim, p.muted);
    let selector = key.clone();
    quiet(words, p)
        .id(SharedString::from(key.clone()))
        .debug_selector(move || selector)
        .relative()
        .cursor_pointer()
        .hover(move |s| s.text_color(hover))
        // The badge is wider than most times and some stand at the edge of
        // the column: it spreads to both sides.
        .when(copied, |el| {
            let badge = copied_badge(p).relative().flex_none();
            el.child(h_flex().absolute().inset_0().justify_center().child(badge))
        })
        .tooltip(move |window, cx| {
            let value = (!copied).then(|| format!("{what} {}", tip.exact(ms)));
            copy_tooltip(value, "Click to copy", dim, None).build(window, cx)
        })
        .on_mouse_down(MouseButton::Left, kit::claim_press)
        .on_click(move |_, _, cx| {
            cx.stop_propagation();
            cx.write_to_clipboard(ClipboardItem::new_string(click.plain(ms)));
            let key = key.clone();
            let _ = weak.update(cx, |this, cx| this.flash_copied(key, cx));
        })
}

/// [`time_label`] of a transcript row.
fn row_time(id: &str, what: &'static str, words: String, ms: i64, rc: &RenderCtx) -> Stateful<Div> {
    let shown = (&rc.clock, rc.copied.as_deref());
    time_label(id, (what, words), ms, shown, (&rc.weak, &rc.p))
}

/// What is said of a user message: when it was written and, if it had to
/// wait, when the agent took it. Each as its tooltip's word, the words shown
/// and the time.
fn user_words(times: ItemTimes, clock: &Clock) -> [Option<(&'static str, String, i64)>; 2] {
    let written = times.at.map(|ms| ("Sent", clock.short(ms), ms));
    let taken = times.taken.map(|taken| {
        let (what, word, ms) = match taken {
            Taken::Read(ms) => ("Read by the agent", "read", ms),
            Taken::Started(ms) => ("Started by the agent", "started", ms),
        };
        let words = format!("{word} {}", clock.short_after(times.at, ms));
        (what, words, ms)
    });
    [written, taken]
}

/// The times under a user message (`14:26 · read 14:28`).
pub(super) fn user_times(item: &Item, rc: &RenderCtx) -> Vec<AnyElement> {
    let [written, taken] = user_words(item.times, &rc.clock);
    let written = written.map(|(what, words, ms)| row_time(&item.key, what, words, ms, rc));
    let taken = taken
        .map(|(what, words, ms)| row_time(&format!("{}#taken", item.key), what, words, ms, rc));
    let both = written.is_some() && taken.is_some();
    written
        .into_iter()
        .map(IntoElement::into_any_element)
        .chain(both.then(|| quiet("·", &rc.p).into_any_element()))
        .chain(taken.map(IntoElement::into_any_element))
        .collect()
}

/// Beside the icons under an answer: when it was finished and how long it
/// took (`Mon 18:52 · 47m`).
pub(super) fn answer_times(item: &Item, finished: Finished, rc: &RenderCtx) -> Div {
    let Finished { at, took: length } = finished;
    let id = format!("{}#end", item.key);
    h_flex()
        .flex_none()
        .pl_1()
        .gap_1()
        .child(row_time(&id, "Finished", rc.clock.short(at), at, rc))
        .when_some(length, |el, ms| {
            el.child(
                quiet(format!("· {}", took(ms)), &rc.p)
                    .id(SharedString::from(format!("took:{}", item.key)))
                    .tooltip(|window, cx| {
                        kit::wrap_tip("How long the answer took").build(window, cx)
                    }),
            )
        })
}

/// The time of a text without a visible one (in the middle of a run): over
/// the end of its first line while the pointer is on the text, so nothing
/// moves. `None` while the text still grows.
pub(super) fn hover_time(ix: usize, item: &Item, rc: &RenderCtx) -> Option<Div> {
    let at = item.times.at?;
    let growing = rc.running && ix == rc.last_ix;
    let copied = rc.copied.as_deref() == Some(copied_key(&item.key).as_str());
    (!growing).then(|| {
        div()
            .absolute()
            .top_0()
            .right_0()
            .px_1p5()
            .py_1()
            .rounded(kit::rpx(6.))
            .bg(kit::overlay_fill(&rc.p))
            .invisible()
            .group_hover(turn_group(ix), |s| s.visible())
            .when(copied, |el| el.visible())
            .child(row_time(&item.key, "Written", rc.clock.short(at), at, rc))
    })
}

#[cfg(test)]
mod tests;
