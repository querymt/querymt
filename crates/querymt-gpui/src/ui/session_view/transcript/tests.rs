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

mod session_scroll_position {
    use crate::session::{SessionView, open::OpenSession};
    use crate::store::{AgentsStore, SessionSummary, launch::models_fixture};
    use crate::ui::{Page, QmtApp, SessionPane, test_window};
    use gpui_kit::test::TestWindowExt as _;
    use gpui_kit::{
        AnyWindowHandle, AppContext as _, Context, Entity, ListOffset, Pixels, TestAppContext,
        Window, px,
    };
    use serde_json::json;

    const AGENT: &str = "test-agent";

    fn append(view: &mut SessionView, messages: std::ops::Range<usize>) {
        for i in messages {
            view.apply(&json!({"sessionUpdate": "user_message_chunk", "messageId": format!("u{i}"),
                "content": {"type": "text", "text": format!("Message {i}: {}", "uneven transcript row ".repeat(1 + i % 7))}}));
        }
        view.settle();
    }

    fn conversation(agent: &str, session: &str, messages: std::ops::Range<usize>) -> SessionView {
        let mut view = SessionView::new(agent, session, "/w", session);
        append(&mut view, messages);
        view
    }

    struct Rig {
        app: Entity<QmtApp>,
        pane: Entity<SessionPane>,
        store: Entity<AgentsStore>,
        window: AnyWindowHandle,
        rpc: std::rc::Rc<crate::rpc::RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    impl Rig {
        fn new(cx: &mut TestAppContext) -> Self {
            cx.update(|cx| {
                gpui_kit::init(cx);
                crate::ui::bind_keys(cx);
                crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
            });
            let mut store = models_fixture(0);
            let (rpc, requests) = store.rpc_for_test(AGENT);
            let store = cx.new(|_| store);
            let (window, app) = test_window::open(cx, None, |window, cx| {
                cx.new(|cx| QmtApp::new(store.clone(), window, cx))
            });
            let pane = app.read_with(cx, |app, _| app.pane.clone());
            Self {
                app,
                pane,
                store,
                window,
                rpc,
                requests,
            }
        }

        fn adopt(&self, cx: &mut TestAppContext, view: SessionView) -> Entity<OpenSession> {
            self.store
                .update(cx, |store, cx| store.adopt_for_test(view, cx))
        }

        fn update(
            &self,
            cx: &mut TestAppContext,
            f: impl FnOnce(&mut QmtApp, &mut Window, &mut Context<QmtApp>),
        ) {
            cx.update_window(self.window, |_, window, cx| {
                self.app.update(cx, |app, cx| f(app, window, cx))
            })
            .unwrap();
            test_window::settle(cx, self.window);
        }

        fn open(&self, cx: &mut TestAppContext, agent: &str, session: &str) {
            self.update(cx, |app, _, cx| {
                app.open_summary(
                    &SessionSummary {
                        agent_id: agent.into(),
                        id: session.into(),
                        cwd: "/w".into(),
                        title: session.into(),
                        ..Default::default()
                    },
                    cx,
                )
            });
        }

        fn back(&self, cx: &mut TestAppContext) {
            self.update(cx, |app, window, cx| app.navigate(false, window, cx));
        }

        fn scroll(&self, cx: &mut TestAppContext, ix: usize, offset: f32) {
            self.pane.update(cx, |pane, cx| {
                pane.scroll_to_item_for_test(ix);
                pane.transcript.list.scroll_to(ListOffset {
                    item_ix: ix,
                    offset_in_item: px(offset),
                });
                cx.notify();
            });
            test_window::settle(cx, self.window);
        }

        fn place(&self, cx: &mut TestAppContext) -> (String, Pixels, Pixels) {
            self.pane.read_with(cx, |pane, _| {
                let top = pane.scroll_top_for_test();
                let list = &pane.transcript.list;
                (
                    pane.transcript.keys[top.item_ix].clone(),
                    top.offset_in_item,
                    list.bounds_for_item(top.item_ix)
                        .expect("first visible row is measured")
                        .origin
                        .y,
                )
            })
        }
    }

