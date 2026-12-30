use super::{humanize_tool_name, is_read, is_shell, link_ranges, tool_label, workspace_relative};
use crate::session::ToolCall;

mod more_lines_tests {
    use crate::ui::session_view::clipped;

    #[test]
    fn clipped_keeps_the_first_lines() {
        let text = "a\nb\nc\nd\n";
        assert_eq!(clipped(text, 2), "a\nb");
        assert_eq!(clipped(text, 4), "a\nb\nc\nd");
        assert_eq!(clipped(text, usize::MAX), "a\nb\nc\nd");
        assert_eq!(clipped("one", 1), "one");
    }
}

mod delegate_pill_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::assets::IconName;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use crate::session::SessionView;
    use crate::ui::session_pane::{SessionPane, open_pane_for_test};
    use crate::ui::session_view::{PillState, QUEUED_PILL_TIP};

    /// A session with one delegate call `t1` to `coder` whose delegation shows
    /// `stage` (`None`: the agent reports no stage), with no child session.
    fn delegating(stage: Option<&str>) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "delegate");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "split the work" } }),
        );
        view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": "delegate", "status": "completed",
            "rawInput": { "target_agent_id": "coder", "objective": "fix the build" } }));
        if let Some(stage) = stage {
            view.apply(
                &json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
                "_meta": { "querymt": { "delegation": {
                    "delegationId": "d1", "stage": stage } } } }),
            );
        }
        // A running turn shows its tool rows.
        view.phase = "running".into();
        view
    }

    fn call_of(view: &SessionView) -> std::sync::Arc<crate::session::ToolCall> {
        view.items
            .iter()
            .filter_map(|item| match &item.kind {
                crate::session::ItemKind::Work(entries) => Some(entries),
                _ => None,
            })
            .flatten()
            .find_map(|entry| match entry {
                crate::session::WorkEntry::Tool(call) => Some(call.clone()),
                _ => None,
            })
            .expect("the delegate call")
    }

    fn open(
        cx: &mut gpui_kit::TestAppContext,
        view: SessionView,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, pane) =
            open_pane_for_test(cx, crate::store::automations::schedule_ui_fixture(), view);
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    fn shown(
        pane: &gpui_kit::Entity<SessionPane>,
        cx: &mut gpui_kit::TestAppContext,
    ) -> Option<String> {
        cx.update(|cx| {
            pane.read(cx)
                .current_ref(cx)
                .map(|r| format!("{:?}", r.key))
        })
    }

    // desktop-delegation-status / Queued delegation shows a queued pill
    #[test]
    fn queued_delegation_shows_a_queued_pill_text_and_tooltip() {
        let call = call_of(&delegating(Some("queued")));
        let state = PillState::of(&call);
        assert_eq!(state, PillState::Queued);
        let (icon, text) = state.mark("coder");
        assert!(matches!(icon, IconName::Clock));
        assert_eq!(text, "coder · queued");
        let tip = state.tip().expect("a queued pill explains itself");
        assert_eq!(tip, QUEUED_PILL_TIP);
        assert!(tip.contains("[agent.delegation] max_parallel"), "{tip}");
    }

    #[gpui_kit::test]
    fn queued_delegation_shows_a_queued_pill(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, delegating(Some("queued")));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("delegate-pill-t1").is_some(),
            "the pill shows"
        );
    }

    // desktop-delegation-status / Executing delegation without a child shows starting
    #[test]
    fn executing_delegation_without_a_child_shows_starting() {
        let call = call_of(&delegating(Some("executing")));
        let state = PillState::of(&call);
        assert_eq!(state, PillState::Starting);
        let (icon, text) = state.mark("coder");
        assert!(matches!(icon, IconName::Hourglass));
        assert_eq!(text, "coder · starting");
        assert_eq!(state.tip(), None, "no link and nothing to explain");
    }

    #[test]
    fn pills_without_a_stage_or_with_a_child_keep_their_look() {
        let inert = call_of(&delegating(None));
        assert_eq!(PillState::of(&inert), PillState::Inert);
        let (icon, text) = PillState::Inert.mark("coder");
        assert!(matches!(icon, IconName::ArrowUpRight));
        assert_eq!(text, "coder");

        let mut linked = delegating(Some("queued"));
        linked.apply(
            &json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "content": [{ "type": "session", "sessionId": "c1" }] }),
        );
        let call = call_of(&linked);
        assert_eq!(PillState::of(&call), PillState::Linked);
        assert_eq!(PillState::Linked.mark("coder").1, "coder");
        assert_eq!(PillState::Linked.tip(), None);
    }

    // desktop-delegation-status / Queued pill of a cancelled delegation
    #[test]
    fn queued_pill_of_a_cancelled_delegation() {
        let mut view = delegating(Some("queued"));
        assert_eq!(PillState::of(&call_of(&view)), PillState::Queued);

        view.apply(
            &json!({ "sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "_meta": { "querymt": { "delegation": {
                "delegationId": "d1", "stage": null } } } }),
        );

        let call = call_of(&view);
        assert_eq!(call.delegation_stage, None);
        let state = PillState::of(&call);
        assert_eq!(state, PillState::Inert);
        let (icon, text) = state.mark("coder");
        assert!(matches!(icon, IconName::ArrowUpRight));
        assert_eq!(text, "coder", "no `queued` any more");
        assert_eq!(state.tip(), None, "no tooltip");
    }

    // desktop-delegation-status / Clicking a queued pill does not toggle the card
    #[gpui_kit::test]
    fn clicking_a_queued_pill_does_not_toggle_the_card(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, delegating(Some("queued")));
        let before = shown(&pane, cx);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let pill = vcx
            .debug_bounds("delegate-pill-t1")
            .expect("the pill shows");
        vcx.simulate_click(pill.center(), gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        drop(vcx);

        assert!(
            cx.update(|cx| !pane.read(cx).items.expanded.contains("t1")),
            "the card stays collapsed"
        );
        assert_eq!(shown(&pane, cx), before, "the shown session is unchanged");
    }

    // desktop-delegation-status / Clicking the header row still toggles the card
    #[gpui_kit::test]
    fn clicking_the_header_row_still_toggles_the_card(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, delegating(Some("queued")));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let row = vcx.debug_bounds("tool-row-t1").expect("the row shows");
        let pill = vcx
            .debug_bounds("delegate-pill-t1")
            .expect("the pill shows");
        // On the row, away from the pill: on its icon at the left edge.
        let spot = gpui_kit::point(row.origin.x + gpui_kit::px(10.), row.center().y);
        assert!(!pill.contains(&spot), "the spot is outside the pill");
        vcx.simulate_click(spot, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        drop(vcx);

        assert!(
            cx.update(|cx| pane.read(cx).items.expanded.contains("t1")),
            "the card expands"
        );
    }
}

