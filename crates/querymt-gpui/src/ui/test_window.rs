//! Synchronous test-window fixtures, after GPUI Kit's own test fixture.
//!
//! `gpui_kit::open_window` is asynchronous since Kit 0.13 and needs a `'static`
//! builder; test fixtures borrow test locals and must not wait a turn of the
//! loop, so they use `TestAppContext`'s synchronous windows and mount the same
//! `base::Root` around the content. `ready` takes the output of a task a test
//! has already run to completion (e.g. an `open_window` request after
//! `run_until_parked`).

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, App, AppContext as _, Context, Entity, Pixels, Point, Render, Size,
    TestAppContext, VisualTestContext, Window, base::Root, point, px, size,
};

use super::QmtApp;

/// Open a test window with the view built by `build`, wrapped in the same
/// `base::Root` the production path mounts. `None` size: default bounds.
pub fn open<V: Render>(
    cx: &mut TestAppContext,
    size: Option<Size<Pixels>>,
    build: impl FnOnce(&mut Window, &mut App) -> Entity<V>,
) -> (AnyWindowHandle, Entity<V>) {
    let mut content = None;
    let build = |window: &mut Window, cx: &mut Context<Root>| {
        let view = build(window, cx);
        content = Some(view.clone());
        Root::new(view, window, cx)
    };
    let window = match size {
        Some(size) => cx.open_window(size, build),
        None => cx.add_window(build),
    };
    (window.into(), content.expect("the window ran its builder"))
}

/// Give the main window `window` interface size `ui` and a size of `width` by
/// `height`, and draw it until everything placed by an earlier frame settled.
pub fn fit(
    cx: &mut TestAppContext,
    window: AnyWindowHandle,
    app: &Entity<QmtApp>,
    (ui, width, height): (f32, f32, f32),
) {
    VisualTestContext::from_window(window, cx).simulate_resize(size(px(width), px(height)));
    cx.update_window(window, |_, window, cx| {
        // Only an active window tells a field that it has the focus.
        window.activate_window();
        app.update(cx, |app, cx| {
            app.store
                .update(cx, |s, _| s.prefs_mut().ui_font_size = Some(ui));
            app.apply_theme(window, cx);
        });
    })
    .unwrap();
    settle(cx, window);
}

/// Draw `window` until what one frame measured is in the next.
pub fn settle(cx: &mut TestAppContext, window: AnyWindowHandle) {
    for _ in 0..3 {
        cx.update_window(window, |_, window, cx| window.render_frame(cx))
            .unwrap();
        cx.run_until_parked();
    }
}

/// Scroll what is at `position` down by `by`, as a touchpad does.
pub fn scroll(cx: &mut TestAppContext, window: AnyWindowHandle, position: Point<Pixels>, by: f32) {
    VisualTestContext::from_window(window, cx).simulate_event(gpui_kit::ScrollEvent {
        position,
        delta: gpui_kit::ScrollDelta::Pixels(point(px(0.), px(-by))),
        ..Default::default()
    });
    settle(cx, window);
}

/// The output of a task the test has already run to completion.
pub fn ready<T: 'static>(task: gpui_kit::Task<T>) -> T {
    use std::future::Future as _;
    let mut task = std::pin::pin!(task);
    match task
        .as_mut()
        .poll(&mut std::task::Context::from_waker(std::task::Waker::noop()))
    {
        std::task::Poll::Ready(output) => output,
        std::task::Poll::Pending => panic!("the task has not finished; run the executor first"),
    }
}
