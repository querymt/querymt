/// Frame cost of a transcript with one very large work group (run with
/// `cargo test --release -- --ignored --nocapture transcript_frame_cost`).
mod perf {
    use crate::ui::session_pane::open_pane_for_test;
    use crate::ui::session_view::test_support::big_session;
    use gpui_kit::test::TestWindowExt as _;

    #[gpui_kit::test]
    #[ignore = "timing measurement, run by hand"]
    fn transcript_frame_cost(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;

        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, app) = open_pane_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            big_session(1600),
        );
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, _| {
                // Expand the work group ("+N previous work entries").
                app.items.expanded.insert("tool-t0".into());
            });
            for _ in 0..3 {
                window.refresh();
                window.render_frame(cx);
            }
            let frames = 60;
            let started = std::time::Instant::now();
            for _ in 0..frames {
                app.update(cx, |app, _| {
                    app.transcript.list.scroll_by(gpui_kit::px(-40.))
                });
                window.refresh();
                window.render_frame(cx);
            }
            // The group really is one row per call, and the frames scrolled through them.
            assert!(app.read(cx).transcript.list.item_count() > 1600);
            let per_frame = started.elapsed().as_secs_f64() * 1000. / f64::from(frames);
            eprintln!("transcript_frame_cost: {per_frame:.1} ms/frame (1600 calls, expanded)");
        })
        .unwrap();
    }
}

/// Export the transcript metrics of a large session to a collector (run with
/// `OTEL_EXPORTER_OTLP_ENDPOINT=http://localhost:4317 cargo test -- --ignored
/// --nocapture transcript_telemetry_export`).
mod perf_export {
    use gpui_kit::test::TestWindowExt as _;

    use crate::ui::session_pane::open_pane_for_test;
    use crate::ui::session_view::test_support::big_session;

    #[gpui_kit::test]
    #[ignore = "needs a running OTLP collector"]
    fn transcript_telemetry_export(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        assert!(
            crate::telemetry::init(false).is_some(),
            "set OTEL_EXPORTER_OTLP_ENDPOINT"
        );
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, app) = open_pane_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            big_session(1600),
        );
        cx.update_window(handle, |_, window, cx| {
            app.update(cx, |app, _| {
                app.items.expanded.insert("tool-t0".into());
            });
            for _ in 0..120 {
                app.update(cx, |app, _| {
                    app.transcript.list.scroll_by(gpui_kit::px(-40.))
                });
                window.refresh();
                window.render_frame(cx);
            }
        })
        .unwrap();
        crate::telemetry::shutdown();
    }
}

// Exercise the list operations used by expansion and transcript sync.
#[gpui_kit::test]
fn expansion_preserves_scroll_anchor_and_streaming_still_follows(
    cx: &mut gpui_kit::TestAppContext,
) {
    use gpui_kit::{
        AppContext as _, Context, FollowMode, IntoElement as _, ListAlignment, ListOffset,
        ListState, Render, Styled as _, Window, div, list, point, px, size,
    };
    use std::{cell::Cell, rc::Rc};
    struct Fixture {
        state: ListState,
        expanded: Rc<Cell<bool>>,
    }
    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl gpui_kit::IntoElement {
            let expanded = self.expanded.clone();
            list(self.state.clone(), move |ix, _, _| {
                let height = if ix == 1 {
                    if expanded.get() { 2400. } else { 2000. }
                } else {
                    100.
                };
                div().h(px(height)).w_full().into_any_element()
            })
            .size_full()
        }
    }
    let cx = cx.add_empty_window();
    let state = ListState::new(5, ListAlignment::Top, px(1200.));
    let expanded = Rc::new(Cell::new(false));
    let draw = |cx: &mut gpui_kit::VisualTestContext| {
        cx.draw(point(px(0.), px(0.)), size(px(600.), px(500.)), |_, cx| {
            cx.new(|_| Fixture {
                state: state.clone(),
                expanded: expanded.clone(),
            })
            .into_any_element()
        });
    };
    state.set_follow_mode(FollowMode::Tail);
    draw(cx);
    state.scroll_to(ListOffset {
        item_ix: 1,
        offset_in_item: px(900.),
    });
    draw(cx);
    let before = state.logical_scroll_top();
    state.pause_following_tail();
    expanded.set(true);
    state.remeasure_items(1..2);
    draw(cx);
    assert_eq!(before.offset_in_item, px(900.));
    assert_eq!(state.logical_scroll_top(), before);
    assert!(!state.is_following_tail());

    state.scroll_to(ListOffset {
        item_ix: 0,
        offset_in_item: px(25.),
    });
    draw(cx);
    let before = state.logical_scroll_top();
    state.pause_following_tail();
    expanded.set(false);
    state.remeasure_items(1..2);
    draw(cx);
    assert_eq!(state.logical_scroll_top(), before);

    state.set_follow_mode(FollowMode::Tail);
    state.scroll_to_end();
    draw(cx);
    let before = state.logical_scroll_top();
    state.pause_following_tail();
    expanded.set(true);
    state.remeasure_items(1..2);
    draw(cx);
    assert_eq!(state.logical_scroll_top(), before);
    assert!(!state.is_following_tail());

    // Re-enable follow, as the jump-to-bottom control does. Streaming
    // changes must still follow the end without a user disclosure click.
    expanded.set(false);
    state.remeasure_items(1..2);
    state.set_follow_mode(FollowMode::Tail);
    state.scroll_to_end();
    draw(cx);
    let before = state.logical_scroll_top();
    expanded.set(true);
    state.remeasure_items(1..2);
    draw(cx);
    assert!(state.is_following_tail());
    assert_eq!(
        state.logical_scroll_top().offset_in_item - before.offset_in_item,
        px(400.)
    );
}