mod diff_card_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::component::diff::DiffMode;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::json;

    use crate::session::SessionView;
    use crate::ui::session_pane::open_pane_with_density_for_test;
    use crate::ui::session_view::{Density, SessionPane};

    /// A session with the tool calls `calls`, as ACP `tool_call` updates.
    fn open(
        cx: &mut gpui_kit::TestAppContext,
        calls: Vec<serde_json::Value>,
        density: Density,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut view = SessionView::new("test-agent", "s", "/w", "diffs");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "edit" } }),
        );
        for call in calls {
            view.apply(&call);
        }
        // A running turn shows its tool rows.
        view.phase = "running".into();
        let (handle, pane) = open_pane_with_density_for_test(
            cx,
            crate::store::automations::schedule_ui_fixture(),
            view,
            density,
        );
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    fn expand(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        id: &str,
    ) {
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.items.expanded.insert(id.into());
                cx.notify();
            });
            window.refresh();
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn edit(id: &str, files: &[(&str, &str, &str)]) -> serde_json::Value {
        json!({ "sessionUpdate": "tool_call", "toolCallId": id, "title": "edit",
            "kind": "edit", "status": "completed",
            "content": files.iter().map(|(path, old, new)|
                json!({ "type": "diff", "path": path, "oldText": old, "newText": new }))
                .collect::<Vec<_>>() })
    }

    // desktop-diff-view / Edit card is coloured
    #[gpui_kit::test]
    fn edit_card_is_coloured(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit(
                "e1",
                &[("src/lib.rs", "let total = 1;\n", "let count = 1;\n")],
            )],
            Density::Comfortable,
        );
        cx.update(|cx| assert!(pane.read(cx).items.diff_cards.is_empty(), "made on expand"));
        expand(cx, handle, &pane, "e1");
        cx.update(|cx| {
            let pane = pane.read(cx);
            let card = pane
                .items
                .diff_cards
                .get("e1")
                .expect("the expanded card's viewer");
            let state = card.state.read(cx);
            // Rust colours from the path, through the app's highlighter, and
            // word emphasis on the renamed identifier.
            assert_eq!(state.files()[0].language().as_ref(), "rs");
            assert_eq!(
                state.inline_unit(),
                Some(gpui_kit::component::diff::DiffInlineUnit::Word)
            );
            assert_eq!((card.added, card.removed), (1, 1));
        });
        // Collapsing the card drops its viewer.
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.items.expanded.clear();
                cx.notify();
            });
            window.refresh();
            window.render_frame(cx);
        })
        .unwrap();
        cx.update(|cx| assert!(pane.read(cx).items.diff_cards.is_empty()));
    }

    // desktop-diff-view / Multi-file edit card
    #[gpui_kit::test]
    fn multi_file_edit_card(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit(
                "m1",
                &[("src/a.rs", "a\n", "b\n"), ("src/b.rs", "c\n", "d\n")],
            )],
            Density::Comfortable,
        );
        expand(cx, handle, &pane, "m1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("diff-header-src/a.rs").is_some(),
            "a.rs header"
        );
        assert!(
            vcx.debug_bounds("diff-header-src/b.rs").is_some(),
            "b.rs header"
        );
        // Two one-line files: far shorter than the diff block.
        let body = vcx.debug_bounds("diff-card-m1").expect("the card's diff");
        let max = vcx.update(|_, cx| block_max(Density::Comfortable, cx));
        assert!(body.size.height > gpui_kit::px(0.));
        assert!(body.size.height < max / 2., "{:?}", body.size.height);
    }

    // desktop-diff-view / Short edit card fits its diff (with file headers)
    #[gpui_kit::test]
    fn multi_file_edit_card_fits_its_diff(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit(
                "m1",
                &[("src/a.rs", "a\n", "b\n"), ("src/b.rs", "c\n", "d\n")],
            )],
            Density::Comfortable,
        );
        let (body, line) = card_and_line(cx, handle, &pane, "m1", "f1", 1, 1);
        let line = line.expect("the last file's line is drawn");
        let gap = f32::from(body.bottom() - line.bottom()).abs();
        assert!(gap < 2., "{gap}px between the last line and the card's end");
    }

    /// Tallest a card's diff grows at `density`.
    fn block_max(density: Density, cx: &gpui_kit::App) -> gpui_kit::Pixels {
        crate::ui::session_view::kit::mono_px_at(
            crate::ui::session_view::kit::mono_scale(cx),
            density.diff_block_h(),
        )
    }

    /// Expand the edit card `id` with markers on the modified lines
    /// 1..=`lines` of `path`, and return the card's diff and the bounds of
    /// its line `last`.
    fn card_and_line(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        id: &str,
        path: &str,
        lines: usize,
        last: usize,
    ) -> (
        gpui_kit::Bounds<gpui_kit::Pixels>,
        Option<gpui_kit::Bounds<gpui_kit::Pixels>>,
    ) {
        crate::ui::diff_view::probe::LINES.with(|l| *l.borrow_mut() = Some((path.into(), lines)));
        expand(cx, handle, pane, id);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // `debug_bounds` takes static selectors; a test leaks these few.
        let body = vcx
            .debug_bounds(format!("diff-card-{id}").leak())
            .expect("the card's diff");
        let line = vcx.debug_bounds(format!("diff-line-{last}").leak());
        (body, line)
    }

    // desktop-diff-view / Short edit card fits its diff
    #[gpui_kit::test]
    fn short_edit_card_fits_its_diff(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "a\nb\nc\n", "a\nB\nc\n")])],
            Density::Comfortable,
        );
        let (body, line) = card_and_line(cx, handle, &pane, "e1", "f0", 3, 3);
        let line = line.expect("the last line is drawn");
        // The diff ends with its last line: no empty space under it.
        let gap = f32::from(body.bottom() - line.bottom()).abs();
        assert!(gap < 1., "{gap}px between the last line and the card's end");
        let max = cx.update(|cx| block_max(Density::Comfortable, cx));
        assert!(body.size.height < max);
    }

    // desktop-diff-view / Wide edit card keeps its last line clear of the
    // scrollbar
    #[gpui_kit::test]
    fn wide_edit_card_leaves_room_for_the_scrollbar(cx: &mut gpui_kit::TestAppContext) {
        let wide = format!("let x = \"{}\";\n", "w".repeat(400));
        let (handle, pane) = open(
            cx,
            vec![edit(
                "e1",
                &[("src/lib.rs", "a\nb\nc\n", &format!("a\n{wide}c\n"))],
            )],
            Density::Comfortable,
        );
        let (body, line) = card_and_line(cx, handle, &pane, "e1", "f0", 3, 3);
        let line = line.expect("the last line is drawn");
        // The kit's horizontal scrollbar lies over the bottom of the viewer:
        // the last line ends right above it.
        let bar = gpui_kit::component::scroll::Scrollbar::width();
        let gap = f32::from(body.bottom() - line.bottom() - bar).abs();
        assert!(
            gap < 1.,
            "{gap}px off the scrollbar's room under the last line"
        );
    }

    // desktop-diff-view / Long edit card scrolls in the diff block
    #[gpui_kit::test]
    fn long_edit_card_is_capped(cx: &mut gpui_kit::TestAppContext) {
        let old: String = (0..200).map(|n| format!("old {n}\n")).collect();
        let new: String = (0..200).map(|n| format!("new {n}\n")).collect();
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", &old, &new)])],
            Density::Comfortable,
        );
        let (body, line) = card_and_line(cx, handle, &pane, "e1", "f0", 200, 200);
        let max = cx.update(|cx| block_max(Density::Comfortable, cx));
        assert_eq!(body.size.height, max);
        assert!(
            line.is_none(),
            "the last line is below the block, not drawn"
        );
    }

    /// Height of the expanded edit card `id`'s viewer, after `frames` frames.
    fn diff_card_height(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        id: &str,
    ) -> gpui_kit::Pixels {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            for _ in 0..3 {
                window.render_frame(cx);
            }
        })
        .unwrap();
        cx.run_until_parked();
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // `debug_bounds` takes static selectors; a test leaks these few.
        vcx.debug_bounds(format!("diff-card-{id}").leak())
            .expect("the edit card's viewer is drawn")
            .size
            .height
    }

    fn toggle_wrap(
        cx: &mut gpui_kit::TestAppContext,
        pane: &gpui_kit::Entity<SessionPane>,
        id: &str,
    ) {
        cx.update(|cx| {
            pane.update(cx, |pane, cx| {
                let key = crate::ui::session_view::tool_cards::wrap_key(id);
                if !pane.items.expanded.remove(&key) {
                    pane.items.expanded.insert(key);
                }
                cx.notify();
            })
        });
    }

    /// With `layout` and wrapping on, the height of the card of one added
    /// long line, and the height of the row the kit laid that line out in:
    /// the card is that row and the hunk's bar, nothing more or less.
    fn wrapped_card(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        layout: crate::store::DiffLayout,
    ) -> (f32, f32) {
        use gpui_kit::test::TestWindowExt as _;
        cx.update(|cx| {
            let store = pane.read(cx).store.clone();
            store.update(cx, |s, cx| {
                s.update_prefs(|p| p.diff_layout = Some(layout), cx)
            });
        });
        expand(cx, handle, pane, "e1");
        toggle_wrap(cx, pane, "e1");
        let card = f32::from(diff_card_height(cx, handle, "e1"));
        let row = cx
            .update_window(handle, |_, window, _| {
                // The tallest text cell: the taller side of the pair.
                window
                    .find_all("source")
                    .iter()
                    .map(|s| f32::from(s.bounds().size.height))
                    .fold(0., f32::max)
            })
            .unwrap();
        (card, row)
    }

    // desktop-diff-view / Edit card wraps long lines on request
    #[gpui_kit::test]
    fn a_wrapped_edit_card_is_as_tall_as_its_wrapped_rows(cx: &mut gpui_kit::TestAppContext) {
        let long = "word ".repeat(80);
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "", &format!("{long}\n"))])],
            Density::Comfortable,
        );
        let max = f32::from(cx.update(|cx| block_max(Density::Comfortable, cx)));
        let code = cx.update(|cx| f32::from(gpui_kit::component::Theme::global(cx).mono_font_size));
        let (card, row) = wrapped_card(cx, handle, &pane, crate::store::DiffLayout::Unified);
        let bar = 16. * 1.5;
        assert!(row > 2. * code * 1.6, "the line wraps: its row is {row}px");
        assert!(card < max, "{card}px, block {max}px");
        assert!(
            (card - (row + bar)).abs() < 1.5,
            "{card}px for a {row}px row and a {bar}px bar"
        );
    }

    // desktop-diff-view / Edit card wraps long lines on request (split)
    #[gpui_kit::test]
    fn a_wrapped_split_edit_card_is_as_tall_as_its_wrapped_rows(cx: &mut gpui_kit::TestAppContext) {
        let long = "word ".repeat(80);
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "x\n", &format!("{long}\n"))])],
            Density::Comfortable,
        );
        let (card, row) = wrapped_card(cx, handle, &pane, crate::store::DiffLayout::Split);
        let bar = 16. * 1.5;
        assert!(
            (card - (row + bar)).abs() < 1.5,
            "{card}px for a {row}px row and a {bar}px bar"
        );
    }

    // A long wrapped diff stops at the block and scrolls in it.
    #[gpui_kit::test]
    fn a_long_wrapped_edit_card_stops_at_the_block(cx: &mut gpui_kit::TestAppContext) {
        let long = "word ".repeat(80);
        let new: String = (0..60).map(|n| format!("{n} {long}\n")).collect();
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "x\n", &new)])],
            Density::Comfortable,
        );
        expand(cx, handle, &pane, "e1");
        toggle_wrap(cx, &pane, "e1");
        let max = cx.update(|cx| block_max(Density::Comfortable, cx));
        assert_eq!(diff_card_height(cx, handle, "e1"), max);
    }

    // desktop-diff-view / Edit card wraps long lines on request
    #[gpui_kit::test]
    fn wrapping_an_edit_card_with_short_lines_keeps_its_height(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "a\nb\n", "a\nc\n")])],
            Density::Comfortable,
        );
        expand(cx, handle, &pane, "e1");
        let unwrapped = diff_card_height(cx, handle, "e1");
        toggle_wrap(cx, &pane, "e1");
        assert_eq!(diff_card_height(cx, handle, "e1"), unwrapped);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("diff-footer").is_some(), "the footer");
    }

    // appearance / Code size: an edit card's code grows with the interface
    // size, like the other tool cards
    #[gpui_kit::test]
    fn edit_card_code_follows_the_interface_size(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "a\nb\nc\n", "a\nB\nc\n")])],
            Density::Comfortable,
        );
        crate::ui::diff_view::probe::LINES.with(|l| *l.borrow_mut() = Some(("f0".into(), 3)));
        expand(cx, handle, &pane, "e1");
        let at_16 = diff_card_height(cx, handle, "e1");
        for rem in [12., 24., 32.] {
            cx.update(|cx| {
                gpui_kit::component::Theme::update(cx, |t| t.font_size = gpui_kit::px(rem))
            });
            let height = f32::from(diff_card_height(cx, handle, "e1"));
            // Rows are whole device pixels, so each may be half of one off.
            let wanted = f32::from(at_16) * rem / 16.;
            assert!(
                (height - wanted).abs() < 3.,
                "interface {rem}: {height}, not {wanted}"
            );
        }
        // The rows are 1.6 times the code at this interface size.
        let code = cx.update(|cx| f32::from(crate::ui::kit::mono_px(cx, 13.)));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let (first, last) = (
            vcx.debug_bounds("diff-line-1").expect("first line"),
            vcx.debug_bounds("diff-line-3").expect("last line"),
        );
        let row = f32::from(last.bottom() - first.top()) / 4.;
        assert!(
            (row - code * 1.6).abs() < 1.,
            "a row is {row}px at code size {code}"
        );
    }

    // desktop-diff-view / Switch to split (an edit card fits the new layout)
    #[gpui_kit::test]
    fn split_layout_refits_the_card(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            vec![edit("e1", &[("src/lib.rs", "a\nb\nc\n", "a\nB\nc\n")])],
            Density::Comfortable,
        );
        let (unified, _) = card_and_line(cx, handle, &pane, "e1", "f0", 3, 3);
        cx.update(|cx| {
            let store = pane.read(cx).store.clone();
            store.update(cx, |s, cx| {
                s.update_prefs(
                    |p| p.diff_layout = Some(crate::store::DiffLayout::Split),
                    cx,
                )
            });
        });
        let (split, line) = card_and_line(cx, handle, &pane, "e1", "f0", 3, 3);
        // Split pairs the changed line: one row fewer, and still no gap.
        assert!(split.size.height < unified.size.height);
        let line = line.expect("the last line is drawn");
        let gap = f32::from(split.bottom() - line.bottom()).abs();
        assert!(gap < 1., "{gap}px between the last line and the card's end");
    }

    // desktop-diff-view / Layout (cards follow it; compact stays unified)
    #[gpui_kit::test]
    fn cards_follow_the_layout_but_compact_stays_unified(cx: &mut gpui_kit::TestAppContext) {
        for (density, mode) in [
            (Density::Comfortable, DiffMode::Split),
            (Density::Compact, DiffMode::Unified),
        ] {
            let (handle, pane) = open(cx, vec![edit("e1", &[("a.rs", "a\n", "b\n")])], density);
            cx.update(|cx| {
                let store = pane.read(cx).store.clone();
                store.update(cx, |s, cx| {
                    s.update_prefs(
                        |p| p.diff_layout = Some(crate::store::DiffLayout::Split),
                        cx,
                    )
                });
            });
            expand(cx, handle, &pane, "e1");
            cx.update(|cx| {
                let card = pane
                    .read(cx)
                    .items
                    .diff_cards
                    .get("e1")
                    .unwrap()
                    .state
                    .clone();
                assert_eq!(card.read(cx).mode(), mode);
            });
        }
    }
}

mod tool_card_tests {
    use gpui_kit::AppContext as _;
    use gpui_kit::test::TestWindowExt as _;
    use serde_json::{Value, json};

    use crate::session::SessionView;
    use crate::session::result_view::ResultView;
    use crate::ui::session_pane::{SessionPane, open_pane_for_test};

