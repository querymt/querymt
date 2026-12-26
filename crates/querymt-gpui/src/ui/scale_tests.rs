//! Everything follows the interface size: a window half as large again shows,
//! at size 24, the picture it shows at 16, half as large again. A size
//! written as plain `px` ([`kit::rpx`](super::kit::rpx)) stands out here.

use crate::session::SessionView;
use crate::ui::{Page, QmtApp};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Context, TestAppContext, Window, px, size};
use serde_json::json;

const FACTOR: f32 = 1.5;

/// A painted box in logical pixels: x, y, width, height.
pub(crate) type Painted = [f32; 4];

pub(crate) fn painted(cx: &mut TestAppContext, window: AnyWindowHandle) -> Vec<Painted> {
    cx.update_window(window, |_, window, cx| {
        window.render_frame(cx);
        let scale = window.scale_factor();
        let boxes = window.painted_quads().into_iter().map(|q| {
            let b = q.bounds;
            [b.origin.x, b.origin.y, b.size.width, b.size.height].map(|v| v.as_f32() / scale)
        });
        boxes.collect()
    })
    .unwrap()
}

/// The boxes of `large` that are not those of `normal` times [`FACTOR`], by
/// their size and their place after the box before. A line stays one pixel,
/// so what holds a few lines may be off by a pixel or two.
pub(crate) fn unscaled(normal: &[Painted], large: &[Painted]) -> Vec<String> {
    if normal.len() != large.len() {
        return vec![format!("{} boxes, then {}", normal.len(), large.len())];
    }
    let same = |a: f32, b: f32| (a * FACTOR - b).abs() <= 3. + a.abs() * 0.015;
    let line = |a: f32, b: f32| a <= 1.5 && b <= 1.5 * FACTOR;
    let mut before = ([0.; 4], [0.; 4]);
    let mut left = Vec::new();
    for (a, b) in normal.iter().zip(large) {
        let (from, to) = std::mem::replace(&mut before, (*a, *b));
        let sized = |i: usize| same(a[i], b[i]) || line(a[i], b[i]);
        let placed = |i: usize| same(a[i] - from[i], b[i] - to[i]);
        if !(sized(2) && sized(3) && placed(0) && placed(1)) {
            left.push(format!("{a:?} is {b:?} in the larger size"));
        }
    }
    left
}

/// The main window at interface size `ui`, `show`n.
fn main_window(
    cx: &mut TestAppContext,
    ui: f32,
    show: impl FnOnce(&mut QmtApp, &mut Window, &mut Context<QmtApp>),
) -> Vec<Painted> {
    let mut view = SessionView::new("test-agent", "s1", "/w", "A session");
    for (kind, text) in [
        ("user_message_chunk", "Which soup?"),
        ("agent_message_chunk", "A lentil soup."),
    ] {
        view.apply(&json!({ "sessionUpdate": kind, "messageId": kind,
            "content": { "type": "text", "text": text } }));
    }
    view.apply(
        &json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "title": "Run shell",
        "kind": "execute", "status": "completed", "rawInput": { "command": "ls" } }),
    );
    view.phase = "model".into();
    let mut store = crate::store::launch::peer_fixture();
    store.prefs_mut().ui_font_size = Some(ui);
    // The fixture's agent, one that runs automations too.
    let connection = &mut store.runtime_mut_for_test("test-agent").connection;
    connection.capabilities.as_mut().unwrap()["methods"]
        .as_array_mut()
        .unwrap()
        .extend(["querymt/schedules/list", crate::store::automations::CREATE].map(Into::into));
    let store = cx.update(|cx| {
        gpui_kit::init(cx);
        // A dialog that fades in is not drawn on its first frame.
        cx.set_reduce_motion(true);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        cx.new(|cx| {
            store.install_main_for_test(view, cx);
            store
        })
    });
    let scale = ui / 16.;
    // Tall: what is cut off at the bottom is not drawn, and a box more or
    // less there says nothing.
    let bounds = size(px(1300. * scale), px(3000. * scale));
    let (handle, app) = crate::ui::test_window::open(cx, Some(bounds), |window, cx| {
        cx.new(|cx| QmtApp::new(store, window, cx))
    });
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.apply_theme(window, cx);
            show(app, window, cx);
        });
    })
    .unwrap();
    for _ in 0..4 {
        painted(cx, handle);
        cx.run_until_parked();
    }
    painted(cx, handle)
}

