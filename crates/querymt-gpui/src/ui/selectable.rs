//! Text of a card that can be selected with a drag and copied.
//!
//! The kit's `SelectableText` makes each text element a participant of the
//! window's text selection of its own, copied in the order of a number the
//! app hands out. A tool card is made of many small texts (lines, names,
//! labels, answers) built by many helpers, so numbering them is fragile:
//! the copy follows the build order, not what the reader sees. Instead a
//! card is one participant, as the kit's markdown view is: [`block`] wraps
//! the card, and every [`Text`] laid out inside it hands its text and layout
//! to the block. The block registers them as its runs in reading order (top
//! to bottom, then left to right, as they were laid out), paints the
//! selection under them, and copies the selected parts with a line break
//! between rows. Outside a block a [`Text`] is plain styled text.

use std::cell::RefCell;
use std::ops::Range;
use std::rc::Rc;

use gpui_kit::base::{TextSelectionHandle, TextSelectionRegistration, TextSelectionRun};
use gpui_kit::*;

thread_local! {
    /// The texts laid out in the blocks being prepared, innermost last.
    static COLLECTING: RefCell<Vec<Vec<Laid>>> = const { RefCell::new(Vec::new()) };
}

/// A text laid out in a block: its run and where it was drawn.
struct Laid {
    run: TextSelectionRun,
    bounds: Bounds<Pixels>,
}

/// Text that a drag selects when it is inside a [`block`].
pub(crate) struct Text {
    text: SharedString,
    styled: StyledText,
}

/// `text`, selectable inside a [`block`].
pub(crate) fn text(text: impl Into<SharedString>) -> Text {
    styled(text, [])
}

/// `text` in the colours of `runs`, selectable inside a [`block`]. A blank
/// line is a space, so that it keeps its row.
pub(crate) fn styled(
    text: impl Into<SharedString>,
    runs: impl IntoIterator<Item = (Range<usize>, HighlightStyle)>,
) -> Text {
    let text: SharedString = text.into();
    let text = if text.is_empty() { " ".into() } else { text };
    Text {
        styled: StyledText::new(text.clone()).with_highlights(runs),
        text,
    }
}

impl Element for Text {
    type RequestLayoutState = ();
    type PrepaintState = ();

    fn id(&self) -> Option<ElementId> {
        None
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        self.styled.request_layout(id, inspector_id, window, cx)
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.styled
            .prepaint(id, inspector_id, bounds, state, window, cx);
        COLLECTING.with(|collecting| {
            if let Some(block) = collecting.borrow_mut().last_mut() {
                block.push(Laid {
                    run: TextSelectionRun::new(
                        self.text.clone(),
                        self.styled.layout().clone(),
                        bounds,
                    ),
                    bounds,
                });
            }
        });
    }

    fn paint(
        &mut self,
        id: Option<&GlobalElementId>,
        inspector_id: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        state: &mut (),
        prepaint: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) {
        self.styled
            .paint(id, inspector_id, bounds, state, prepaint, window, cx);
    }
}

/// `child`, whose [`Text`]s select and copy as one piece. `id` names the
/// block among its siblings, for the selection it keeps between frames.
pub(crate) fn block(id: impl Into<ElementId>, child: impl IntoElement) -> Block {
    Block {
        id: id.into(),
        child: child.into_any_element(),
    }
}

pub(crate) struct Block {
    id: ElementId,
    child: AnyElement,
}

/// What a block keeps between frames.
struct Kept {
    handle: TextSelectionHandle,
    /// What a copy takes: the selected parts, as painted last.
    copy: Rc<RefCell<String>>,
    /// A drag changes the selection without a frame of its own.
    _redraw: Subscription,
}

/// A block ready to paint its selection.
pub(crate) struct Prepared {
    handle: TextSelectionHandle,
    copy: Rc<RefCell<String>>,
    laid: Vec<Laid>,
}

impl Element for Block {
    type RequestLayoutState = ();
    type PrepaintState = Option<Prepared>;

    fn id(&self) -> Option<ElementId> {
        Some(self.id.clone())
    }

    fn source_location(&self) -> Option<&'static std::panic::Location<'static>> {
        None
    }

    fn request_layout(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        window: &mut Window,
        cx: &mut App,
    ) -> (LayoutId, ()) {
        (self.child.request_layout(window, cx), ())
    }

    fn prepaint(
        &mut self,
        id: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        bounds: Bounds<Pixels>,
        _: &mut (),
        window: &mut Window,
        cx: &mut App,
    ) -> Option<Prepared> {
        // Under the block's controls, so they keep their own presses.
        let hitbox = window.insert_hitbox(bounds, HitboxBehavior::Normal);
        COLLECTING.with(|collecting| collecting.borrow_mut().push(Vec::new()));
        self.child.prepaint(window, cx);
        let mut laid = COLLECTING
            .with(|collecting| collecting.borrow_mut().pop())
            .unwrap_or_default();
        if laid.is_empty() {
            return None;
        }
        // Reading order: rows from the top, a row from the left.
        laid.sort_by(|a, b| {
            (a.bounds.top(), a.bounds.left())
                .partial_cmp(&(b.bounds.top(), b.bounds.left()))
                .unwrap_or(std::cmp::Ordering::Equal)
        });
        let (handle, copy) = window.with_element_state(
            id.expect("a block has an id"),
            |kept: Option<Kept>, window| {
                let kept = kept.unwrap_or_else(|| {
                    let handle = TextSelectionHandle::new("", cx);
                    let copy = Rc::new(RefCell::new(String::new()));
                    let copied = copy.clone();
                    handle.copy_with(move |_| copied.borrow().clone(), cx);
                    let _redraw = handle.refresh_window_on_change(window, cx);
                    Kept {
                        handle,
                        copy,
                        _redraw,
                    }
                });
                ((kept.handle.clone(), kept.copy.clone()), kept)
            },
        );
        let registration = TextSelectionRegistration::new(hitbox, bounds)
            .with_document_order(reading_order(bounds))
            .with_text_bounds(laid.iter().map(|l| l.bounds).collect())
            .with_rendered_element(&handle, window, cx);
        handle.register(registration, window, cx);
        Some(Prepared { handle, copy, laid })
    }

