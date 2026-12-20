//! The images a file read returned: the Read file card shows the agent's
//! preview, a click opens the lightbox on it at the original's size under a
//! spinner and asks `_querymt/session/toolImage` for the original, which takes
//! the preview's place once decoded. A read without a preview (an older
//! session) offers "Open image".

use crate::session::{ContentFetch, SessionView};
use crate::ui::{Page, QmtApp};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, Modifiers, TestAppContext};
use serde_json::{Value, json};
use std::sync::Arc;

/// A 1x1 PNG.
const PNG: &str =
    "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGMAAQAABQABDQottAAAAABJRU5ErkJggg==";

struct Rig {
    handle: AnyWindowHandle,
    app: Entity<QmtApp>,
    session: Entity<crate::session::open::OpenSession>,
    rpc: std::rc::Rc<crate::rpc::RpcClient>,
    requests: async_channel::Receiver<String>,
}

/// The Session page of a session with two expanded reads: `t1` (from before
/// previews) returned an image without a preview, `t0` one with a preview
/// (its data is a 1x1 PNG; the card lays it out at the reported 768x432).
fn rig(cx: &mut TestAppContext) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut view = SessionView::new("test-agent", "s1", "/w", "t");
    view.apply(
        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
        "content": { "type": "text", "text": "look" } }),
    );
    view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1",
        "title": "Run read_tool", "kind": "other", "status": "completed",
        "rawInput": { "path": "/tmp/old.png" },
        "content": [{ "type": "content", "content": { "type": "text", "text": "" } }] }));
    view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t0",
        "title": "Run read_tool", "kind": "other", "status": "completed",
        "rawInput": { "path": "/tmp/shot.png" },
        "content": [{ "type": "content", "content": { "type": "image", "data": PNG,
            "mimeType": "image/png", "_meta": { "querymt": { "imagePreview": {
                "width": 768, "height": 432, "originalMimeType": "image/png",
                "originalWidth": 2560, "originalHeight": 1440, "originalBytes": 1_876_246 } } } } }] }));
    // A running turn shows its calls one by one, not folded into a group.
    view.phase = "running".into();
    let mut store = crate::store::launch::peer_fixture();
    let (rpc, requests) = store.rpc_for_test("test-agent");
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(json!({ "methods": ["querymt/session/toolImage"] }));
    let mut session = None;
    let store = cx.update(|cx| {
        cx.new(|cx| {
            let mut store = store;
            session = Some(store.install_main_for_test(view, cx));
            store
        })
    });
    let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
        cx.new(|cx| QmtApp::new(store, window, cx))
    });
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.go(Page::Session, cx);
            app.pane.update(cx, |pane, cx| {
                pane.items.expanded.insert("t0".into());
                pane.items.expanded.insert("t1".into());
                cx.notify();
            });
        });
        window.render_frame(cx);
    })
    .unwrap();
    Rig {
        handle,
        app,
        session: session.expect("the main session"),
        rpc,
        requests,
    }
}

fn render(cx: &mut TestAppContext, rig: &Rig) {
    for _ in 0..3 {
        cx.run_until_parked();
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    }
}

fn click(cx: &mut TestAppContext, rig: &Rig, selector: &'static str) {
    let mut vcx = gpui_kit::VisualTestContext::from_window(rig.handle, cx);
    let bounds = vcx.debug_bounds(selector).expect(selector);
    vcx.simulate_click(bounds.center(), Modifiers::none());
    render(cx, rig);
}

/// The `_querymt/session/toolImage` request sent, if any.
fn image_request(rig: &Rig) -> Option<Value> {
    std::iter::from_fn(|| rig.requests.try_recv().ok())
        .map(|line| serde_json::from_str::<Value>(&line).expect("a JSON-RPC line"))
        .find(|r| r["method"] == "_querymt/session/toolImage")
}

/// The image the lightbox shows.
struct Shown {
    /// A spinner covers it.
    loading: bool,
    /// Its layout size, when known before it decodes.
    size: Option<(u32, u32)>,
    /// A replacement waits to be decoded.
    pending: bool,
    image: Arc<gpui_kit::Image>,
}