    fn history_events(messages: std::ops::Range<usize>) -> Vec<serde_json::Value> {
        messages.flat_map(|i| [json!({
            "seq": i * 2, "session_seq": 0, "timestamp": 1000+i, "session_id": "a", "origin": "local",
            "kind": {"type": "prompt_received", "data": {"message_id": format!("u{i}"),
                "content": format!("Message {i}: {}", "uneven transcript row ".repeat(1 + i % 7))}}
        }), json!({
            "seq": i * 2 + 1, "session_seq": 0, "timestamp": 1000+i, "session_id": "a", "origin": "local",
            "kind": {"type": "assistant_message_stored", "data": {"message_id": format!("a{i}"),
                "content": format!("Response {i}")}}
        })]).collect()
    }

    fn snapshot(messages: std::ops::Range<usize>, cursor: &str) -> serde_json::Value {
        let mut trace: serde_json::Value = serde_json::from_str(include_str!(
            "../../../../../agent-session-core/tests/traces/history_page.json"
        ))
        .unwrap();
        let mut response = trace["batches"][0][0]["data"]["response"].take();
        let header = &mut response["_meta"]["querymt/sessionLoadSnapshot.v1"];
        header["audit"]["session_id"] = json!("a");
        header["audit"]["events"] = json!(history_events(messages));
        header["history"] = json!({"complete": false, "before": cursor});
        response
    }

    impl Rig {
        fn request(&self, method: &str) -> Option<serde_json::Value> {
            std::iter::from_fn(|| self.requests.try_recv().ok())
                .map(|wire| serde_json::from_str::<serde_json::Value>(&wire).unwrap())
                .find(|request| request["method"] == method)
        }

        fn reply(
            &self,
            cx: &mut TestAppContext,
            request: &serde_json::Value,
            result: serde_json::Value,
        ) {
            let response = json!({"jsonrpc": "2.0", "id": request["id"], "result": result});
            self.rpc.handle_parsed(&response.to_string(), response, 0.);
            cx.run_until_parked();
            test_window::settle(cx, self.window);
        }

        fn older(
            &self,
            cx: &mut TestAppContext,
            cursor: &str,
            range: std::ops::Range<usize>,
            next: Option<&str>,
        ) {
            let request = self
                .request("_querymt/session/history")
                .expect("history RPC");
            assert_eq!(request["params"]["before"], cursor);
            self.reply(
                cx,
                &request,
                json!({"events": history_events(range),
                "history": {"complete": next.is_none(), "before": next}}),
            );
        }

        fn assert_preview(&self, cx: &mut TestAppContext, expected: &'static str) {
            cx.update_window(self.window, |_, window, _| {
                assert!(window.try_find(expected).is_some(), "expected {expected}");
                assert!(window.try_find("copy-assistant-a31").is_none());
            })
            .unwrap();
        }

        fn paged_return(&self, cx: &mut TestAppContext) -> (String, Pixels, Pixels) {
            self.paged_return_with(cx, true)
        }