    /// A session with one completed tool call `t1`.
    fn with_call(title: &str, kind: &str, status: &str, input: Value, output: &str) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "cards");
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": { "type": "text", "text": "go" } }),
        );
        view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t1",
            "title": title, "kind": kind, "status": status, "rawInput": input,
            "content": [{ "type": "content", "content": { "type": "text", "text": output } }] }));
        // A running turn shows its work group open.
        view.phase = "running".into();
        view
    }

    fn open(
        cx: &mut gpui_kit::TestAppContext,
        view: SessionView,
    ) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let (handle, pane) =
            open_pane_for_test(cx, crate::store::automations::schedule_ui_fixture(), view);
        cx.update_window(handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        (handle, pane)
    }

    fn expand(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        pane: &gpui_kit::Entity<SessionPane>,
        key: &str,
    ) {
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, cx| {
                pane.items.expanded.insert(key.to_owned());
                cx.notify();
            });
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
    }

    // A failed call of a tool without its own card keeps the generic card's
    // order, the arguments then the error, whose lines carry the stderr
    // gutter; collapsed, its row shows a line of the error. As text or as
    // the shell's envelope alike.
    #[gpui_kit::test]
    fn failed_generic_call_keeps_its_order(cx: &mut gpui_kit::TestAppContext) {
        for output in [
            "rate limited",
            r#"{"exit_code": 1, "stdout": "", "stderr": "rate limited"}"#,
        ] {
            let view = with_call("mcp_x_get", "other", "failed", json!({"id": "x"}), output);
            let (handle, pane) = open(cx, view);
            {
                let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
                assert!(vcx.debug_bounds("tool-preview-t1").is_some(), "{output}");
            }
            expand(cx, handle, &pane, "t1");
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            let args = vcx.debug_bounds("tool-args").expect("the parameters");
            let error = vcx.debug_bounds("tool-result").expect("the error");
            assert!(args.origin.y < error.origin.y, "parameters first");
            assert!(vcx.debug_bounds("tool-error-gutter").is_some(), "{output}");
        }
    }

    // A tool other than the shell whose result is the shell's envelope
    // (`{stdout, stderr, exit_code}`): the envelope as it came, as JSON.
    #[gpui_kit::test]
    fn envelope_result_of_another_tool_is_raw(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "mcp_ci_run",
            "other",
            "completed",
            json!({"job": "test"}),
            r#"{"exit_code": 0, "stdout": "built", "stderr": "warning: x"}"#,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-args").is_some());
        assert!(vcx.debug_bounds("tool-result").is_some());
        assert!(
            vcx.debug_bounds("shell-line-stdout").is_none(),
            "not the shell card"
        );
    }

    // A JSON result of a tool without its own card: a card attached to its
    // row like the tools with their own, headed by the arguments; its row
    // tells the result's size, and Copy takes the result as it came.
    #[gpui_kit::test]
    fn generic_json_result_is_an_attached_card(cx: &mut gpui_kit::TestAppContext) {
        let output = r#"{"ok": true, "count": 3}"#;
        let view = with_call(
            "mcp_x_status",
            "other",
            "completed",
            json!({"job": "build", "retries": 2}),
            output,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-card-t1").is_some(),
            "attached to its row"
        );
        assert!(vcx.debug_bounds("tool-meta-t1").is_some());
        let args = vcx.debug_bounds("tool-args").expect("the parameters");
        let result = vcx.debug_bounds("tool-result").expect("the result");
        assert!(args.origin.y < result.origin.y, "parameters first");
        let copy = vcx.debug_bounds("tool-copy").expect("the copy button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some(output));
    }

    // desktop-tool-results / Two files with matches and context
    #[gpui_kit::test]
    fn search_hits_render_grouped(cx: &mut gpui_kit::TestAppContext) {
        let text =
            "src/a.rs\n10-fn f() {\n11:    foo();\n12-}\n\nsrc/b.rs\n3:foo\n(2 files, 2 matches)";
        let view = with_call(
            "Search text",
            "search",
            "completed",
            json!({"pattern": "foo", "fixed_strings": true}),
            text,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("search-hits").is_some());
        assert!(vcx.debug_bounds("search-file-0").is_some());
        assert!(vcx.debug_bounds("search-file-1").is_some());
        let summary = vcx.debug_bounds("search-summary").expect("the summary");
        // No heading: the row names the pattern and the path; the options
        // are words in the footer.
        assert!(vcx.debug_bounds("search-pattern").is_none());
        assert!(vcx.debug_bounds("search-options").is_none());
        let hits = vcx.debug_bounds("search-hits").expect("the hits");
        assert!(
            summary.origin.y > hits.origin.y,
            "the footer under the hits"
        );
        let copy = vcx
            .debug_bounds("search-copy-pattern")
            .expect("Copy pattern in the footer");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("foo"));
    }

    // What a search asked for besides its row's pattern and path, as words.
    #[test]
    fn search_options_are_words_without_the_pattern_or_path() {
        let view = with_call(
            "Search text",
            "search",
            "completed",
            json!({ "pattern": "zoom|scale", "path": "web/ui/src/a.ts",
                "case_insensitive": true, "before_context": 2, "after_context": 2,
                "max_results": 15 }),
            "src/a.ts\n3:zoom\n(1 file, 1 match)",
        );
        let c = view
            .items
            .iter()
            .find_map(|item| match &item.kind {
                crate::ui::session_view::ItemKind::Work(entries) => {
                    entries.iter().find_map(|e| match e {
                        crate::ui::session_view::WorkEntry::Tool(call) => Some(call.clone()),
                        _ => None,
                    })
                }
                _ => None,
            })
            .expect("the call");
        let (query, options) = crate::ui::session_view::tool_cards::search_options(&c);
        assert_eq!(query.as_deref(), Some("zoom|scale"));
        assert_eq!(options, ["ignore case", "±2 lines", "max 15"]);
    }

    // A cut search is not a problem: the footer says "truncated" only to
    // developers; the summary text never carries it.
    #[test]
    fn truncated_is_said_only_in_developer_mode() {
        let ResultView::Search(search) = ResultView::of(
            "search_text",
            "search",
            false,
            "src/a.rs\n3:foo\n(1 file, 1 matches, truncated)",
        ) else {
            panic!("a search");
        };
        assert!(search.truncated);
        assert_eq!(search.summary.as_deref(), Some("1 file, 1 matches"));
        let options = ["max 1".to_owned()];
        assert_eq!(
            crate::ui::session_view::tool_cards::search_said(&search, &options, false),
            "1 file, 1 matches · max 1"
        );
        assert_eq!(
            crate::ui::session_view::tool_cards::search_said(&search, &options, true),
            "1 file, 1 matches · truncated · max 1"
        );
    }

    #[gpui_kit::test]
    fn index_renders_an_outline_card(cx: &mut gpui_kit::TestAppContext) {
        let text = "path: /w/src/a.rs\nlanguage: rust\n\nimports:\n  - use std::fmt [1]\n\n\
                    types:\n  - pub struct A { [3-6]\n    - x: u8 [4]\n\n\
                    tests:\n  - fn t() [10-12]\n";
        let view = with_call(
            "index",
            "other",
            "completed",
            json!({"path": "src/a.rs"}),
            text,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-card-t1").is_some(),
            "attached to its row"
        );
        assert!(
            vcx.debug_bounds("tool-args").is_none(),
            "no parameters table"
        );
        assert!(
            vcx.debug_bounds("outline-path").is_none(),
            "the row names the file"
        );
        assert!(vcx.debug_bounds("outline-summary").is_some());
        for selector in [
            "outline-section-imports",
            "outline-section-types",
            "outline-section-tests",
        ] {
            assert!(vcx.debug_bounds(selector).is_some(), "{selector}");
        }
        // Imports and tests start folded; the rest open.
        assert!(vcx.debug_bounds("outline-items-types").is_some());
        assert!(vcx.debug_bounds("outline-items-imports").is_none());
        assert!(vcx.debug_bounds("outline-items-tests").is_none());
        // Opening a folded one and folding an open one.
        expand(cx, handle, &pane, "outline:t1:imports");
        expand(cx, handle, &pane, "outline:t1:types");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("outline-items-imports").is_some());
        assert!(vcx.debug_bounds("outline-items-types").is_none());
    }

    #[test]
    fn glob_paths_group_under_the_patterns_folder() {
        use crate::session::result_view::{PathEntry, PathsView};
        use crate::ui::session_view::tool_cards::group_paths;
        let list = |paths: &[&str]| PathsView {
            entries: paths
                .iter()
                .map(|p| PathEntry {
                    path: (*p).into(),
                    depth: 0,
                    dir: false,
                })
                .collect(),
            ..Default::default()
        };
        let names = |g: &crate::ui::session_view::tool_cards::PathGroup| -> Vec<String> {
            g.names.iter().map(|(n, _, _)| n.clone()).collect()
        };
        let files = list(&[
            "src/ui/start.rs",
            "src/ui/view/cards.rs",
            "src/ui/Kit.rs",
            "src/ui/mermaid/svg.rs",
            "src/ui/mermaid/paint.rs",
        ]);
        let (base, groups) = group_paths(&files, Some("src/ui/**/*.rs"));
        assert_eq!(base, "src/ui/");
        let dirs: Vec<&str> = groups.iter().map(|g| g.dir.as_str()).collect();
        assert_eq!(
            dirs,
            ["", "mermaid", "view"],
            "own files first, then folders"
        );
        assert_eq!(
            names(&groups[0]),
            ["Kit.rs", "start.rs"],
            "by name, any case"
        );
        assert_eq!(names(&groups[1]), ["paint.rs", "svg.rs"]);
        // The tool's path is kept for the tooltip.
        assert_eq!(groups[1].names[0].2, "src/ui/mermaid/paint.rs");

        // A pattern without a fixed folder: the folder all paths share.
        let (base, groups) = group_paths(&files, Some("**/*.rs"));
        assert_eq!(base, "src/ui/");
        assert_eq!(groups.len(), 3);
        // A fixed folder some paths are not in: the shared one.
        let mixed = list(&["src/a.rs", "tests/b.rs"]);
        let (base, groups) = group_paths(&mixed, Some("src/**"));
        assert_eq!(base, "");
        assert_eq!(groups.len(), 2);
        // Nothing shared.
        let (base, _) = group_paths(&list(&["a.rs", "b.rs"]), None);
        assert_eq!(base, "");
    }

    #[test]
    fn ls_folders_start_folded_and_open_one_by_one() {
        use crate::session::result_view::{PathEntry, PathsView};
        use crate::ui::session_view::tool_cards::visible_tree;
        let entry = |depth, path: &str, dir| PathEntry {
            path: path.into(),
            depth,
            dir,
        };
        let tree = PathsView {
            root: Some("/w/".into()),
            entries: vec![
                entry(0, "assets", true),
                entry(1, "brand", true),
                entry(2, "a.svg", false),
                entry(2, "b.svg", false),
                entry(1, "themes", true),
                entry(2, "kit", true),
                entry(3, "one.json", false),
                entry(2, "x.json", false),
                entry(0, "README.md", false),
            ],
            ..Default::default()
        };
        let keys = |opened: &[&str]| -> Vec<String> {
            visible_tree(&tree, |k| opened.contains(&k))
                .into_iter()
                .map(|r| r.key)
                .collect()
        };
        assert_eq!(keys(&[]), ["assets", "README.md"], "folders start folded");
        assert_eq!(
            keys(&["assets"]),
            ["assets", "assets/brand", "assets/themes", "README.md"]
        );
        assert_eq!(
            keys(&["assets", "assets/themes"]),
            [
                "assets",
                "assets/brand",
                "assets/themes",
                "assets/themes/kit",
                "assets/themes/x.json",
                "README.md"
            ]
        );
        // An opened folder inside a folded one stays hidden.
        assert_eq!(keys(&["assets/themes"]), ["assets", "README.md"]);
        // Counts are of entries directly in the folder.
        let rows = visible_tree(&tree, |_| true);
        assert_eq!(rows.len(), 9);
        let themes = rows.iter().find(|r| r.key == "assets/themes").unwrap();
        assert_eq!(themes.children, 2, "kit and x.json, not one.json");
        assert!(themes.open);
        // Files are never open.
        assert!(rows.iter().all(|r| r.open == tree.entries[r.ix].dir));
    }

    #[gpui_kit::test]
    fn ls_tree_renders_attached(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "ls",
            "other",
            "completed",
            json!({"path": "pkg"}),
            "/w/pkg/\n0 icons/\n1 a.png\n0 nfpm.yaml\n",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-card-t1").is_some(),
            "attached to its row"
        );
        assert!(
            vcx.debug_bounds("tool-args").is_none(),
            "no parameters table"
        );
        assert!(vcx.debug_bounds("path-list").is_some());
        assert!(vcx.debug_bounds("path-summary").is_some());
        // Folders start folded; a click opens one.
        assert!(vcx.debug_bounds("ls-icons").is_some());
        assert!(vcx.debug_bounds("ls-nfpm.yaml").is_some());
        assert!(vcx.debug_bounds("ls-icons/a.png").is_none());
        expand(cx, handle, &pane, "ls:t1:icons");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("ls-icons/a.png").is_some());
    }

    // desktop-tool-results / glob result
    #[gpui_kit::test]
    fn glob_result_renders_icons(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "Find files",
            "search",
            "completed",
            json!({"pattern": "**/*.rs"}),
            "src/a.rs\nsrc/ui/b.rs\n(2 matches)",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("path-list").is_some());
        assert!(
            vcx.debug_bounds("tool-args").is_none(),
            "no parameters table"
        );
        assert!(
            vcx.debug_bounds("path-group-").is_some(),
            "the base folder's files"
        );
        assert!(vcx.debug_bounds("path-group-ui").is_some());
        assert!(vcx.debug_bounds("path-summary").is_some());
        assert_eq!(
            crate::ui::session_view::tool_cards::file_icon("src/a.rs", false),
            gpui_kit::assets::IconName::FileCode
        );
        assert_eq!(
            crate::ui::session_view::tool_cards::file_icon("src/", true),
            gpui_kit::assets::IconName::Folder
        );
    }

    // desktop-tool-results / git diff output
    #[gpui_kit::test]
    fn git_diff_output_renders_diff(cx: &mut gpui_kit::TestAppContext) {
        let text = "diff --git a/src/a.rs b/src/a.rs\n--- a/src/a.rs\n+++ b/src/a.rs\n@@ -1,2 +1,2 @@\n fn a() {}\n-let x = 1;\n+let x = 2;\n";
        let view = with_call("Run git", "other", "completed", json!({"c": "d"}), text);
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        cx.update(|cx| assert!(pane.read(cx).items.diff_cards.contains_key("t1")));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("diff-card-t1").is_some());
    }

    fn shell(exit: i64, stdout: &str, stderr: &str, input: Value) -> SessionView {
        let out = json!({"exit_code": exit, "stdout": stdout, "stderr": stderr}).to_string();
        with_call(
            "Run shell",
            "execute",
            if exit == 0 { "completed" } else { "failed" },
            input,
            &out,
        )
    }

    // desktop-tool-results / Failed command, Successful command
    #[gpui_kit::test]
    fn failed_command(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, shell(101, "", "boom", json!({"command": "cargo test"})));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-exit-t1").is_some());
        drop(vcx);
        let (handle, _pane) = open(cx, shell(0, "ok", "", json!({"command": "true"})));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-exit-t1").is_none());
    }

    // desktop-tool-results / Failed build preview
    #[gpui_kit::test]
    fn failed_build_preview_row(cx: &mut gpui_kit::TestAppContext) {
        let view = shell(
            101,
            "",
            "Compiling\nerror: could not compile querymt-gpui\n",
            json!({"command": "cargo build"}),
        );
        let (handle, pane) = open(cx, view);
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("tool-preview-t1").is_some());
        }
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("tool-preview-t1").is_none(),
            "only when collapsed"
        );
    }

    // desktop-tool-results / Copy the command, Copy shell output
    #[gpui_kit::test]
    fn copy_the_command(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            shell(
                0,
                "a\nb",
                "c",
                json!({"command": "cargo test -p querymt-gpui"}),
            ),
        );
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let copy = vcx.debug_bounds("shell-command-copy").expect("the button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("cargo test -p querymt-gpui"));
        let out = vcx.debug_bounds("shell-copy").expect("the footer button");
        vcx.simulate_click(out.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("a\nb\nc"));
        assert!(vcx.debug_bounds("shell-footer").is_some());
        assert!(vcx.debug_bounds("stderr-gutter").is_some());
        assert!(vcx.debug_bounds("shell-line-stdout").is_some());
        assert!(vcx.debug_bounds("shell-workdir").is_none());
    }

    // A truncated result names the file with the full output below the card.
    #[gpui_kit::test]
    fn truncation_notice_below_shell_output(cx: &mut gpui_kit::TestAppContext) {
        let envelope = json!({"exit_code": 0, "stdout": "a\nb\n", "stderr": ""}).to_string();
        let out = format!(
            "{envelope}\n\n[Output truncated: showing last 2 lines / 3 bytes of 9 lines / 20 bytes total. Full output saved to: /tmp/qmt-tool-outputs/s/c.txt]"
        );
        let view = with_call(
            "Run shell",
            "execute",
            "completed",
            json!({"command": "seq 9"}),
            &out,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let output = vcx.debug_bounds("shell-footer").expect("the shell output");
        let notes = vcx.debug_bounds("shell-notes").expect("the notice");
        assert!(
            notes.top() >= output.bottom(),
            "the notice is below the output"
        );
        drop(vcx);
        let (handle, pane) = open(cx, shell(0, "ok", "", json!({"command": "true"})));
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("shell-notes").is_none());
    }

    // desktop-tool-results / Different working directory
    #[gpui_kit::test]
    fn different_working_directory(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            shell(
                0,
                "ok",
                "",
                json!({"command": "ls", "workdir": "crates/querymt-gpui"}),
            ),
        );
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("shell-workdir").is_some());
    }

    // desktop-tool-results / Long test output
    #[gpui_kit::test]
    fn long_test_output(cx: &mut gpui_kit::TestAppContext) {
        let stdout = (1..=300)
            .map(|n| format!("line {n}"))
            .collect::<Vec<_>>()
            .join("\n");
        let (handle, pane) = open(cx, shell(0, &stdout, "", json!({"command": "cargo test"})));
        expand(cx, handle, &pane, "t1");
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            let earlier = vcx.debug_bounds("shell-earlier").expect("the control");
            vcx.simulate_click(earlier.center(), gpui_kit::Modifiers::none());
        }
        cx.update(|cx| {
            assert!(
                pane.read(cx)
                    .items
                    .expanded
                    .contains(&crate::ui::session_view::more_key("t1"))
            )
        });
    }

    // desktop-tool-results / Coloured error word
    #[test]
    fn coloured_error_word_renders_red() {
        use crate::session::ansi::StyledText;
        let p = crate::theme::Palette::dark();
        let text = StyledText::parse("\x1b[31merror\x1b[0m: failed");
        let (_, style) = &text.runs[0];
        let shown = crate::ui::session_view::tool_cards::ansi_color(style.fg.unwrap(), &p);
        assert_eq!(shown, p.danger);
    }

    // desktop-tool-results / Literal query highlighted
    #[test]
    fn literal_query_highlighted() {
        let mut call = crate::session::ToolCall::new("t1");
        call.set_input(Some(json!({"pattern": "foo", "fixed_strings": true})));
        let query = crate::ui::session_view::tool_cards::literal_query(&call).expect("a literal");
        assert_eq!((query.text.as_str(), query.insensitive), ("foo", false));
        assert_eq!(
            crate::ui::session_view::tool_cards::occurrences("    foo(); foo();", "foo", false),
            vec![4..7, 11..14]
        );
        call.set_input(Some(json!({"pattern": "fo+"})));
        assert_eq!(
            crate::ui::session_view::tool_cards::literal_query(&call),
            None
        );
        // A case-insensitive literal marks every case of it.
        call.set_input(Some(json!({"pattern": "foo", "case_insensitive": true})));
        let query = crate::ui::session_view::tool_cards::literal_query(&call).expect("a literal");
        assert!(query.insensitive);
        assert_eq!(
            crate::ui::session_view::tool_cards::occurrences("Foo(); fOO; foo", "foo", true),
            vec![0..3, 7..10, 12..15]
        );
    }

    #[test]
    fn regex_search_marks_what_matched() {
        use crate::ui::session_view::tool_cards::HitMarker;
        let mut call = crate::session::ToolCall::new("t1");
        call.set_input(Some(json!({"pattern": r#"5-hour|resets in|"Weekly""#})));
        let marker = HitMarker::of(&call).expect("a regex");
        assert_eq!(
            marker.ranges(r#""five_hour" => "5-hour".into(), "Weekly""#),
            vec![16..22, 32..40]
        );
        call.set_input(Some(json!({"pattern": "foo", "word_match": true, "case_insensitive": true, "fixed_strings": false, "include": "*.rs", "x": "fo."})));
        // A literal stays a literal.
        assert!(matches!(HitMarker::of(&call), Some(HitMarker::Literal(_))));
        call.set_input(Some(
            json!({"pattern": "fo+", "word_match": true, "case_insensitive": true}),
        ));
        let marker = HitMarker::of(&call).unwrap();
        assert_eq!(marker.ranges("FOO food foo"), vec![0..3, 9..12]);
        // Not this regex dialect: no marks rather than wrong ones.
        call.set_input(Some(json!({"pattern": "(?<=a)b"})));
        assert!(HitMarker::of(&call).is_none());
    }

    #[test]
    fn search_paths_and_indent() {
        use crate::ui::session_view::tool_cards::{common_indent, hit_path};
        let mut call = crate::session::ToolCall::new("t1");
        call.set_input(Some(json!({"pattern": "x", "path": "crates"})));
        assert_eq!(
            hit_path("gpui/src/a.rs", &call, "/w"),
            "crates/gpui/src/a.rs"
        );
        call.set_input(Some(json!({"pattern": "x", "path": "/w/crates/"})));
        assert_eq!(hit_path("a.rs", &call, "/w"), "crates/a.rs");
        // A searched file is printed from the working directory.
        call.set_input(Some(json!({"pattern": "x", "path": "src/a.rs"})));
        assert_eq!(hit_path("src/a.rs", &call, "/w"), "src/a.rs");
        call.set_input(Some(json!({"pattern": "x", "path": "."})));
        assert_eq!(hit_path("src/a.rs", &call, "/w"), "src/a.rs");

        assert_eq!(
            common_indent(&["        a", "            b", "", "        c"]),
            8
        );
        assert_eq!(common_indent(&["\t\ta", "\t b"]), 1);
        assert_eq!(common_indent(&["a", "  b"]), 0);
        assert_eq!(common_indent(&[]), 0);
    }

    fn reply(command: &str, arguments: &str, text: &str, code: Option<&str>) -> SessionView {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        let mut querymt = json!({ "slashCommand": {
            "name": command, "arguments": arguments, "source": "builtin", "effect": "action" } });
        if let Some(code) = code {
            querymt["slashCommandError"] = json!(code);
        }
        view.apply(&json!({ "sessionUpdate": "agent_message_chunk",
            "content": { "type": "text", "text": text }, "_meta": { "querymt": querymt } }));
        view
    }

    fn workspace(branch: &str, lifecycle: &str) -> Value {
        json!({ "workspace_id": branch, "project": "querymt", "checkout_path": "/w/x",
            "branch": branch, "lifecycle": lifecycle, "baseline_mode": null,
            "baseline_commit": null, "owner_session_id": "0123456789abcdef",
            "parent_session_id": null, "parent_workspace_id": null,
            "delegation_id": null, "delegation_batch_id": null })
    }

    // desktop-worktree-replies / Two workspaces
    #[gpui_kit::test]
    fn two_workspaces_table(cx: &mut gpui_kit::TestAppContext) {
        let text =
            json!({ "workspaces": [workspace("qmt/a", "ready"), workspace("qmt/b", "archived")] });
        let (handle, _pane) = open(cx, reply("worktree", "list", &text.to_string(), None));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("worktree-table").is_some());
    }

    fn gc_entry(id: &str, action: &str, reason: Option<&str>) -> Value {
        let mut e = json!({ "workspace_id": id, "branch": format!("qmt/workspace/{id}"),
            "lifecycle_before": "ready", "lifecycle_after": "ready", "action": action });
        if let Some(reason) = reason {
            e["reason"] = json!(reason);
        }
        e
    }

    fn gc_report(dry_run: bool, entries: Vec<Value>) -> Value {
        json!({ "repository": "/r/.git", "dry_run": dry_run, "entries": entries })
    }

    fn open_gc(cx: &mut gpui_kit::TestAppContext, report: &Value) -> gpui_kit::AnyWindowHandle {
        let (handle, _pane) = open(cx, reply("worktree", "gc", &report.to_string(), None));
        handle
    }

    fn removed(n: usize) -> Vec<Value> {
        (0..n)
            .map(|i| gc_entry(&format!("ws-{i:02}"), "removed", None))
            .collect()
    }

    fn click(vcx: &mut gpui_kit::VisualTestContext, selector: &'static str) {
        let at = vcx.debug_bounds(selector).expect(selector).center();
        vcx.simulate_click(at, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
    }

    // desktop-worktree-replies / Nothing to collect
    #[gpui_kit::test]
    fn nothing_to_collect(cx: &mut gpui_kit::TestAppContext) {
        let handle = open_gc(cx, &gc_report(false, Vec::new()));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("gc-card").is_some());
        assert!(vcx.debug_bounds("gc-empty").is_some());
        assert!(vcx.debug_bounds("gc-headline").is_none());
        assert!(vcx.debug_bounds("gc-heading-removed").is_none());
        assert!(vcx.debug_bounds("gc-dry-run").is_none());
    }

    // desktop-worktree-replies / Dry run report
    #[gpui_kit::test]
    fn dry_run_report_is_marked(cx: &mut gpui_kit::TestAppContext) {
        let mut report = gc_report(true, vec![gc_entry("ws-a", "removed", None)]);
        report["note"] = json!("dry run: nothing was changed.");
        let handle = open_gc(cx, &report);
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("gc-dry-run").is_some());
            assert!(vcx.debug_bounds("card-note").is_some());
            assert!(vcx.debug_bounds("gc-headline").is_some());
        }
        let report = gc_report(false, vec![gc_entry("ws-a", "removed", None)]);
        let handle = open_gc(cx, &report);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("gc-headline").is_some());
        assert!(vcx.debug_bounds("gc-dry-run").is_none());
        assert!(vcx.debug_bounds("card-note").is_none());
    }

    // desktop-worktree-replies / Kept worktrees by reason
    #[gpui_kit::test]
    fn kept_reasons_needing_attention_are_marked(cx: &mut gpui_kit::TestAppContext) {
        let mut check = gc_entry("ws-c", "kept", Some("check_failed"));
        check["detail"] = json!("could not read the branch");
        let report = gc_report(
            false,
            vec![
                gc_entry("ws-a", "kept", Some("not_integrated")),
                gc_entry("ws-b", "kept", Some("not_integrated")),
                check,
            ],
        );
        let handle = open_gc(cx, &report);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let failed = vcx
            .debug_bounds("gc-heading-kept-check_failed")
            .expect("heading");
        let integrated = vcx
            .debug_bounds("gc-heading-kept-not_integrated")
            .expect("heading");
        assert!(failed.origin.y < integrated.origin.y);
        // One warning icon, in the heading of the section that needs attention.
        let warning = vcx.debug_bounds("gc-warning").expect("a warning icon");
        assert!(failed.contains(&warning.center()));
        assert!(!integrated.contains(&warning.center()));
        for id in ["ws-a", "ws-b", "ws-c"] {
            let row: &'static str = Box::leak(format!("gc-row-{id}").into_boxed_str());
            assert!(vcx.debug_bounds(row).is_some(), "{row}");
        }
    }

    // desktop-worktree-replies / Unknown collection action
    #[gpui_kit::test]
    fn unknown_collection_action_shows_json(cx: &mut gpui_kit::TestAppContext) {
        let report = gc_report(
            false,
            vec![
                gc_entry("ws-a", "removed", None),
                gc_entry("ws-b", "quarantined", None),
            ],
        );
        let handle = open_gc(cx, &report);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("command-output").is_some());
        assert!(vcx.debug_bounds("gc-card").is_none());
        assert!(vcx.debug_bounds("gc-headline").is_none());
    }

    // desktop-worktree-replies / Small report starts open
    #[gpui_kit::test]
    fn small_report_starts_open(cx: &mut gpui_kit::TestAppContext) {
        let mut entries = removed(7);
        entries.push(gc_entry("ws-k", "kept", Some("not_integrated")));
        let handle = open_gc(cx, &gc_report(false, entries));
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("gc-row-ws-00").is_some());
            assert!(vcx.debug_bounds("gc-row-ws-06").is_some());
            assert!(vcx.debug_bounds("gc-row-ws-k").is_some());
        }
        // One more entry and every section starts collapsed.
        let mut entries = removed(8);
        entries.push(gc_entry("ws-k", "kept", Some("not_integrated")));
        let handle = open_gc(cx, &gc_report(false, entries));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("gc-heading-removed").is_some());
        assert!(vcx.debug_bounds("gc-row-ws-00").is_none());
        assert!(vcx.debug_bounds("gc-row-ws-k").is_none());
    }

    // desktop-worktree-replies / Opening one section of a large report
    #[gpui_kit::test]
    fn opening_one_section_of_a_large_report(cx: &mut gpui_kit::TestAppContext) {
        let mut entries = removed(30);
        entries.push(gc_entry("ws-k", "kept", Some("not_integrated")));
        let handle = open_gc(cx, &gc_report(false, entries));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("gc-row-ws-00").is_none());
        click(&mut vcx, "gc-heading-removed");
        assert!(vcx.debug_bounds("gc-row-ws-00").is_some());
        assert!(vcx.debug_bounds("gc-row-ws-19").is_some());
        assert!(vcx.debug_bounds("gc-row-ws-20").is_none());
        assert!(vcx.debug_bounds("accept-more").is_some());
        assert!(vcx.debug_bounds("gc-row-ws-k").is_none());
        // A second click closes it again.
        click(&mut vcx, "gc-heading-removed");
        assert!(vcx.debug_bounds("gc-row-ws-00").is_none());
    }

    // A heading is reached with Tab and toggled with Enter and Space (design
    // D4); it is named and says whether its section is open.
    #[gpui_kit::test]
    fn section_heading_by_keyboard(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestQueryExt as _;
        const HEADING: &str = "Removed, 9";
        let handle = open_gc(cx, &gc_report(false, removed(9)));
        let mut focused = false;
        for _ in 0..30 {
            focused = cx
                .update_window(handle, |_, window, cx| {
                    window.press("tab", cx);
                    window.find_by_label(HEADING).focused() == Some(true)
                })
                .unwrap();
            if focused {
                break;
            }
        }
        assert!(focused, "Tab reaches the heading");
        for (key, open) in [("enter", true), ("space", false)] {
            cx.update_window(handle, |_, window, cx| window.press(key, cx))
                .unwrap();
            cx.run_until_parked();
            let expanded = cx
                .update_window(handle, |_, window, cx| {
                    window.render_frame(cx);
                    window.find_by_label(HEADING).expanded()
                })
                .unwrap();
            assert_eq!(expanded, Some(open), "{key}");
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert_eq!(vcx.debug_bounds("gc-row-ws-00").is_some(), open, "{key}");
        }
    }

    // desktop-worktree-replies / Showing the rest of a section
    #[gpui_kit::test]
    fn showing_the_rest_of_a_section(cx: &mut gpui_kit::TestAppContext) {
        let mut entries = removed(30);
        entries.push(gc_entry("ws-k", "kept", Some("not_integrated")));
        let handle = open_gc(cx, &gc_report(false, entries));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        click(&mut vcx, "gc-heading-removed");
        assert!(vcx.debug_bounds("gc-row-ws-29").is_none());
        click(&mut vcx, "accept-more");
        assert!(vcx.debug_bounds("gc-row-ws-20").is_some());
        assert!(vcx.debug_bounds("gc-row-ws-29").is_some());
    }

    // desktop-worktree-replies / Copy keeps the reply text
    #[gpui_kit::test]
    fn copy_a_collection_report(cx: &mut gpui_kit::TestAppContext) {
        let mut entries = removed(12);
        entries.push(gc_entry("ws-k", "kept", Some("not_integrated")));
        let report = gc_report(false, entries);
        let handle = open_gc(cx, &report);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // The sections are collapsed, the clipboard still has everything.
        assert!(vcx.debug_bounds("gc-row-ws-00").is_none());
        let name = vcx.debug_bounds("command-name").expect("the row");
        vcx.simulate_mouse_move(name.center(), None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        let copy = vcx.debug_bounds("command-copy").expect("the copy button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        let want = serde_json::to_string_pretty(&report).unwrap();
        assert_eq!(copied.as_deref(), Some(want.as_str()));
    }

    // desktop-worktree-replies / Refused command keeps its message
    #[gpui_kit::test]
    fn refused_command_keeps_its_message(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(
            cx,
            reply(
                "worktree",
                "archive",
                "Owner is busy.",
                Some("owner_active"),
            ),
        );
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("command-failed").is_some());
        assert!(vcx.debug_bounds("command-output").is_some());
        assert!(vcx.debug_bounds("worktree-table").is_none());
        assert!(vcx.debug_bounds("worktree-status").is_none());
    }

    // desktop-worktree-replies / Copy a status card
    #[gpui_kit::test]
    fn copy_a_status_card(cx: &mut gpui_kit::TestAppContext) {
        let mut status = workspace("qmt/a", "ready");
        status.as_object_mut().unwrap().extend(
            json!({ "checkout_exists": true, "registered": true, "branch_head": "0123456789",
                "uncommitted": ["a.rs"], "untracked": [], "ignored": [],
                "unique_commit_count": 1, "dirty": true, "clean_for_removal": false })
            .as_object()
            .unwrap()
            .clone(),
        );
        let text = status.to_string();
        let (handle, _pane) = open(cx, reply("worktree", "status", &text, None));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("worktree-status").is_some());
        assert!(vcx.debug_bounds("worktree-uncommitted").is_some());
        assert!(vcx.debug_bounds("worktree-untracked").is_none());
        let name = vcx.debug_bounds("command-name").expect("the row");
        vcx.simulate_mouse_move(name.center(), None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        let copy = vcx.debug_bounds("command-copy").expect("the copy button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        let want = serde_json::to_string_pretty(&status).unwrap();
        assert_eq!(copied.as_deref(), Some(want.as_str()));
    }

    // slash-commands / JSON reply of another command is coloured
    #[gpui_kit::test]
    fn json_reply_of_another_command_is_coloured(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, reply("frob", "", r#"{"done": true}"#, None));
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("command-output").is_some());
        }
        cx.update(|cx| match &pane.read(cx).view(cx).unwrap().items[0].kind {
            crate::session::ItemKind::Command { reply, output, .. } => {
                assert!(matches!(
                    reply.as_deref(),
                    Some(crate::session::worktree_reply::WorktreeReply::Json(_))
                ));
                assert_eq!(output, "{\n  \"done\": true\n}");
            }
            _ => panic!("a command row"),
        });
    }

    // desktop-tool-results / Mixed arguments
    #[gpui_kit::test]
    fn mixed_arguments_rows(cx: &mut gpui_kit::TestAppContext) {
        let input = json!({"query": "foo", "limit": 5, "body": "line 1\nline 2", "filter": {"state": "open"}});
        let view = with_call("mcp_x_search", "other", "completed", input, "Done.");
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("tool-args").is_some());
        }
        cx.update(|cx| {
            let view = pane.read(cx).view(cx).unwrap();
            let call = view
                .truncated_tool("t1")
                .unwrap_or_else(|| panic!("the call"));
            let labels: Vec<_> = call.args().rows.iter().map(|r| r.label.as_str()).collect();
            assert_eq!(labels, ["Query", "Limit", "Body", "Filter"]);
        });
    }

    // desktop-tool-results / Successful command
    #[gpui_kit::test]
    fn successful_command(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(cx, shell(0, "ok", "", json!({"command": "true"})));
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-exit-t1").is_none());
    }

    // desktop-tool-results / Warnings on stderr of a successful command
    #[gpui_kit::test]
    fn warnings_on_stderr_of_a_successful_command(cx: &mut gpui_kit::TestAppContext) {
        let view = shell(
            0,
            "built",
            "warning: unused variable",
            json!({"command": "cargo build"}),
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("shell-line-stdout").is_some());
        assert!(vcx.debug_bounds("shell-line-stderr").is_some());
        assert!(vcx.debug_bounds("stderr-gutter").is_some());
    }

    // desktop-tool-results / Failed command keeps stdout readable
    #[gpui_kit::test]
    fn failed_command_keeps_stdout_readable(cx: &mut gpui_kit::TestAppContext) {
        let view = shell(1, "step 1 ok", "step 2 failed", json!({"command": "make"}));
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // Stdout is drawn as a line of its own; only stderr has the mark.
        assert!(vcx.debug_bounds("shell-line-stdout").is_some());
        assert!(vcx.debug_bounds("stderr-gutter").is_some());
    }

    // desktop-tool-results / Copy shell output
    #[gpui_kit::test]
    fn copy_shell_output_button(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, shell(0, "a\nb", "c", json!({"command": "x"})));
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let copy = vcx.debug_bounds("shell-copy").expect("the footer button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|i| i.text());
        assert_eq!(copied.as_deref(), Some("a\nb\nc"));
    }

    /// Drag over the card's text from the left of the line `above` lines over
    /// `line` to its right end, and the text selected afterwards.
    fn drag_over(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        line: &'static str,
        above: usize,
    ) -> String {
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let b = vcx.debug_bounds(line).expect("the line");
        let y = b.center().y;
        let from = gpui_kit::point(
            b.left() + gpui_kit::px(1.),
            y - b.size.height * above as f32,
        );
        let to = gpui_kit::point(b.right() - gpui_kit::px(1.), y);
        vcx.simulate_mouse_down(
            from,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        vcx.simulate_mouse_move(
            to,
            Some(gpui_kit::MouseButton::Left),
            gpui_kit::Modifiers::none(),
        );
        vcx.simulate_mouse_up(to, gpui_kit::MouseButton::Left, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| {
            window.refresh();
            window.render_frame(cx);
        });
        vcx.update(gpui_kit::base::TextSelection::selected_text)
    }

    /// The text selected by a drag from `start` inside the top left of the
    /// block `from` to `end` inside the bottom left of the block `to`. A
    /// drag must touch text at one end at least to select anything.
    fn drag_region(
        cx: &mut gpui_kit::TestAppContext,
        handle: gpui_kit::AnyWindowHandle,
        (from, start): (&'static str, (f32, f32)),
        (to, end): (&'static str, (f32, f32)),
    ) -> String {
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let (a, b) = (
            vcx.debug_bounds(from).expect("the first block"),
            vcx.debug_bounds(to).expect("the last block"),
        );
        let start = gpui_kit::point(
            a.left() + gpui_kit::px(start.0),
            a.top() + gpui_kit::px(start.1),
        );
        let end = gpui_kit::point(
            b.left() + gpui_kit::px(end.0),
            b.bottom() - gpui_kit::px(end.1),
        );
        vcx.simulate_mouse_down(
            start,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        vcx.simulate_mouse_move(
            end,
            Some(gpui_kit::MouseButton::Left),
            gpui_kit::Modifiers::none(),
        );
        vcx.simulate_mouse_up(
            end,
            gpui_kit::MouseButton::Left,
            gpui_kit::Modifiers::none(),
        );
        vcx.update(|window, cx| {
            window.refresh();
            window.render_frame(cx);
        });
        vcx.update(gpui_kit::base::TextSelection::selected_text)
    }

    // Every kind of card's text can be selected and copied.
    #[gpui_kit::test]
    fn dragging_over_a_search_card_selects_its_paths_and_hits(cx: &mut gpui_kit::TestAppContext) {
        let text =
            "src/a.rs\n10-fn f() {\n11:    foo();\n12-}\n\nsrc/b.rs\n3:foo\n(2 files, 2 matches)";
        let view = with_call(
            "Search text",
            "search",
            "completed",
            json!({"pattern": "foo", "fixed_strings": true}),
            text,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let selected = drag_region(
            cx,
            handle,
            ("search-hits", (1., 1.)),
            ("search-hits", (60., 6.)),
        );
        for part in ["src/a.rs", "foo();", "src/b.rs"] {
            assert!(selected.contains(part), "{part:?} in {selected:?}");
        }
        // In reading order, and without the line numbers.
        assert!(selected.find("src/a.rs") < selected.find("src/b.rs"));
        assert!(!selected.contains("11"), "{selected:?}");
    }

    #[gpui_kit::test]
    fn dragging_over_a_question_card_selects_the_questions(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "question",
            "other",
            "failed",
            asked(),
            "Error: Provider error: User declined question",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let selected = drag_region(
            cx,
            handle,
            ("question-card", (1., 1.)),
            ("question-option", (34., 9.)),
        );
        for part in [
            "Ship to staging first?",
            "Staging",
            "Run it there for a day.",
            "Who should hear about it?",
            "Chat",
        ] {
            assert!(selected.contains(part), "{part:?} in {selected:?}");
        }
        // As read: each question before its options, the first before the
        // second, a description after its option.
        let at = |part: &str| selected.find(part).expect(part);
        assert!(at("Ship to staging first?") < at("Staging"));
        assert!(at("Staging") < at("Run it there for a day."));
        assert!(at("Hold the release.") < at("Who should hear about it?"));
        assert!(at("Who should hear about it?") < at("Email"));
    }

    #[gpui_kit::test]
    fn dragging_over_a_paths_card_selects_the_names(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "Find files",
            "search",
            "completed",
            json!({"pattern": "**/*.rs"}),
            "src/a.rs\nsrc/ui/b.rs\n(2 matches)",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let selected = drag_region(
            cx,
            handle,
            ("path-group-", (22., 8.)),
            ("path-group-ui", (400., 8.)),
        );
        // The names in their rows, the folder's name between: as shown.
        assert_eq!(selected, "a.rs\nui/\nb.rs");
    }

    #[gpui_kit::test]
    fn dragging_over_a_generic_card_selects_parameters_and_result(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        let view = with_call(
            "mcp_x_status",
            "other",
            "completed",
            json!({"job": "build"}),
            r#"{"ok": true, "count": 3}"#,
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let args = drag_region(
            cx,
            handle,
            ("tool-args", (1., 1.)),
            ("tool-args", (700., 6.)),
        );
        assert!(args.contains("build"), "{args:?}");
        let result = drag_region(
            cx,
            handle,
            ("tool-result", (1., 1.)),
            ("tool-result", (700., 14.)),
        );
        assert!(result.contains("count"), "{result:?}");
    }

    // A drag over shell output selects it, and across lines it is one
    // selection, stdout then stderr.
    #[gpui_kit::test]
    fn dragging_over_shell_output_selects_it(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(
            cx,
            shell(
                0,
                "alpha beta\ngamma delta",
                "oops",
                json!({"command": "x"}),
            ),
        );
        expand(cx, handle, &pane, "t1");
        let one = drag_over(cx, handle, "shell-line-stdout", 0);
        assert_eq!(one, "gamma delta");
        let two = drag_over(cx, handle, "shell-line-stdout", 1);
        assert!(
            two.contains("alpha beta") && two.contains("gamma delta"),
            "{two:?}"
        );
    }

    // desktop-tool-results / Scrolling past a large search result
    #[gpui_kit::test]
    fn scrolling_past_a_large_search_result(cx: &mut gpui_kit::TestAppContext) {
        let hits = (1..=500)
            .map(|n| format!("{n}:let x = {n};"))
            .collect::<Vec<_>>()
            .join("\n");
        let text = format!("src/a.rs\n{hits}\n(1 file, 500 matches)");
        let view = with_call(
            "Search text",
            "search",
            "completed",
            json!({"pattern": "x"}),
            &text,
        );
        let (handle, pane) = open(cx, view);
        let parsed = ResultView::of_calls();
        expand(cx, handle, &pane, "t1");
        cx.update_window(handle, |_, window, cx| {
            for step in [-40., 40., -40., 40.] {
                pane.update(cx, |pane, _| {
                    pane.transcript.list.scroll_by(gpui_kit::px(step))
                });
                window.refresh();
                window.render_frame(cx);
            }
        })
        .unwrap();
        assert_eq!(
            ResultView::of_calls(),
            parsed,
            "parsed when it arrived, never again"
        );
    }

    const INTEGRATED: &str = "Integrated: commit 8c2d41a9e0 was created on branch \
        `feat/search-cache` (parent 9ab12cd3f1). The repository's pre-commit, \
        prepare-commit-msg and commit-msg hooks ran natively and could not be bypassed.\n\
        Changed paths:\n  src/cache.rs (added)\n  src/index.rs (modified)\n\
        The worktree was removed.";

    /// An acceptance of delegation `d1`, whose child session reported it.
    fn acceptance(status: &str, output: &str) -> SessionView {
        let mut view = with_call(
            "Run accept_delegation_result",
            "edit",
            status,
            json!({ "delegation_id": "d1", "result_commit": "4f1c9e27d0" }),
            output,
        );
        view.apply(
            &json!({ "sessionUpdate": "subagent_update", "sessionId": "child-1",
            "title": "coder", "description": "Add a cache to the search index",
            "state": { "state": "idle" },
            "_meta": { "querymt": { "delegationId": "d1" } } }),
        );
        // The update refreshed the header from the core: keep the turn
        // running, so its work group shows open.
        view.phase = "running".into();
        view
    }

    // An acceptance is no edit: its own label, and the delegation it merges.
    #[test]
    fn an_acceptance_is_named_by_what_it_does() {
        let view = acceptance("completed", INTEGRATED);
        let call = view
            .items
            .iter()
            .find_map(|item| match &item.kind {
                crate::ui::session_view::ItemKind::Work(entries) => {
                    entries.iter().find_map(|e| match e {
                        crate::ui::session_view::WorkEntry::Tool(call) => Some(call.clone()),
                        _ => None,
                    })
                }
                _ => None,
            })
            .expect("the call");
        assert_eq!(crate::ui::session_view::tool_label(&call), "Accept result");
        assert_eq!(
            crate::ui::session_view::normalized_tool_name(&call),
            "accept_delegation_result"
        );
        assert!(crate::ui::session_view::has_own_card(&call));
        assert_eq!(crate::ui::session_view::tool_preview_raw(&call), "4f1c9e2");
        let delegation = view.delegations.get("d1").expect("the delegation");
        assert_eq!(delegation.agent.as_deref(), Some("coder"));
        assert_eq!(delegation.child_session, "child-1");
    }

    // The row names the delegate (a pill that opens its session) and the
    // outcome; the card shows the commit, the worktree and the files.
    #[gpui_kit::test]
    fn an_accepted_result_opens_as_its_merge(cx: &mut gpui_kit::TestAppContext) {
        let (handle, pane) = open(cx, acceptance("completed", INTEGRATED));
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("accept-pill-t1").is_some(), "the delegate");
            assert!(vcx.debug_bounds("tool-meta-t1").is_some(), "the outcome");
            assert!(vcx.debug_bounds("tool-preview-t1").is_none());
        }
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-card-t1").is_some());
        assert!(vcx.debug_bounds("accept-outcome").is_some());
        assert!(vcx.debug_bounds("worktree-follow-up").is_some());
        assert!(vcx.debug_bounds("accept-footer").is_some());
        assert!(vcx.debug_bounds("tool-args").is_none(), "no generic card");
    }

    // A worktree that could not be removed: its status ends the outcome
    // line, and why is a one-line note under it that opens on a click.
    #[gpui_kit::test]
    fn a_failed_removal_is_a_note_that_opens(cx: &mut gpui_kit::TestAppContext) {
        let reason = "workspace 01b7 was archived but not removed: workspace 01b7 has \
                      unpreserved working state: untracked 3 (a.txt, b.txt, c.txt), ignored 1 \
                      (build.lock); commit, publish, or delete the listed files before removal";
        let text = INTEGRATED.replace(
            "The worktree was removed.",
            &format!(
                "The worktree was archived but not removed: {reason}. Remove it once the \
                 cause is fixed."
            ),
        );
        let (handle, pane) = open(cx, acceptance("completed", &text));
        expand(cx, handle, &pane, "t1");
        let (outcome, status, closed) = {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            (
                vcx.debug_bounds("accept-outcome").expect("the outcome"),
                vcx.debug_bounds("worktree-follow-up")
                    .expect("the worktree"),
                vcx.debug_bounds("card-note").expect("the note"),
            )
        };
        assert!(
            (status.center().y - outcome.center().y).abs() < outcome.size.height,
            "on the outcome line"
        );
        assert!(status.origin.x > outcome.origin.x, "at its end");
        assert!(closed.origin.y > outcome.origin.y, "the note under it");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        // Its copy button (on hover) copies the message as shown and leaves
        // it as it was.
        vcx.simulate_mouse_move(closed.center(), None, gpui_kit::Modifiers::none());
        vcx.update(|window, cx| window.render_frame(cx));
        let copy = vcx.debug_bounds("card-note-copy").expect("the copy button");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx.read_from_clipboard().and_then(|item| item.text());
        assert_eq!(
            copied.as_deref(),
            Some(
                "Not removed: the worktree has unpreserved working state: untracked 3 (a.txt, \
                 b.txt, c.txt), ignored 1 (build.lock); commit, publish, or delete the listed \
                 files before removal"
            )
        );
        let still = vcx.debug_bounds("card-note").expect("the note");
        assert_eq!(
            still.size.height, closed.size.height,
            "copy does not open it"
        );
        // The text opens it.
        vcx.simulate_click(
            gpui_kit::point(closed.origin.x + gpui_kit::px(40.), closed.center().y),
            gpui_kit::Modifiers::none(),
        );
        let open = vcx.debug_bounds("card-note").expect("the note");
        assert!(
            open.size.height > closed.size.height,
            "opens to its full text"
        );
    }

    // A search or file list that found nothing says so, with an icon, where
    // the results would be.
    #[gpui_kit::test]
    fn empty_results_say_nothing_was_found(cx: &mut gpui_kit::TestAppContext) {
        for (title, kind, input, output) in [
            (
                "Search text",
                "search",
                json!({ "pattern": "no_such_name" }),
                "(0 files, 0 matches)",
            ),
            (
                "glob",
                "search",
                json!({ "pattern": "**/*.none" }),
                "(0 matches)",
            ),
            (
                "ls",
                "search",
                json!({ "path": "empty" }),
                "/w/empty/\n(0 entries)",
            ),
        ] {
            let view = with_call(title, kind, "completed", input, output);
            let (handle, pane) = open(cx, view);
            expand(cx, handle, &pane, "t1");
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(
                vcx.debug_bounds("tool-card-t1").is_some(),
                "{title}: a card"
            );
            assert!(
                vcx.debug_bounds("empty-state").is_some(),
                "{title}: says empty"
            );
        }
    }

    // A failed prompt: one card with the provider's words (no second red
    // line), its raw error behind Details, copies with and without it, and
    // Dismiss, which removes the card.
    #[gpui_kit::test]
    fn a_failed_prompt_is_a_card_with_its_details(cx: &mut gpui_kit::TestAppContext) {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        let prompt = vec![json!({ "type": "text", "text": "continue" })];
        view.prompt_optimistic("c1", &prompt);
        let raw = json!({ "code": -32010, "message": "Provider request failed", "data": {
            "category": "provider", "kind": "rate_limited", "message": "Too many requests.",
            "provider": "openai", "model": "gpt-x", "retryable": true } });
        let failure = crate::session::failure::PromptFailure::of(
            "Provider request failed",
            Some(&raw),
            prompt,
        );
        let summary = failure.summary();
        view.record_failure("c1", failure);
        view.prompt_failed("c1", &summary);
        let (handle, _pane) = open(cx, view);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("prompt-failure").is_some(), "the card");
        assert!(vcx.debug_bounds("failure-retry").is_some());
        assert!(
            vcx.debug_bounds("failure-details").is_none(),
            "details closed"
        );
        let toggle = vcx.debug_bounds("failure-details-toggle").expect("Details");
        vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::none());
        assert!(
            vcx.debug_bounds("failure-details").is_some(),
            "details open"
        );
        let copy = vcx
            .debug_bounds("failure-copy-details")
            .expect("copy with details");
        vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
        let copied = vcx
            .read_from_clipboard()
            .and_then(|i| i.text())
            .unwrap_or_default();
        assert!(
            copied.starts_with("Provider is rate limiting requests\nOpenAI: Too many requests.")
        );
        assert!(copied.contains("Technical details:") && copied.contains("-32010"));
        let dismiss = vcx.debug_bounds("failure-dismiss").expect("Dismiss");
        vcx.simulate_click(dismiss.center(), gpui_kit::Modifiers::none());
        assert!(vcx.debug_bounds("prompt-failure").is_none(), "dismissed");
    }

    // The usual failure: the agent echoed the prompt, then the provider
    // refused it. The card (with Retry) still shows, not the plain note.
    #[gpui_kit::test]
    fn a_prompt_failed_after_its_echo_has_its_card(cx: &mut gpui_kit::TestAppContext) {
        let mut view = SessionView::new("test-agent", "s", "/w", "cmd");
        let prompt = vec![json!({ "type": "text", "text": "continue" })];
        view.prompt_optimistic("c1", &prompt);
        view.state_update(&json!({ "sessionId": "s", "state": "running", "runId": "r1" }));
        view.apply(
            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "m1",
            "content": { "type": "text", "text": "continue" },
            "_meta": { "querymt": { "client_prompt_id": "c1", "runId": "r1" } } }),
        );
        let raw = json!({ "code": -32010, "message": "Provider request failed", "data": {
            "category": "provider", "kind": "rate_limited", "message": "Too many requests.",
            "provider": "openai", "retryable": true } });
        let failure = crate::session::failure::PromptFailure::of(
            "Provider request failed",
            Some(&raw),
            prompt,
        );
        let summary = failure.summary();
        view.record_failure("c1", failure);
        view.prompt_failed("c1", &summary);
        assert!(
            view.items
                .iter()
                .any(|i| matches!(i.kind, crate::session::ItemKind::Failure { .. })),
            "a failure row: {:?}",
            view.items.iter().map(|i| &i.key).collect::<Vec<_>>()
        );
        let (handle, pane) = open(cx, view);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("prompt-failure").is_some(), "the card");
        let retry = vcx.debug_bounds("failure-retry").expect("with Retry");
        // Not connected (the test has no agent): Retry keeps the card and
        // says why nothing was sent.
        vcx.simulate_click(retry.center(), gpui_kit::Modifiers::none());
        assert!(
            vcx.debug_bounds("prompt-failure").is_some(),
            "the card stays"
        );
        let notices: Vec<String> = vcx.update(|_, cx| {
            pane.read(cx)
                .view(cx)
                .expect("a session")
                .items
                .iter()
                .filter_map(|i| match &i.kind {
                    crate::session::ItemKind::Notice { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect()
        });
        assert_eq!(notices, ["The agent is not connected."]);
    }

    fn asked() -> serde_json::Value {
        json!({ "questions": [
            { "header": "Deploy", "question": "Ship to staging first?", "options": [
                { "label": "Staging", "description": "Run it there for a day." },
                { "label": "Production", "description": "Go straight to users." },
                { "label": "Wait", "description": "Hold the release." } ] },
            { "header": "Notify", "question": "Who should hear about it?", "multiple": true,
              "options": [ { "label": "Email", "description": "The release list." },
                           { "label": "Chat", "description": "The team channel." } ] }
        ]})
    }

    // A collapsed work group warns about what its rows warn about: a
    // refused acceptance, not a declined question (both fail the call).
    #[gpui_kit::test]
    fn a_collapsed_group_counts_what_its_rows_warn_about(cx: &mut gpui_kit::TestAppContext) {
        let mut declined = with_call(
            "question",
            "other",
            "failed",
            asked(),
            "Error: Provider error: User declined question",
        );
        // A finished turn: its work group is collapsed.
        declined.phase = "idle".into();
        let (handle, _pane) = open(cx, declined);
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(
                vcx.debug_bounds("work-attention").is_none(),
                "a decline is no warning"
            );
        }
        let mut refused = with_call(
            "Run accept_delegation_result",
            "edit",
            "completed",
            json!({ "delegation_id": "d1", "result_commit": "4f1c9e27d0" }),
            "ACTION NEEDED: Conflict: the result overlaps edits already on the current \
             branch in: src/index.rs. Nothing was changed.",
        );
        refused.phase = "idle".into();
        let (handle, _pane) = open(cx, refused);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(
            vcx.debug_bounds("work-attention").is_some(),
            "a refusal warns"
        );
    }

    // Answered questions: the row names the answers; the card shows each
    // question with only its chosen answers, the rest on request.
    #[gpui_kit::test]
    fn answered_questions_show_what_was_chosen(cx: &mut gpui_kit::TestAppContext) {
        let output = json!({ "answers": [
            { "question": "Ship to staging first?", "answers": ["Staging"] },
            { "question": "Who should hear about it?", "answers": ["Email", "Chat"] }
        ]})
        .to_string();
        let view = with_call("question", "other", "completed", asked(), &output);
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("question-card").is_some());
        assert!(vcx.debug_bounds("tool-args").is_none(), "no generic card");
        assert!(vcx.debug_bounds("question-1").is_some());
        assert!(
            vcx.debug_bounds("question-option").is_none(),
            "only the answers"
        );
        let all = vcx.debug_bounds("question-all").expect("Show all options");
        vcx.simulate_click(all.center(), gpui_kit::Modifiers::none());
        assert!(
            vcx.debug_bounds("question-option").is_some(),
            "the others, dimmed"
        );
    }

    // A declined question is the user's choice: no warning, a quiet mark,
    // and the questions without answers.
    #[gpui_kit::test]
    fn declined_questions_are_not_an_error(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "question",
            "other",
            "failed",
            asked(),
            "Error: Provider error: User declined question",
        );
        let (handle, pane) = open(cx, view);
        {
            let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
            assert!(vcx.debug_bounds("tool-meta-t1").is_some(), "says declined");
            assert!(
                vcx.debug_bounds("tool-preview-t1").is_none(),
                "no error line"
            );
        }
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("question-card").is_some());
        assert!(vcx.debug_bounds("question-answer").is_none());
        assert!(
            vcx.debug_bounds("question-option").is_some(),
            "the options asked"
        );
    }

    // A delegation shows what it expects back under its objective, before
    // "Show details"; the rest of the brief stays behind it.
    #[gpui_kit::test]
    fn a_delegation_shows_its_expected_output(cx: &mut gpui_kit::TestAppContext) {
        let view = with_call(
            "delegate",
            "other",
            "completed",
            json!({ "target_agent_id": "coder", "objective": "Add a cache",
                "context": "The index is slow.", "expected_output": "A summary of the change." }),
            "Delegation to agent 'coder' has been queued.",
        );
        let (handle, pane) = open(cx, view);
        expand(cx, handle, &pane, "t1");
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let expected = vcx
            .debug_bounds("delegate-expected")
            .expect("the expected output");
        let toggle = vcx.debug_bounds("delegate-toggle").expect("the details");
        assert!(expected.origin.y < toggle.origin.y, "before Show details");
    }

    // An acceptance that integrated nothing says why under its row.
    #[gpui_kit::test]
    fn a_refused_acceptance_says_why(cx: &mut gpui_kit::TestAppContext) {
        let (handle, _pane) = open(
            cx,
            acceptance(
                "completed",
                "ACTION NEEDED: Conflict: the result overlaps edits already on the current \
                 branch in: src/index.rs. Nothing was changed. Resolve by delegating a new task.",
            ),
        );
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds("tool-preview-t1").is_some(), "the reason");
    }
}