fn shown(cx: &mut TestAppContext, rig: &Rig) -> Option<Shown> {
    rig.app.read_with(cx, |app, _| {
        app.shown_preview_for_test().map(|s| Shown {
            loading: s.loading,
            size: s.size,
            pending: s.pending_for_test().is_some(),
            image: s.image.clone(),
        })
    })
}

fn fetch(cx: &mut TestAppContext, rig: &Rig, id: &str) -> Option<ContentFetch> {
    rig.session.read_with(cx, |o, _| {
        o.view.truncated_tool(id).and_then(|c| c.fetch.clone())
    })
}

fn preview_of(cx: &mut TestAppContext, rig: &Rig, id: &str) -> Arc<gpui_kit::Image> {
    rig.session.read_with(cx, |o, _| {
        let call = o.view.truncated_tool(id).expect("the call");
        call.image.as_ref().expect("a preview").preview.clone()
    })
}

#[gpui_kit::test]
fn the_preview_stays_until_the_original_is_decoded(cx: &mut TestAppContext) {
    let rig = rig(cx);
    let preview = preview_of(cx, &rig, "t0");

    click(cx, &rig, "read-img-t0");

    // At once: the preview, at the original's size, under a spinner.
    let Shown {
        loading,
        size,
        pending,
        image,
    } = shown(cx, &rig).expect("the lightbox opens");
    assert!(loading);
    assert_eq!(size, Some((2560, 1440)));
    assert!(!pending);
    assert!(Arc::ptr_eq(&image, &preview));
    assert!(matches!(
        fetch(cx, &rig, "t0"),
        Some(ContentFetch::Loading("image"))
    ));
    let request = image_request(&rig).expect("the original is asked for");
    assert_eq!(request["params"]["toolCallId"], "t0");
    assert_eq!(request["params"]["sessionId"], "s1");

    let reply =
        json!({ "sessionId": "s1", "toolCallId": "t0", "mimeType": "image/png", "data": PNG });
    rig.rpc
        .handle(&json!({ "id": request["id"], "result": reply }).to_string());
    render(cx, &rig);

    // The original replaced the preview once decoded.
    let Shown {
        loading,
        pending,
        image,
        ..
    } = shown(cx, &rig).expect("still open");
    assert!(!loading && !pending);
    assert!(!Arc::ptr_eq(&image, &preview), "the original shows");
    assert!(fetch(cx, &rig, "t0").is_none());
}

#[gpui_kit::test]
fn a_failed_original_leaves_the_preview(cx: &mut TestAppContext) {
    let rig = rig(cx);
    let preview = preview_of(cx, &rig, "t0");
    click(cx, &rig, "read-img-t0");
    let request = image_request(&rig).expect("the original is asked for");

    let error =
        json!({ "code": -32002, "message": "tool call t0 of session s1 has no stored image" });
    rig.rpc
        .handle(&json!({ "id": request["id"], "error": error }).to_string());
    render(cx, &rig);

    let Shown {
        loading,
        pending,
        image,
        ..
    } = shown(cx, &rig).expect("still open");
    assert!(!loading && !pending, "no spinner once it failed");
    assert!(Arc::ptr_eq(&image, &preview));
    assert!(matches!(
        fetch(cx, &rig, "t0"),
        Some(ContentFetch::Failed(_))
    ));
}

#[gpui_kit::test]
fn an_older_image_read_opens_the_stored_original(cx: &mut TestAppContext) {
    let rig = rig(cx);

    click(cx, &rig, "read-img-open-t1");

    // Nothing to show until the original arrives.
    assert!(shown(cx, &rig).is_none());
    let request = image_request(&rig).expect("the original is asked for");
    assert_eq!(request["params"]["toolCallId"], "t1");
    let reply =
        json!({ "sessionId": "s1", "toolCallId": "t1", "mimeType": "image/png", "data": PNG });
    rig.rpc
        .handle(&json!({ "id": request["id"], "result": reply }).to_string());
    render(cx, &rig);

    let Shown { loading, size, .. } = shown(cx, &rig).expect("the lightbox opens on the original");
    assert!(!loading);
    assert_eq!(size, None);
}