    fn paint(
        &mut self,
        _: Option<&GlobalElementId>,
        _: Option<&InspectorElementId>,
        _: Bounds<Pixels>,
        _: &mut (),
        prepared: &mut Option<Prepared>,
        window: &mut Window,
        cx: &mut App,
    ) {
        if let Some(prepared) = prepared {
            paint_selection(prepared, window, cx);
        }
        self.child.paint(window, cx);
    }
}

/// Where a block reads among the window's selectable text: by where it is
/// drawn, so blocks copy top to bottom. (The kit numbers its markdown views
/// by paint order, which the app cannot join; a block reads after them.)
fn reading_order(bounds: Bounds<Pixels>) -> u64 {
    let y = f32::from(bounds.top()).max(-1.0e6) + 1.0e6;
    let x = f32::from(bounds.left()).clamp(0., 1.0e5);
    ((y * 4.) as u64) << 20 | (x as u64)
}

/// Paints the selection under the selected parts of the block's texts and
/// keeps them as the text a copy takes.
fn paint_selection(prepared: &Prepared, window: &mut Window, cx: &mut App) {
    let runs: Vec<TextSelectionRun> = prepared
        .laid
        .iter()
        .enumerate()
        .map(|(ix, laid)| laid.run.clone().with_document_order(ix as u64))
        .collect();
    let projection = prepared.handle.update_runs(&runs, cx);
    let color = gpui_kit::base::Theme::global(cx).tokens.colors.selection;
    let mut copy = String::new();
    let mut previous: Option<Bounds<Pixels>> = None;
    for (laid, range) in prepared.laid.iter().zip(projection.ranges()) {
        let Some(range) = range.clone().filter(|r| !r.is_empty()) else {
            continue;
        };
        let layout = laid.run.layout();
        if let (Some(start), Some(end)) = (
            layout.position_for_index(range.start),
            layout.position_for_index(range.end),
        ) {
            for quad in quad_bounds(start, end, laid.bounds, layout.line_height()) {
                window.paint_quad(fill(quad, color));
            }
        }
        if let Some(previous) = previous {
            copy.push_str(separator(previous, laid.bounds));
        }
        let text = &laid.run.text()[range];
        // A blank line is drawn as a space; it copies as nothing.
        if laid.run.text().as_ref() != " " {
            copy.push_str(text);
        }
        previous = Some(laid.bounds);
    }
    *prepared.copy.borrow_mut() = copy;
}

/// What goes between two selected texts in a copy: a line break when the
/// second starts a row below the first, a space when a gap parts them on
/// the row, else nothing (a line cut in two at its hang).
fn separator(previous: Bounds<Pixels>, next: Bounds<Pixels>) -> &'static str {
    if next.top() >= previous.top() + (previous.size.height / 2.).min(px(8.)) {
        "\n"
    } else if next.left() > previous.right() + px(0.5) {
        " "
    } else {
        ""
    }
}

/// The selection from `start` to `end` of a text drawn at `bounds`, whose
/// lines are `line_height` tall: one rectangle on one line, else the rest
/// of the first line, the lines between and the start of the last.
fn quad_bounds(
    start: Point<Pixels>,
    end: Point<Pixels>,
    bounds: Bounds<Pixels>,
    line_height: Pixels,
) -> Vec<Bounds<Pixels>> {
    if start.y == end.y {
        return vec![Bounds::from_corners(
            start,
            point(end.x, end.y + line_height),
        )];
    }
    let mut quads = vec![Bounds::from_corners(
        start,
        point(bounds.right(), start.y + line_height),
    )];
    if end.y > start.y + line_height {
        quads.push(Bounds::from_corners(
            point(bounds.left(), start.y + line_height),
            point(bounds.right(), end.y),
        ));
    }
    quads.push(Bounds::from_corners(
        point(bounds.left(), end.y),
        point(end.x, end.y + line_height),
    ));
    quads
}

#[cfg(test)]
mod tests {
    use gpui_kit::{Bounds, point, px, size};

    fn at(x: f32, y: f32, w: f32) -> Bounds<gpui_kit::Pixels> {
        Bounds::new(point(px(x), px(y)), size(px(w), px(18.)))
    }

    #[test]
    fn rows_copy_as_lines_and_parts_of_a_row_as_words() {
        // The next row.
        assert_eq!(super::separator(at(0., 0., 50.), at(0., 18., 50.)), "\n");
        // A name and its count on one row, apart.
        assert_eq!(super::separator(at(0., 0., 50.), at(80., 0., 20.)), " ");
        // A line cut at its hang: the rest goes on where the head ends.
        assert_eq!(super::separator(at(0., 0., 50.), at(50., 0., 200.)), "");
        // A taller text beside a one-line one starts on the same row.
        let tall = Bounds::new(point(px(50.), px(1.)), size(px(200.), px(54.)));
        assert_eq!(super::separator(at(0., 0., 50.), tall), "");
    }

    #[test]
    fn a_block_lower_down_reads_later() {
        let order = |x, y| super::reading_order(at(x, y, 10.));
        assert!(order(0., 10.) < order(0., 11.));
        assert!(order(0., -500.) < order(0., 10.));
        assert!(order(5., 10.) < order(6., 10.));
    }
}