#[test]
fn link_ranges_find_urls_without_markup() {
    let text = "see [llms.txt](https://a.com/llms.txt). Or <http://b.org/x?y=1>, \
                \"https://c.io/p\" and https://d.dev/page.";
    let found: Vec<&str> = link_ranges(text).into_iter().map(|r| &text[r]).collect();
    assert_eq!(
        found,
        [
            "https://a.com/llms.txt",
            "http://b.org/x?y=1",
            "https://c.io/p",
            "https://d.dev/page"
        ]
    );
    assert!(link_ranges("https:// nothing, xhttps://glued.com").is_empty());
}

fn call(title: &str, kind: &str) -> ToolCall {
    let mut call = ToolCall::new("t");
    call.title = title.into();
    call.kind = kind.into();
    call.status = "completed".into();
    call
}

#[test]
fn delegate_brief_keeps_objective_and_hides_the_rest() {
    let mut c = call("delegate", "other");
    c.input = Some(serde_json::json!({
        "target_agent_id": "cedar",
        "objective": " Cross-examine willow ",
        "context": "evidence",
        "constraints": "",
        "expected_output": "report",
    }));
    let brief = crate::ui::session_view::DelegateBrief::parse(&c).expect("delegate");
    assert_eq!(brief.target.as_deref(), Some("cedar"));
    assert_eq!(brief.objective, "Cross-examine willow");
    // The expected output is shown with the objective, not behind the
    // disclosure.
    assert_eq!(brief.expected_output.as_deref(), Some("report"));
    let labels: Vec<&str> = brief.details.iter().map(|(l, _)| l.as_str()).collect();
    assert!(labels.contains(&"Context") && !labels.contains(&"Expected output"));
    assert!(!labels.contains(&"Constraints"), "empty fields are dropped");
    assert_eq!(tool_label(&c), "Delegate");
    assert_eq!(
        crate::ui::session_view::tool_preview_raw(&c),
        "Cross-examine willow"
    );
    assert!(crate::ui::session_view::DelegateBrief::parse(&call("shell", "execute")).is_none());
}