/// Spec "Scrolling past a diagram": a diagram row's height is known when
/// the list first builds it, so scrolling up past it leaves the anchor
/// where it is and later frames do not move it.
#[gpui_kit::test]
fn scrolling_past_a_diagram_does_not_jump(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{
        AppContext as _, Context, IntoElement as _, ListAlignment, ListOffset, ListState,
        ParentElement as _, Render, Styled as _, Window, div, list, point, px, size,
    };
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    // Wide enough to be scaled down and tall enough to matter.
    let mut diagram = String::from("```mermaid\nflowchart LR\n");
    for i in 0..12 {
        diagram.push_str(&format!(
            "  node{i}[Step number {i}] --> node{}[Step {}]\n",
            i + 1,
            i + 1
        ));
        diagram.push_str(&format!("  node{i} --> branch{i}[Branch {i}]\n"));
    }
    diagram.push_str("```");
    struct Fixture {
        state: ListState,
        kept: crate::ui::md::Kept,
        diagram: String,
    }
    impl Render for Fixture {
        fn render(&mut self, _: &mut Window, cx: &mut Context<Self>) -> impl gpui_kit::IntoElement {
            let p = *crate::theme::palette(cx);
            let (kept, diagram) = (self.kept.clone(), self.diagram.clone());
            list(self.state.clone(), move |ix, _, _| {
                let key = format!("row-{ix}");
                kept.begin_row(&key);
                let row = match ix {
                    1 => div()
                        .w_full()
                        .child(kept.markdown(key, diagram.clone(), &p))
                        .into_any_element(),
                    _ => div().h(px(120.)).w_full().into_any_element(),
                };
                kept.end_row();
                row
            })
            .size_full()
        }
    }
    let cx = cx.add_empty_window();
    let state = ListState::new(6, ListAlignment::Top, px(1200.));
    let kept = crate::ui::md::Kept::default();
    let draw = |cx: &mut gpui_kit::VisualTestContext| {
        cx.run_until_parked();
        cx.draw(point(px(0.), px(0.)), size(px(600.), px(500.)), |_, cx| {
            cx.new(|_| Fixture {
                state: state.clone(),
                kept: kept.clone(),
                diagram: diagram.clone(),
            })
            .into_any_element()
        });
    };
    // Start below the diagram, then scroll up past it.
    state.scroll_to(ListOffset {
        item_ix: 3,
        offset_in_item: px(0.),
    });
    draw(cx);
    for _ in 0..6 {
        state.scroll_by(px(-60.));
        draw(cx);
    }
    let top = state.logical_scroll_top();
    let rows: Vec<_> = (0..6).map(|ix| state.bounds_for_item(ix)).collect();
    let height = rows[1].expect("diagram row was built").size.height;
    assert!(
        height > px(60.),
        "the diagram has its own height: {height:?}"
    );
    // Later frames and a remeasure of the diagram row change nothing.
    for _ in 0..3 {
        state.remeasure_items(1..2);
        draw(cx);
    }
    assert_eq!(state.logical_scroll_top(), top);
    let after: Vec<_> = (0..6).map(|ix| state.bounds_for_item(ix)).collect();
    assert_eq!(after, rows);
}
