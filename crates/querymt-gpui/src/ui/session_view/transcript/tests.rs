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
                app.expanded.insert("tool-t0".into());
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
                app.expanded.insert("tool-t0".into());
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