// A tool without a card of its own names its arguments in its row, never
// the first line of its result.
#[test]
fn generic_row_names_an_argument_not_the_result() {
    let mut c = call("mcp_tickets_find", "other");
    c.input = Some(serde_json::json!({"max": 5, "text": "printer jams", "open": true}));
    c.set_output("T-1042\topen\tPrinter jams on duplex".into());
    assert_eq!(
        crate::ui::session_view::tool_preview_raw(&c),
        "printer jams"
    );
    c.input = Some(serde_json::json!({"max": 5, "open": true}));
    assert_eq!(
        crate::ui::session_view::tool_preview_raw(&c),
        "max: 5 · open: true"
    );
    // Without arguments it names nothing, still not the result.
    c.input = None;
    assert_eq!(crate::ui::session_view::tool_preview_raw(&c), "");
}

#[test]
fn paths_relative_to_workspace_only() {
    let ws = "/p/app";
    assert_eq!(workspace_relative("/p/app/src/a.rs", ws), "src/a.rs");
    assert_eq!(
        workspace_relative("cd /p/app && grep x /p/app/src", ws),
        "cd . && grep x src"
    );
    assert_eq!(
        workspace_relative("/p/app2/x /etc/hosts", ws),
        "/p/app2/x /etc/hosts"
    );
    assert_eq!(workspace_relative("/q/p/app/x", ws), "/q/p/app/x");
    assert_eq!(workspace_relative("/p/app/", ws), ".");
}

