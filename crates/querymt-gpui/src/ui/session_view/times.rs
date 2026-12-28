//! When a message was written and an answer finished, in room the rows
//! already have: no time changes a row's height, so none is in its signature.

use super::*;
use crate::clock::{Clock, took};
use crate::session::{Finished, ItemTimes, Stamp, Taken};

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
    Stamp { ms, seen }: Stamp,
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
            let how = if seen { ", seen on this device" } else { "" };
            let value = (!copied).then(|| format!("{what}{how}\n{}", tip.exact(ms)));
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

/// What a time tells, the words shown for it, and the time.
type Said = (&'static str, String, Stamp);

/// [`time_label`] of a transcript row.
fn row_time(id: &str, (what, words, at): Said, rc: &RenderCtx) -> Stateful<Div> {
    let shown = (&rc.clock, rc.copied.as_deref());
    time_label(id, (what, words), at, shown, (&rc.weak, &rc.p))
}

/// The tooltip's word for the time `at` of a user message.
pub(super) fn sent(at: Stamp) -> &'static str {
    if at.seen {
        "Sent"
    } else {
        "Received by the agent"
    }
}

/// What is said of a user message: when the agent got it and, if it had to
/// wait, when the agent took it.
fn user_words(times: ItemTimes, clock: &Clock) -> [Option<Said>; 2] {
    let written = times.at.map(|at| (sent(at), clock.short(at.ms), at));
    let taken = times.taken.map(|(how, at)| {
        let (what, word) = match how {
            Taken::Read => ("Read by the agent", "read"),
            Taken::Started => ("Started by the agent", "started"),
        };
        let after = times.at.map(|at| at.ms);
        let words = format!("{word} {}", clock.short_after(after, at.ms));
        (what, words, at)
    });
    [written, taken]
}

/// The strip under a user message: its buttons and its times
/// (`14:26 · read 14:28`).
pub(super) fn beside_buttons(buttons: Div, item: &Item, rc: &RenderCtx) -> Div {
    let [written, taken] = user_words(item.times, &rc.clock);
    let written = written.map(|said| row_time(&item.key, said, rc));
    let taken = taken.map(|said| row_time(&format!("{}#taken", item.key), said, rc));
    let both = written.is_some() && taken.is_some();
    h_flex()
        .h(kit::rpx(26.))
        .pr_1()
        .gap_1()
        .child(buttons)
        .children(written)
        .when(both, |el| el.child(quiet("·", &rc.p)))
        .children(taken)
}

/// Beside the icons under an answer: when it was finished and how long it
/// took (`Mon 18:52 · 47m`).
pub(super) fn answer_times(item: &Item, finished: Finished, rc: &RenderCtx) -> Div {
    let Finished {
        what,
        at,
        took: length,
    } = finished;
    let id = format!("{}#end", item.key);
    let said = (
        what,
        rc.clock.short(at),
        Stamp {
            ms: at,
            seen: false,
        },
    );
    h_flex()
        .flex_none()
        .pl_1()
        .gap_1()
        .child(row_time(&id, said, rc))
        .when_some(length, |el, ms| {
            el.child(
                quiet(format!("· {}", took(ms)), &rc.p)
                    .id(SharedString::from(format!("took:{}", item.key)))
                    .tooltip(|window, cx| kit::wrap_tip("How long the run took").build(window, cx)),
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
            .child(row_time(
                &item.key,
                ("Written", rc.clock.short(at.ms), at),
                rc,
            ))
    })
}

#[cfg(test)]
mod tests;