        fn paged_return_with(
            &self,
            cx: &mut TestAppContext,
            warm: bool,
        ) -> (String, Pixels, Pixels) {
            self.open(cx, AGENT, "a");
            let load = self.request("session/load").expect("initial load RPC");
            self.reply(cx, &load, snapshot(41..81, "41"));
            assert!(
                self.request("_querymt/session/history").is_none(),
                "tail must not fetch"
            );
            self.scroll(cx, 0, 0.);
            self.pane.update(cx, |pane, cx| pane.load_older(cx));
            cx.run_until_parked();
            self.older(cx, "41", 21..41, Some("21"));
            self.scroll(cx, 20, 17.);
            let before = self.place(cx);
            assert_eq!((&*before.0, before.1), ("user-u31", px(17.)));
            let old = self
                .pane
                .read_with(cx, |pane, _| pane.session().unwrap().downgrade());
            let _b = self.adopt(cx, conversation(AGENT, "b", 1..61));
            self.open(cx, AGENT, "b");
            assert!(old.upgrade().is_none());
            if !warm {
                self.pane.update(cx, |pane, _| pane.transcript.warm.clear());
            }
            self.back(cx);
            let load = self.request("session/load").expect("reload after eviction");
            let preview = if warm {
                "warm-transcript"
            } else {
                "transcript-wait"
            };
            self.assert_preview(cx, preview);
            self.reply(cx, &load, snapshot(61..101, "61"));
            self.assert_preview(cx, preview);
            assert!(self.pane.read_with(cx, |pane, cx| {
                let view = &pane.session().unwrap().read(cx).view;
                !view.loading
                    && view.history_more
                    && pane.transcript.row_of_item("user-u31").is_none()
            }));
            before
        }
    }

    #[gpui_kit::test]
    fn restores_a_row_outside_the_reloaded_history_window(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        let before = rig.paged_return(cx);
        rig.older(cx, "61", 51..61, Some("51"));
        rig.older(cx, "51", 41..51, Some("41"));
        rig.assert_preview(cx, "warm-transcript");
        rig.older(cx, "41", 21..41, Some("21"));
        assert_eq!(rig.place(cx), before);
        assert!(
            rig.request("_querymt/session/history").is_none(),
            "stop at the anchor"
        );
    }

    #[gpui_kit::test]
    fn cold_paged_return_keeps_one_placeholder_until_the_anchor_exists(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        let before = rig.paged_return_with(cx, false);
        rig.older(cx, "61", 41..61, Some("41"));
        rig.assert_preview(cx, "transcript-wait");
        rig.older(cx, "41", 21..41, Some("21"));
        assert_eq!(rig.place(cx), before);
        cx.update_window(rig.window, |_, window, _| {
            assert!(window.try_find("transcript-wait").is_none());
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn wheel_during_held_history_moves_the_restored_viewport_once(cx: &mut TestAppContext) {
        for (warm, region) in [(true, "warm-transcript"), (false, "transcript-wait")] {
            let rig = Rig::new(cx);
            let (row, offset, y) = rig.paged_return_with(cx, warm);
            cx.update_window(rig.window, |_, window, cx| {
                window.scroll(
                    region,
                    gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-13.))),
                    cx,
                );
            })
            .unwrap();
            assert!(
                rig.pane
                    .read_with(cx, |pane, _| pane.transcript.has_restore_wheel()),
                "wheel reached {region}"
            );
            rig.assert_preview(cx, region);
            rig.older(cx, "61", 41..61, Some("41"));
            rig.assert_preview(cx, region);
            rig.older(cx, "41", 21..41, Some("21"));
            assert_eq!(rig.place(cx), (row.clone(), offset + px(13.), y - px(13.)));
            test_window::settle(cx, rig.window);
            assert_eq!(rig.place(cx), (row, offset + px(13.), y - px(13.)));
            assert!(rig.request("_querymt/session/history").is_none());
        }
    }