#[test]
fn labels_match_desktop() {
    assert_eq!(tool_label(&call("read_tool", "other")), "Read file");
    assert_eq!(tool_label(&call("Run shell", "execute")), "Shell");
    assert_eq!(tool_label(&call("multiedit", "edit")), "Edit");
    assert_eq!(tool_label(&call("search_text", "search")), "Search");
    assert_eq!(tool_label(&call("get_function", "other")), "Read function");
    assert_eq!(tool_label(&call("mcp_Shell", "other")), "Shell");
    assert_eq!(humanize_tool_name("run my_tool.name"), "My tool name");
    assert_eq!(humanize_tool_name(""), "Tool call");
}

const SKILL_OUTPUT: &str = "<skill_content name=\"rust-skills\">\n\
    <description>Rust guidelines & examples</description>\n\
    <base_path>file:///skills/rust-skills</base_path>\n\
    <content>\n# Rust\n\n```xml\n<content>example</content>\n```\n\n    indented\n</content>\n\
    <sample_files>\n  - references (dir)\n  - SKILL.md (file)\n</sample_files>\n\
    </skill_content>";

#[test]
fn skill_result_separates_metadata_from_markdown() {
    let skill =
        crate::ui::session_view::SkillContent::parse(SKILL_OUTPUT).expect("valid skill output");
    assert!(!skill.incomplete);
    assert_eq!(skill.name, "rust-skills");
    assert_eq!(skill.description, "Rust guidelines & examples");
    assert_eq!(skill.base_path, "/skills/rust-skills");
    assert_eq!(
        skill.content,
        "# Rust\n\n```xml\n<content>example</content>\n```\n\n    indented"
    );
    assert_eq!(
        skill.sample_files,
        Some("  - references (dir)\n  - SKILL.md (file)")
    );
    // Sample files are optional; neither they nor the outer tags enter the markdown.
    let no_files = SKILL_OUTPUT.replace(
        "<sample_files>\n  - references (dir)\n  - SKILL.md (file)\n</sample_files>\n",
        "",
    );
    let parsed =
        crate::ui::session_view::SkillContent::parse(&no_files).expect("skill without files");
    assert_eq!(parsed.sample_files, None);
    assert_eq!(parsed.content, skill.content);
}

