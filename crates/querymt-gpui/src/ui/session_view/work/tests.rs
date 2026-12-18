use super::{reasoning_title, work_blocks};
use crate::session::{Thought, WorkEntry};

use serde_json::{Value, json};

use crate::ui::session_pane::{SessionPane, open_pane_for_test};
use crate::ui::session_view::test_support::big_session;

struct Harness {
    handle: gpui_kit::AnyWindowHandle,
    app: gpui_kit::Entity<SessionPane>,
    rpc: std::rc::Rc<crate::rpc::RpcClient>,
    requests: async_channel::Receiver<String>,
}

fn app_with(
    cx: &mut gpui_kit::TestAppContext,
    view: crate::session::SessionView,
    methods: Value,
) -> Harness {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut store = crate::store::automations::schedule_ui_fixture();
    let (rpc, requests) = store.rpc_for_test("test-agent");
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(json!({ "methods": methods }));
    let (handle, app) = open_pane_for_test(cx, store, view);
    Harness {
        handle,
        app,
        rpc,
        requests,
    }
}

#[gpui_kit::test]
fn an_expanded_large_group_becomes_one_row_per_block(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    let Harness { handle, app, .. } = app_with(cx, big_session(300), json!([]));
    cx.update_window(handle, |_, window, cx| {
        window.render_frame(cx);
        // Running and collapsed: the user prompt, then one row with the
        // "+N previous" toggle and the last two calls.
        let rows = |app: &gpui_kit::Entity<SessionPane>, cx: &mut gpui_kit::App| {
            app.read(cx).transcript.list.item_count()
        };
        assert_eq!(rows(&app, cx), 2);
        app.update(cx, |app, cx| {
            app.items.expanded.insert("tool-t0".into());
            cx.notify();
        });
        window.render_frame(cx);
        // Expanded: the prompt, the header, and a row per call.
        assert_eq!(rows(&app, cx), 1 + 1 + 300);
        app.update(cx, |app, cx| {
            app.items.expanded.remove("tool-t0");
            cx.notify();
        });
        window.render_frame(cx);
        assert_eq!(rows(&app, cx), 2);
    })
    .unwrap();
}

#[gpui_kit::test]
fn shortened_output_is_fetched_whole(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::test::TestWindowExt as _;
    let mut view = big_session(3);
    // A page with no events still marks the shortened tool calls it names.
    view.history_page(&json!({
        "events": [],
        "history": { "complete": true },
        "truncated": [
            { "tool_call_id": "t1", "part": "result", "full_bytes": 50000 },
            { "tool_call_id": "t2", "part": "arguments", "path": "/command", "full_bytes": 9000 }
        ],
    }));
    let t1 = view.truncated_tool("t1").unwrap();
    assert_eq!(t1.truncated_result, Some(50000));
    assert_eq!(
        view.truncated_tool("t2").unwrap().truncated_args,
        Some(9000)
    );
    use gpui_kit::AppContext as _;
    let Harness {
        handle,
        app,
        rpc,
        requests,
    } = app_with(cx, view, json!(["querymt/session/toolContent"]));
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, _| {
            app.items.expanded.insert("t1".into());
        });
        window.render_frame(cx);
        app.update(cx, |app, cx| app.load_tool_content("t1", "result", cx));
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    let request: Value = serde_json::from_str(&requests.try_recv().unwrap()).unwrap();
    assert_eq!(request["method"], "_querymt/session/toolContent");
    assert_eq!(request["params"]["toolCallId"], "t1");
    assert_eq!(request["params"]["part"], "result");
    let full = json!({ "stdout": "the whole output", "stderr": "", "exit_code": 0 }).to_string();
    rpc.handle(&json!({ "id": request["id"], "result": { "content": full } }).to_string());
    cx.run_until_parked();
    cx.update(|cx| {
        let call = app.read(cx).view(cx).unwrap().truncated_tool("t1").unwrap();
        assert_eq!(call.truncated_result, None);
        let crate::session::result_view::ResultView::Shell(shell) = call.view() else {
            panic!("the full result is the shell's envelope");
        };
        assert_eq!(shell.copy_text(), "the whole output");
        assert!(call.fetch.is_none());
    });
}

fn thought(id: &str, part: Option<&str>) -> WorkEntry {
    WorkEntry::Thought(Thought {
        id: id.into(),
        part: part.map(Into::into),
        text: format!("**{id}**"),
    })
}

#[test]
fn summary_runs_group_into_one_block() {
    let entries = [
        thought("a", Some("rs:summary:0")),
        thought("b", Some("rs:summary:1")),
        thought("raw", None),
        thought("c", Some("rs:summary:2")),
    ];
    let sizes: Vec<usize> = work_blocks(&entries).iter().map(|b| b.len()).collect();
    // Raw reasoning breaks a run and is never joined.
    assert_eq!(sizes, [2, 1, 1]);
}

#[test]
fn reasoning_title_is_plain_and_clipped() {
    assert_eq!(
        reasoning_title("**Checking scope filters**"),
        "Checking scope filters"
    );
    let long = "word ".repeat(60);
    let title = reasoning_title(&long);
    assert_eq!(title.chars().count(), 122);
    assert!(title.ends_with("..."));
}
