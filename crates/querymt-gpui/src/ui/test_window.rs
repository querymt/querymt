//! Synchronous test-window fixtures, after GPUI Kit's own test fixture.
//!
//! `gpui_kit::open_window` is asynchronous since Kit 0.13 and needs a `'static`
//! builder; test fixtures borrow test locals and must not wait a turn of the
//! loop, so they use `TestAppContext`'s synchronous windows and mount the same
//! `base::Root` around the content. `ready` takes the output of a task a test
//! has already run to completion (e.g. an `open_window` request after
//! `run_until_parked`).

use gpui_kit::{
    AnyWindowHandle, App, Context, Entity, Pixels, Render, Size, TestAppContext, Window, base::Root,
};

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