    #[gpui_kit::test]
    fn late_older_page_cannot_replace_the_newly_selected_session(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        rig.paged_return(cx);
        cx.update_window(rig.window, |_, window, cx| {
            window.scroll(
                "warm-transcript",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-13.))),
                cx,
            );
        })
        .unwrap();
        let late = rig.request("_querymt/session/history").unwrap();
        let _b = rig.adopt(cx, conversation(AGENT, "b", 201..260));
        rig.open(cx, AGENT, "b");
        rig.scroll(cx, 12, 17.);
        let before = rig.place(cx);
        rig.reply(
            cx,
            &late,
            json!({"events": history_events(21..61), "history": {"complete": true}}),
        );
        assert_eq!(rig.place(cx), before);
        assert!(rig.request("_querymt/session/history").is_none());
    }

    #[gpui_kit::test]
    fn paging_restore_stops_on_exhausted_repeated_or_failed_pages(cx: &mut TestAppContext) {
        let method = "_querymt/session/history";
        let rig = Rig::new(cx);
        rig.paged_return(cx);
        rig.older(cx, "61", 41..61, Some("41"));
        // A reply with the same cursor must not trigger another request.
        rig.older(cx, "41", 35..41, Some("41"));
        assert!(rig.request(method).is_none());
        assert!(rig.pane.read_with(cx, |pane, cx| {
            pane.session()
                .unwrap()
                .read(cx)
                .view
                .history_error
                .is_some()
                && !pane.transcript.restoring_place()
                && pane.transcript.list.is_following_tail()
        }));

        let rig = Rig::new(cx);
        rig.paged_return(cx);
        rig.older(cx, "61", 41..61, None);
        assert!(rig.request(method).is_none());
        assert!(rig.pane.read_with(cx, |pane, _| {
            !pane.transcript.restoring_place() && pane.transcript.list.is_following_tail()
        }));

        let rig = Rig::new(cx);
        rig.paged_return(cx);
        let pending = rig.request(method).unwrap();
        let error = json!({"jsonrpc": "2.0", "id": pending["id"],
            "error": {"code": -32000, "message": "History changed", "data": {"code": "history_changed"}}});
        rig.rpc.handle(&error.to_string());
        test_window::settle(cx, rig.window);
        assert!(
            rig.request("session/load").is_none(),
            "do not reload in a loop"
        );
        assert!(rig.request(method).is_none());
        assert!(rig.pane.read_with(cx, |pane, cx| {
            pane.session()
                .unwrap()
                .read(cx)
                .view
                .history_error
                .is_some()
                && !pane.transcript.restoring_place()
        }));
    }

    #[gpui_kit::test]
    fn end_cancels_the_in_flight_restore(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        rig.paged_return(cx);
        cx.update_window(rig.window, |_, window, cx| {
            window.scroll(
                "warm-transcript",
                gpui_kit::ScrollDelta::Pixels(gpui_kit::point(px(0.), px(-13.))),
                cx,
            );
            rig.pane.update(cx, |pane, cx| {
                pane.page_transcript(crate::ui::keys::ListMotion::End, true, window, cx);
            });
        })
        .unwrap();
        rig.older(cx, "61", 21..61, Some("21"));
        assert!(rig.request("_querymt/session/history").is_none());
        assert!(rig.pane.read_with(cx, |pane, _| {
            pane.transcript.row_of_item("user-u31").is_some()
                && pane.transcript.list.is_following_tail()
        }));
    }

    #[gpui_kit::test]
    fn composer_and_palette_sends_cancel_automatic_restore(cx: &mut TestAppContext) {
        for palette in [false, true] {
            let rig = Rig::new(cx);
            rig.paged_return(cx);
            cx.update_window(rig.window, |_, window, cx| {
                rig.pane.update(cx, |pane, cx| {
                    if palette {
                        pane.run_slash_command(
                            "test",
                            querymt_agent_session_core::view::CommandInput::None,
                            window,
                            cx,
                        );
                    } else {
                        pane.composer
                            .prompt
                            .update(cx, |input, cx| input.set_value("New prompt", window, cx));
                        pane.send_session_prompt(window, cx);
                    }
                });
            })
            .unwrap();
            rig.older(cx, "61", 21..61, Some("21"));
            assert!(
                rig.pane
                    .read_with(cx, |pane, _| pane.transcript.list.is_following_tail()),
                "send must win over the late reply (palette={palette})"
            );
        }
    }

    #[gpui_kit::test]
    fn expanding_cancels_automatic_restore(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        rig.paged_return(cx);
        // Use the same handler as the transcript's expansion controls.
        cx.update(|cx| {
            super::super::items::toggle_expanded(&rig.pane.downgrade(), "visible-block".into(), cx)
        });
        rig.older(cx, "61", 41..61, Some("41"));
        assert!(rig.request("_querymt/session/history").is_none());
        assert!(
            rig.pane
                .read_with(cx, |pane, _| !pane.transcript.restoring_place())
        );
    }

    #[gpui_kit::test]
    fn automatic_paging_keeps_copy_response_targeting_the_visible_turn(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        rig.paged_return(cx);
        rig.older(cx, "61", 41..61, Some("41"));
        rig.older(cx, "41", 21..41, None);
        let row = rig.pane.read_with(cx, |pane, _| {
            pane.transcript.row_of_item("assistant-a45").unwrap()
        });
        rig.scroll(cx, row, 0.);
        cx.update_window(rig.window, |_, window, cx| {
            window.click("copy-assistant-a45", cx)
        })
        .unwrap();
        assert_eq!(
            cx.read_from_clipboard()
                .and_then(|item| item.text())
                .as_deref(),
            Some("Response 45")
        );
    }

    #[gpui_kit::test]
    fn local_notice_does_not_trigger_automatic_paging(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        rig.open(cx, AGENT, "a");
        let load = rig.request("session/load").unwrap();
        rig.reply(cx, &load, snapshot(21..41, "21"));
        let a = rig
            .pane
            .read_with(cx, |pane, _| pane.session().unwrap().clone());
        a.update(cx, |a, cx| {
            a.view.push_notice("Local notice", false);
            append(&mut a.view, 41..61);
            cx.notify();
        });
        test_window::settle(cx, rig.window);
        let (notice, next) = rig.pane.read_with(cx, |pane, _| {
            (
                pane.transcript.row_of_item("notice-1").unwrap(),
                pane.transcript.row_of_item("user-u41").unwrap(),
            )
        });
        rig.scroll(cx, notice, 4.);
        let y = rig.pane.read_with(cx, |pane, _| {
            pane.transcript.list.bounds_for_item(next).unwrap().origin.y
        });
        let _b = rig.adopt(cx, conversation(AGENT, "b", 1..61));
        rig.open(cx, AGENT, "b");
        drop(a);
        rig.back(cx);
        let load = rig.request("session/load").unwrap();
        rig.reply(cx, &load, snapshot(21..62, "21"));
        assert!(
            rig.request("_querymt/session/history").is_none(),
            "notice is local, not a journal row"
        );
        assert_eq!(
            rig.pane.read_with(cx, |pane, _| {
                let row = pane.transcript.row_of_item("user-u41").unwrap();
                pane.transcript.list.bounds_for_item(row).unwrap().origin.y
            }),
            y
        );
    }

    #[gpui_kit::test]
    fn switching_sessions_restores_the_same_pixels(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        let a = rig.adopt(cx, conversation(AGENT, "a", 8..60));
        let _b = rig.adopt(cx, conversation(AGENT, "b", 0..60));
        rig.open(cx, AGENT, "a");
        rig.scroll(cx, 12, 17.);
        let before = rig.place(cx);
        assert_eq!(before.1, px(17.));
        rig.open(cx, AGENT, "b");
        // Prepend older history and append a new message while A is not shown.
        a.update(cx, |a, _| a.view = conversation(AGENT, "a", 0..61));
        rig.back(cx);
        assert_eq!(rig.place(cx), before);
        rig.open(cx, AGENT, "b");
        rig.open(cx, AGENT, "a");
        assert_eq!(rig.place(cx), before);
    }

    #[gpui_kit::test]
    fn switching_with_a_btw_answer_preserves_scroll_and_undo(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        let mut a = conversation(AGENT, "a", 0..60);
        a.state_update(&json!({"sessionId": "a", "state": "running", "runId": "last-run"}));
        a.session_update(&json!({"sessionId": "a", "update": {
            "sessionUpdate": "user_message_chunk", "messageId": "last-user",
            "content": {"type": "text", "text": "Last actual turn"},
            "_meta": {"querymt": {"runId": "last-run"}}
        }}));
        a.state_update(&json!({"sessionId": "a", "state": "idle", "runId": "last-run", "stopReason": "end_turn"}));
        let a = rig.adopt(cx, a);
        let _b = rig.adopt(cx, conversation(AGENT, "b", 0..60));
        rig.open(cx, AGENT, "a");
        let mapping = a.read_with(cx, |a, _| {
            assert_eq!(a.view.undo_target().as_deref(), Some("last-user"));
            a.view.undo_rows()
        });
        let count = rig
            .pane
            .read_with(cx, |pane, _| pane.transcript.list.item_count());
        let key = crate::session::open::SessionKey::new(AGENT, "a");
        rig.store.update(cx, |store, cx| {
            store.edit_draft(&key, |draft| draft.text = "/btw Just here".into(), cx);
            store.send_btw(&key, cx);
        });
        cx.run_until_parked();
        let ask = std::iter::from_fn(|| rig.requests.try_recv().ok())
            .map(|wire| serde_json::from_str::<serde_json::Value>(&wire).unwrap())
            .find(|request| request["method"] == "_querymt/session/btw")
            .expect("the side question is sent");
        rig.rpc
            .handle(&json!({"id":ask["id"],"result":ask["params"]}).to_string());
        test_window::settle(cx, rig.window);
        let stamp = rig.pane.read_with(cx, |pane, _| {
            assert_eq!(pane.transcript.list.item_count(), count + 1);
            pane.transcript
                .btw_stamp
                .clone()
                .expect("the auxiliary row is present")
        });
        rig.scroll(cx, 12, 17.);
        let before = rig.place(cx);
        assert_eq!(before.1, px(17.));
        rig.open(cx, AGENT, "b");
        rig.pane
            .read_with(cx, |pane, _| assert!(pane.transcript.btw_stamp.is_none()));
        rig.open(cx, AGENT, "a");
        assert_eq!(rig.place(cx), before);
        rig.pane.read_with(cx, |pane, _| {
            assert_eq!(pane.transcript.btw_stamp.as_ref(), Some(&stamp));
            assert_eq!(pane.transcript.list.item_count(), count + 1);
        });
        a.read_with(cx, |a, _| {
            assert_eq!(a.view.undo_rows(), mapping);
            assert_eq!(a.view.undo_target().as_deref(), Some("last-user"));
        });
    }

    #[gpui_kit::test]
    fn sidebar_and_session_links_restore_the_place(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        let _a = rig.adopt(cx, conversation(AGENT, "a", 0..60));
        let _b = rig.adopt(cx, conversation(AGENT, "b", 0..60));
        rig.store.update(cx, |store, cx| {
            let catalog = &mut store.runtime_mut_for_test(AGENT).catalog;
            catalog.sessions_loaded = true;
            catalog.sessions = ["a", "b"]
                .map(|id| SessionSummary {
                    agent_id: AGENT.into(),
                    id: id.into(),
                    title: id.into(),
                    cwd: "/w".into(),
                    updated_at: "2026-01-01T00:00:00Z".into(),
                    root: true,
                    open: true,
                    lifecycle_known: true,
                    ..Default::default()
                })
                .into();
            cx.notify();
        });
        rig.open(cx, AGENT, "a");
        rig.scroll(cx, 12, 17.);
        let before = rig.place(cx);
        rig.pane.update(cx, |pane, cx| pane.open_reference("b", cx));
        test_window::settle(cx, rig.window);
        assert_eq!(
            rig.pane
                .read_with(cx, |pane, cx| pane.key(cx).unwrap().session.to_string()),
            "b"
        );
        rig.pane.update(cx, |pane, cx| pane.go_back(cx));
        test_window::settle(cx, rig.window);
        assert_eq!(rig.place(cx), before);
        for session in ["b", "a"] {
            let id = crate::ui::kit::keyed("open-session", session);
            cx.update_window(rig.window, |_, window, cx| window.click(id, cx))
                .unwrap();
            test_window::settle(cx, rig.window);
            assert_eq!(
                rig.pane
                    .read_with(cx, |pane, cx| pane.key(cx).unwrap().session.to_string()),
                session
            );
        }
        assert_eq!(rig.place(cx), before);
    }

    #[gpui_kit::test]
    fn returning_to_the_tail_follows_and_missing_rows_fall_back_to_it(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        let a = rig.adopt(cx, conversation(AGENT, "a", 0..60));
        let _b = rig.adopt(cx, conversation(AGENT, "b", 0..60));
        let latest = |cx: &mut TestAppContext| {
            rig.pane.read_with(cx, |pane, _| {
                let transcript = &pane.transcript;
                assert!(transcript.list.is_following_tail());
                assert!(
                    transcript
                        .list
                        .bounds_for_item(transcript.keys.len() - 1)
                        .is_some()
                );
                transcript.keys.last().unwrap().clone()
            })
        };
        rig.open(cx, AGENT, "a");
        assert_eq!(latest(cx), "user-u59");
        rig.open(cx, AGENT, "b");
        a.update(cx, |a, _| append(&mut a.view, 60..66));
        rig.open(cx, AGENT, "a");
        assert_eq!(latest(cx), "user-u65");
        a.update(cx, |a, cx| {
            append(&mut a.view, 66..67);
            cx.notify();
        });
        test_window::settle(cx, rig.window);
        assert_eq!(latest(cx), "user-u66");
        rig.scroll(cx, 10, 17.);
        rig.open(cx, AGENT, "b");
        a.update(cx, |a, _| a.view = conversation(AGENT, "a", 20..67));
        rig.open(cx, AGENT, "a");
        assert_eq!(latest(cx), "user-u66");
    }

    #[gpui_kit::test]
    fn settings_and_back_keep_the_mounted_sessions_place(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        let a = rig.adopt(cx, conversation(AGENT, "a", 9..60));
        rig.open(cx, AGENT, "a");
        rig.scroll(cx, 12, 17.);
        let before = rig.place(cx);
        rig.update(cx, |app, _, cx| app.go(Page::Settings, cx));
        assert_eq!(rig.app.read_with(cx, |app, _| app.page), Page::Settings);
        a.update(cx, |a, cx| {
            a.view.history_page(
                &json!({"events": history_events(1..9), "history": {"complete": true}}),
            );
            append(&mut a.view, 60..61);
            cx.notify();
        });
        rig.back(cx);
        assert_eq!(rig.app.read_with(cx, |app, _| app.page), Page::Session);
        assert_eq!(rig.place(cx), before);
    }

    #[gpui_kit::test]
    fn returning_from_another_page_can_wait_for_a_cleared_session(cx: &mut TestAppContext) {
        let rig = Rig::new(cx);
        let a = rig.adopt(cx, conversation(AGENT, "a", 0..60));
        rig.open(cx, AGENT, "a");
        rig.scroll(cx, 12, 17.);
        let before = rig.place(cx);
        rig.update(cx, |app, _, cx| app.go(Page::Start, cx));
        let old = a.downgrade();
        drop(a);
        // Starting from the Start page clears the pane before the agent replies.
        rig.update(cx, |app, window, cx| {
            app.start
                .cwd
                .update(cx, |input, cx| input.set_value("/w", window, cx));
            app.start
                .prompt
                .update(cx, |input, cx| input.set_value("New session", window, cx));
            app.start_session(window, cx);
        });
        assert!(rig.pane.read_with(cx, |pane, _| pane.session().is_none()));
        assert!(old.upgrade().is_none());
        rig.back(cx);
        assert_eq!(rig.app.read_with(cx, |app, _| app.page), Page::Session);
        let loading = rig
            .pane
            .read_with(cx, |pane, _| pane.session().unwrap().clone());
        assert!(loading.read_with(cx, |o, _| o.view.loading && o.view.items.is_empty()));
        loading.update(cx, |o, cx| {
            o.view = conversation(AGENT, "a", 0..61);
            cx.notify();
        });
        test_window::settle(cx, rig.window);
        assert_eq!(rig.place(cx), before);
    }
}
