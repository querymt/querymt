//! The image a file read returned, in its Read file card: the agent's
//! preview, and the original in the lightbox on click
//! (`SessionPane::open_tool_image`, then `show_tool_image` in the window that
//! owns the lightbox).

use super::*;
use crate::session::{ContentFetch, ToolImage};

/// Largest size the preview is drawn at in the card.
const MAX_W: f32 = 420.;
const MAX_H: f32 = 240.;

/// The card body of a read that returned an image: the preview, or, for a
/// read of an image file without one (a session from before previews), a
/// button that opens the stored image. `None` for other reads.
pub(in super::super) fn read_image_card(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    let p = &rc.p;
    let body = match &call.image {
        Some(image) => preview(call, image, rc),
        None if rc.tool_fetch.image
            && !call.running()
            && !call.failed()
            && call.output().trim().is_empty()
            && looks_like_image(&call.summary()) =>
        {
            h_flex()
                .gap_2()
                .px_3()
                .py_2()
                .text_xs()
                .text_color(p.dim)
                .child("No preview of this image.")
                .child(
                    kit::flat_btn(
                        SharedString::from(format!("read-img-open-{}", call.id)),
                        true,
                        true,
                        p,
                    )
                    .h(kit::rpx(24.))
                    .debug_selector({
                        let id = call.id.clone();
                        move || format!("read-img-open-{id}")
                    })
                    .child(kit::icon(IconName::Image, 13., p.text))
                    .child("Open image")
                    .on_click(open(call, rc)),
                )
                .into_any_element()
        }
        None => return None,
    };
    Some(
        v_flex()
            .w_full()
            .child(body)
            .children(fetch_status(call, rc))
            .into_any_element(),
    )
}

/// The preview, fitted into the card, and what the original is.
fn preview(call: &ToolCall, image: &ToolImage, rc: &RenderCtx) -> AnyElement {
    let p = &rc.p;
    let (w, h) = match image.size {
        Some((w, h)) if w > 0 && h > 0 => {
            let scale = (MAX_W / w as f32).min(MAX_H / h as f32).min(1.);
            (w as f32 * scale, h as f32 * scale)
        }
        _ => (MAX_W, MAX_H),
    };
    let caption = image.original.map(|(w, h, bytes)| {
        let what = if rc.tool_fetch.image {
            "click for full size"
        } else {
            "preview"
        };
        format!("{w}×{h} · {} · {what}", human_size(bytes))
    });
    let hover = p.accent;
    let selector = format!("read-img-{}", call.id);
    // Centred in the card, with its caption.
    v_flex()
        .w_full()
        .items_center()
        .px_3()
        .py_2()
        .gap_1()
        .child(
            div()
                .id(SharedString::from(format!("read-img-{}", call.id)))
                .debug_selector(move || selector)
                .w(kit::rpx(w))
                .h(kit::rpx(h))
                .rounded(kit::rpx(6.))
                .border_1()
                .border_color(p.border)
                .overflow_hidden()
                .cursor_pointer()
                .hover(move |s| s.border_color(hover))
                .on_click(open(call, rc))
                .child(
                    img(image.preview.clone())
                        .size_full()
                        .object_fit(ObjectFit::Contain),
                ),
        )
        .children(caption.map(|caption| {
            div()
                .w_full()
                .text_center()
                .text_xs()
                .text_color(p.dim)
                .child(caption)
        }))
        .into_any_element()
}

/// Loading the original, or why it failed.
fn fetch_status(call: &ToolCall, rc: &RenderCtx) -> Option<AnyElement> {
    let p = &rc.p;
    match &call.fetch {
        Some(ContentFetch::Loading("image")) => Some(
            h_flex()
                .px_3()
                .pb_2()
                .gap_1p5()
                .text_xs()
                .text_color(p.dim)
                .child(kit::spinner(
                    SharedString::from(format!("read-img-spin-{}", call.id)),
                    12.,
                    p.muted,
                ))
                .child("Loading the original…")
                .into_any_element(),
        ),
        Some(ContentFetch::Failed(error)) => Some(
            div()
                .px_3()
                .pb_2()
                .text_xs()
                .text_color(p.danger)
                .child(error.clone())
                .into_any_element(),
        ),
        _ => None,
    }
}

fn open(call: &ToolCall, rc: &RenderCtx) -> impl Fn(&ClickEvent, &mut Window, &mut App) + 'static {
    let (weak, id) = (rc.weak.clone(), call.id.clone());
    move |_, _, cx| {
        let _ = weak.update(cx, |this, cx| this.open_tool_image(&id, cx));
    }
}

/// A path the read tool returns as an image (it goes by content, so this is
/// only the hint for sessions without previews).
fn looks_like_image(path: &str) -> bool {
    let ext = path
        .rsplit_once('.')
        .map(|(_, ext)| ext.to_ascii_lowercase());
    matches!(
        ext.as_deref(),
        Some("png" | "jpg" | "jpeg" | "gif" | "webp")
    )
}