/// What of `name` does not grow from interface size `size` to [`FACTOR`]
/// times it, one line each.
fn check(
    cx: &mut TestAppContext,
    name: &str,
    size: f32,
    show: impl Fn(&mut QmtApp, &mut Window, &mut Context<QmtApp>),
) -> Vec<String> {
    let normal = main_window(cx, size, &show);
    let large = main_window(cx, size * FACTOR, &show);
    let left = unscaled(&normal, &large);
    left.iter().map(|line| format!("{name}: {line}")).collect()
}

#[gpui_kit::test]
fn the_session_page_scales(cx: &mut TestAppContext) {
    let left = check(cx, "session", 16., |app, window, cx| {
        app.go(Page::Session, cx);
        app.pane.update(cx, |pane, cx| {
            pane.set_draft("Also list the tools", window, cx);
            pane.composer.options_open = true;
        });
    });
    assert!(left.is_empty(), "{}", left.join("\n"));
}

#[gpui_kit::test]
fn every_page_scales(cx: &mut TestAppContext) {
    let mut left = Vec::new();
    for page in [
        Page::Start,
        Page::Inbox,
        Page::Sessions,
        Page::Automations,
        Page::Agents,
        Page::Mesh,
        Page::Workspaces,
        Page::Setup,
    ] {
        left.extend(check(cx, &format!("{page:?}"), 16., |app, _, cx| {
            app.go(page, cx)
        }));
    }
    for (tab, ..) in crate::ui::settings::TABS {
        // 15 is no preset: at 16 Appearance marks one more button.
        left.extend(check(cx, &format!("{tab:?}"), 15., |app, _, cx| {
            app.settings.tab = tab;
            app.go(Page::Settings, cx);
        }));
    }
    assert!(left.is_empty(), "{}", left.join("\n"));
}

#[gpui_kit::test]
fn dialogs_scale(cx: &mut TestAppContext) {
    type Show = fn(&mut QmtApp, &mut Window, &mut Context<QmtApp>);
    let dialogs: [(&str, Show); 6] = [
        ("add agent", |app, window, cx| {
            app.open_add_dialog(window, cx)
        }),
        ("model picker", |app, window, cx| {
            app.open_model_picker(window, cx)
        }),
        ("automation", |app, window, cx| {
            app.open_automation_dialog(false, window, cx)
        }),
        ("join", |app, _, cx| app.open_join_dialog(cx)),
        ("logs", |app, window, cx| {
            app.open_agent_logs("test-agent", window, cx)
        }),
        ("mcp server", |app, window, cx| {
            crate::ui::mcp_servers::open_add_dialog(app.store.clone(), None, window, cx);
        }),
    ];
    let page = main_window(cx, 16., |app, _, cx| app.go(Page::Agents, cx));
    let mut left = Vec::new();
    for (name, show) in dialogs {
        let [normal, large] = [16., 16. * FACTOR].map(|ui| {
            let boxes = main_window(cx, ui, |app, window, cx| {
                app.go(Page::Agents, cx);
                show(app, window, cx);
                // The ring of a focused field is a line and keeps its width.
                window.blur(cx);
            });
            // Without its dialog the page would be compared with itself.
            assert!(boxes.len() > page.len(), "{name} is not open at {ui}");
            boxes
        });
        let lines = unscaled(&normal, &large);
        left.extend(lines.iter().map(|line| format!("{name}: {line}")));
    }
    assert!(left.is_empty(), "{}", left.join("\n"));
}