#[test]
fn history_clipped_skill_body_still_uses_the_skill_card() {
    // The Rust skill exceeds history's 32 KiB result limit. Reproduce the
    // same byte-prefix clipping (including UTF-8 and markup in examples).
    let header = "<skill_content name=\"rust-skills\">\n\
        <description>Rust guidelines</description>\n\
        <base_path>file:///skills/rust-skills</base_path>\n<content>\n";
    let body = "# Rust\n\n```xml\n<content>example</content>\n```\n".to_string()
        + &"- Ownership and borrowing: 日本語\n".repeat(1400);
    let output = format!("{header}{body}\n</content>\n</skill_content>");
    let mut end = 32 * 1024;
    while !output.is_char_boundary(end) {
        end -= 1;
    }
    let clipped = &output[..end];
    let skill =
        crate::ui::session_view::SkillContent::parse(clipped).expect("metadata survives clipping");
    assert!(skill.incomplete);
    assert_eq!(skill.name, "rust-skills");
    assert_eq!(skill.description, "Rust guidelines");
    assert_eq!(skill.base_path, "/skills/rust-skills");
    assert_eq!(
        skill.content,
        clipped[header.len()..].trim_end_matches(['\r', '\n'])
    );
    assert!(skill.content.contains("<content>example</content>"));
    assert!(skill.sample_files.is_none());
    let mut tool = call("skill", "other");
    tool.set_output(clipped.into());
    assert!(crate::ui::session_view::has_own_card(&tool));
    assert_eq!(
        crate::ui::session_view::tool_preview_raw(&tool),
        "rust-skills"
    );
    tool.status = "failed".into();
    assert!(!crate::ui::session_view::has_own_card(&tool));
}

#[test]
fn skill_metadata_must_be_intact_before_rendering_a_partial_body() {
    for tag in ["<description>", "<base_path>", "<content>"] {
        let end = SKILL_OUTPUT.find(tag).expect("fixture tag") + tag.len() - 1;
        assert!(crate::ui::session_view::SkillContent::parse(&SKILL_OUTPUT[..end]).is_none());
    }
}

#[test]
fn malformed_and_failed_skill_results_keep_the_raw_view() {
    for output in [
        "",
        "Permission denied",
        "<skill_content name=\"rust-skills\">",
        "<skill_content name=\"x\"><content>missing metadata</content></skill_content>",
    ] {
        assert!(crate::ui::session_view::SkillContent::parse(output).is_none());
    }
    let mut skill_call = call("skill", "other");
    skill_call.set_output(SKILL_OUTPUT.into());
    assert_eq!(
        crate::ui::session_view::tool_preview_raw(&skill_call),
        "rust-skills"
    );
    assert!(crate::ui::session_view::has_own_card(&skill_call));
    skill_call.status = "failed".into();
    assert!(!crate::ui::session_view::has_own_card(&skill_call));
    skill_call.status = "completed".into();
    skill_call.set_output("legacy unwrapped skill instructions".into());
    assert!(!crate::ui::session_view::has_own_card(&skill_call));
    // A non-skill tool returning similar markup must retain its own renderer.
    let mut other = call("custom_tool", "other");
    other.set_output(SKILL_OUTPUT.into());
    assert!(!crate::ui::session_view::has_own_card(&other));
}

#[test]
fn picks_attached_views() {
    assert!(is_read(&call("read_tool", "other")));
    assert!(is_read(&call("get_symbol", "other")));
    assert!(!is_read(&call("index", "other")));
    assert!(is_shell(&call("shell", "execute")));
    assert!(!is_shell(&call("read_tool", "other")));
}

mod progress {
    use super::super::{tool_preview, tool_progress, tool_row_preview};
    use crate::session::SessionView;
    use crate::store::mcp_tools::ToolInventory;
    use crate::ui::session_view::activity;
    use serde_json::json;

    #[test]
    fn collapsed_row_and_composer_show_only_live_mcp_progress() {
        let check = |view: &SessionView, id, inventory: Option<&ToolInventory>, expected: &str| {
            let call = last_call(view);
            assert_eq!(call.id, id);
            assert_eq!(
                tool_row_preview(tool_progress(call, inventory), || tool_preview(
                    call, &view.cwd
                )),
                expected
            );
            let activity = activity(view, inventory);
            if call.running() {
                assert_eq!(activity.1.as_deref(), Some(expected));
            } else {
                assert_eq!(activity, ("Working…".into(), None));
            }
        };
        let inventory = serde_json::from_value(json!({"tools": [
            {"name": "counter", "source": {"kind": "mcp"}},
            {"name": "shell", "source": {"kind": "builtin"}},
            {"name": "index", "source": {"kind": "provider"}}
        ]}))
        .unwrap();
        let mut view = SessionView::new("agent", "s", "/w", "Progress");
        view.apply(
            &json!({"sessionUpdate": "user_message_chunk", "messageId": "u1",
            "content": {"type": "text", "text": "Count"}}),
        );
        view.apply(
            &json!({"sessionUpdate": "tool_call", "toolCallId": "t1", "title": "Run counter",
            "kind": "other", "status": "in_progress", "rawInput": {"path": "input.txt"}}),
        );
        check(&view, "t1", Some(&inventory), "input.txt");
        let progress = |id, kind, text| {
            json!({"sessionUpdate": "tool_call_update", "toolCallId": id,
            "kind": kind, "status": "in_progress",
            "content": [{"type": "content", "content": {"type": "text", "text": text}}]})
        };
        view.apply(&progress("t1", "other", "Counting 1 of 60"));
        check(&view, "t1", Some(&inventory), "Counting 1 of 60");
        check(&view, "t1", None, "input.txt");
        view.apply(&progress("t1", "other", "Counting\n13 of 60"));
        check(&view, "t1", Some(&inventory), "Counting 13 of 60");
        let long = "x".repeat(130);
        view.apply(&progress("t1", "other", &long));
        check(
            &view,
            "t1",
            Some(&inventory),
            &format!("{}…", "x".repeat(109)),
        );
        assert_eq!(
            last_call(&view).input,
            Some(json!({"path": "input.txt"})),
            "progress must not replace the input"
        );
        let mut output = progress("t1", "other", "partial result");
        output["rawOutput"] = json!("partial result");
        view.apply(&output);
        check(&view, "t1", Some(&inventory), "input.txt");
        view.apply(&progress("t1", "other", "Counting 60 of 60"));
        view.apply(
            &json!({"sessionUpdate": "tool_call_update", "toolCallId": "t1",
            "status": "completed"}),
        );
        check(&view, "t1", Some(&inventory), "input.txt");

        for (id, name, kind, input, expected) in [
            (
                "t2",
                "Run shell",
                "execute",
                json!({"command": "echo hi"}),
                "echo hi",
            ),
            ("t3", "Run index", "other", json!({"path": "src"}), "src"),
        ] {
            view.apply(
                &json!({"sessionUpdate": "tool_call", "toolCallId": id, "title": name,
                "kind": kind, "status": "in_progress", "rawInput": input}),
            );
            view.apply(&progress(id, kind, "running 10s, 2 B of output"));
            check(&view, id, Some(&inventory), expected);
        }
    }

    fn last_call(view: &SessionView) -> &crate::session::ToolCall {
        let crate::session::ItemKind::Work(entries) = &view.items.last().unwrap().kind else {
            panic!("expected a work row");
        };
        let crate::session::WorkEntry::Tool(call) = entries.last().unwrap() else {
            panic!("expected a tool row");
        };
        call
    }
}
