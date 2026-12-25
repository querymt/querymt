use gpui_kit::AppContext as _;
use gpui_kit::test::TestWindowExt as _;

use crate::ui::session_pane::{SessionPane, open_pane_with_density_for_test};
use crate::ui::session_view::Density;
use crate::ui::session_view::test_support::big_session;
use gpui_kit::ParentElement as _;

fn pane(
    cx: &mut gpui_kit::TestAppContext,
    calls: usize,
    density: Density,
) -> (gpui_kit::AnyWindowHandle, gpui_kit::Entity<SessionPane>) {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let (handle, pane) = open_pane_with_density_for_test(
        cx,
        crate::store::automations::schedule_ui_fixture(),
        big_session(calls),
        density,
    );
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    (handle, pane)
}

fn set_rem(cx: &mut gpui_kit::TestAppContext, handle: gpui_kit::AnyWindowHandle, rem: f32) {
    use gpui_kit::test::TestWindowExt as _;
    // The zoom control: Root sets every window's rem from the theme's
    // base font size each frame.
    cx.update(|cx| gpui_kit::component::Theme::update(cx, |t| t.font_size = gpui_kit::px(rem)));
    cx.update_window(handle, |_, window, cx| {
        window.refresh();
        window.render_frame(cx);
    })
    .unwrap();
}

// appearance / Font size: text-paired heights follow the rem size
#[gpui_kit::test]
fn the_dock_row_grows_with_the_rem_size(cx: &mut gpui_kit::TestAppContext) {
    let (handle, _pane) = pane(cx, 1, Density::Comfortable);
    // The default, and the interface size's range with sizes between.
    for rem in [16., 10., 12., 20., 24., 32.] {
        set_rem(cx, handle, rem);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        let dock = vcx.debug_bounds("dock-row").expect("the dock row");
        assert_eq!(
            f32::from(dock.size.height),
            crate::ui::session_view::DOCK_ROW_H * rem / 16.,
            "rem {rem}"
        );
    }
}

// appearance / Font size: tool output lines keep the code size's line
// box whatever the interface size; only the padding follows the rem
#[gpui_kit::test]
fn tool_output_padding_follows_the_rem_size(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{AvailableSpace, InteractiveElement as _, point, px, size};
    let p = crate::theme::Palette::dark();
    let mono: gpui_kit::SharedString = "IBM Plex Mono".into();
    let vcx = cx.add_empty_window();
    let mut heights = Vec::new();
    for rem in [16., 12., 20., 24.] {
        vcx.update(|window, _| window.set_rem_size(px(rem)));
        vcx.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(400.)),
                AvailableSpace::Definite(px(600.)),
            ),
            |_, _| {
                crate::ui::session_view::flat_frame(&p, &mono, 1.)
                    .child("a\nb\nc")
                    .debug_selector(|| "tool-lines".into())
            },
        );
        let block = vcx.debug_bounds("tool-lines").expect("the block");
        heights.push(f32::from(block.size.height));
    }
    // Three lines of TOOL_LINE_H (the code size's, absolute) and the
    // block's py_2 (rem-based padding, 1 rem in all).
    assert_eq!(heights[0], 3. * crate::ui::session_view::TOOL_LINE_H + 16.);
    for (rem, h) in [16., 12., 20., 24.].into_iter().zip(&heights) {
        assert_eq!(
            *h,
            3. * crate::ui::session_view::TOOL_LINE_H + rem,
            "rem {rem}"
        );
    }
}

// appearance / Code size: code text and its line box follow the code
// size, absolute (not the rem size); the default is exactly the old
// layout.
#[gpui_kit::test]
fn tool_output_lines_grow_with_the_code_size(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::{AvailableSpace, InteractiveElement as _, point, px, size};
    let p = crate::theme::Palette::dark();
    let mono: gpui_kit::SharedString = "IBM Plex Mono".into();
    let vcx = cx.add_empty_window();
    let mut at = |rem: f32, scale: f32| {
        vcx.update(|window, _| window.set_rem_size(px(rem)));
        vcx.draw(
            point(px(0.), px(0.)),
            size(
                AvailableSpace::Definite(px(400.)),
                AvailableSpace::Definite(px(600.)),
            ),
            |_, _| {
                crate::ui::session_view::flat_frame(&p, &mono, scale)
                    .child("a\nb\nc")
                    .debug_selector(|| "tool-lines".into())
            },
        );
        f32::from(
            vcx.debug_bounds("tool-lines")
                .expect("the block")
                .size
                .height,
        )
    };
    // Padding is the interface's (rem); the three lines are the code's.
    // Layout snaps to the device's pixels: within one of them.
    let near = |got: f32, want: f32, what: &str| {
        assert!((got - want).abs() <= 1., "{what}: {got} for {want}");
    };
    let default = at(16., 1.);
    assert_eq!(default, 3. * crate::ui::session_view::TOOL_LINE_H + 16.);
    near(
        at(16., 20. / 13.),
        3. * crate::ui::session_view::TOOL_LINE_H * 20. / 13. + 16.,
        "20 px",
    );
    near(
        at(16., 8. / 13.),
        3. * crate::ui::session_view::TOOL_LINE_H * 8. / 13. + 16.,
        "8 px",
    );
    // The code size is absolute: a larger interface only grows the
    // padding ("Code size 14" at interface 20 is still 14 px code).
    near(
        at(24., 2.),
        3. * crate::ui::session_view::TOOL_LINE_H * 2. + 16. * 24. / 16.,
        "rem 24, scale 2",
    );
    near(
        at(20., 14. / 13.),
        3. * crate::ui::session_view::TOOL_LINE_H * 14. / 13. + 20.,
        "rem 20, 14 px",
    );
}

// appearance / Code size: rows depend on the code size, so it is in the
// key that decides when they are measured again.
#[gpui_kit::test]
fn the_code_size_is_part_of_the_row_key(cx: &mut gpui_kit::TestAppContext) {
    use std::hash::Hasher as _;
    let (_, mut rc) = agent_reply(cx, Density::Comfortable);
    let mut key = |scale: f32| {
        rc.mono_scale = scale;
        let mut h = crate::util::FastHasher::default();
        rc.hash_globals(&mut h);
        h.finish()
    };
    let default = key(1.);
    assert_eq!(default, key(1.));
    assert_ne!(default, key(14. / 13.));
    assert_ne!(key(14. / 13.), key(16. / 13.));
}

// appearance / Interface font: prose wraps per family, so the family
// alone changes the row key.
#[gpui_kit::test]
fn the_interface_family_is_part_of_the_row_key(cx: &mut gpui_kit::TestAppContext) {
    use std::hash::Hasher as _;
    let (_, mut rc) = agent_reply(cx, Density::Comfortable);
    let mut key = |family: &str| {
        rc.sans = family.to_string().into();
        let mut h = crate::util::FastHasher::default();
        rc.hash_globals(&mut h);
        h.finish()
    };
    let default = key("Inter");
    assert_eq!(default, key("Inter"));
    assert_ne!(default, key("IBM Plex Sans"));
}

fn expand(
    cx: &mut gpui_kit::TestAppContext,
    handle: gpui_kit::AnyWindowHandle,
    pane: &gpui_kit::Entity<SessionPane>,
    key: &str,
) {
    cx.update_window(handle, |_, window, cx| {
        pane.update(cx, |pane, cx| {
            pane.items.expanded.insert(key.into());
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();
}

// quick-panel / Tool call in the panel
#[gpui_kit::test]
fn compact_tool_call_is_one_row_until_expanded(cx: &mut gpui_kit::TestAppContext) {
    let (handle, pane) = pane(cx, 1, Density::Compact);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let row = vcx.debug_bounds("tool-row-t0").expect("the tool row shows");
    assert!(
        f32::from(row.size.height) <= 32.,
        "one line, got {:?}",
        row.size.height
    );
    assert!(
        vcx.debug_bounds("tool-card-t0").is_none(),
        "no output card while collapsed"
    );
    drop(vcx);

    expand(cx, handle, &pane, "t0");
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(
        vcx.debug_bounds("tool-card-t0").is_some(),
        "expands inline when asked"
    );
}

/// The fill a `Div` was given, if any.
fn fill_of(mut el: gpui_kit::Div) -> Option<gpui_kit::Fill> {
    use gpui_kit::Styled as _;
    el.style().background.clone()
}

fn glass_palette() -> crate::theme::Palette {
    crate::quick::hud::hud_palette(&crate::theme::Palette::dark(), true)
}

// quick-panel / Expanded shell output over glass
#[gpui_kit::test]
fn expanded_shell_output_over_glass(cx: &mut gpui_kit::TestAppContext) {
    let p = glass_palette();
    let mono: gpui_kit::SharedString = "IBM Plex Mono".into();
    // Only the card's frame fills; the blocks inside it do not.
    assert!(fill_of(crate::ui::session_view::flat_frame(&p, &mono, 1.)).is_none());
    assert!(fill_of(crate::ui::session_view::flat_note("note", &p)).is_none());
    assert!(fill_of(crate::ui::session_view::flat_frame(&p, &mono, 1.).child("a")).is_none());
    assert!(fill_of(crate::ui::session_view::tool_card_frame(&p)).is_some());

    let (handle, pane) = pane(cx, 1, Density::Compact);
    cx.update_window(handle, |_, _, cx| {
        pane.update(cx, |pane, cx| {
            pane.set_palette(Some(glass_palette()), cx);
            pane.set_glass(true, cx);
        });
    })
    .unwrap();
    expand(cx, handle, &pane, "t0");
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("tool-card-t0").is_some());
}

/// An expanded read of an image shows the agent's preview, not the empty
/// text note.
#[gpui_kit::test]
fn expanded_image_read_shows_its_preview(cx: &mut gpui_kit::TestAppContext) {
    use serde_json::json;
    // A 1x1 PNG.
    const PNG: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAACklEQVR4nGMAAQAABQABDQottAAAAABJRU5ErkJggg==";
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut view = crate::session::SessionView::new("test-agent", "s", "/w", "image");
    view.apply(
        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u1",
        "content": { "type": "text", "text": "look" } }),
    );
    view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t0",
        "title": "Run read_tool", "kind": "other", "status": "completed",
        "rawInput": { "path": "/tmp/s300.png" },
        "content": [{ "type": "content", "content": { "type": "image", "data": PNG,
            "mimeType": "image/png", "_meta": { "querymt": { "imagePreview": {
                "width": 1, "height": 1, "originalMimeType": "image/png",
                "originalWidth": 1, "originalHeight": 1, "originalBytes": 67 } } } } }] }));
    view.phase = "running".into();
    let (handle, pane) = open_pane_with_density_for_test(
        cx,
        crate::store::automations::schedule_ui_fixture(),
        view,
        Density::Comfortable,
    );
    expand(cx, handle, &pane, "t0");
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(
        vcx.debug_bounds("read-img-t0").is_some(),
        "the preview shows"
    );
}

// quick-panel / Expanded file read and fetch over glass
#[gpui_kit::test]
fn expanded_file_read_and_fetch_over_glass() {
    let p = glass_palette();
    // `read_output(.., flat = true, ..)` draws its code cards with this fill.
    assert!(crate::ui::code::card_fill(&p, true).is_none());
    assert_eq!(crate::ui::code::card_fill(&p, false), Some(p.bg));
}

// quick-panel / Expanded edit over glass
#[gpui_kit::test]
fn expanded_edit_over_glass(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::Styled as _;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        let p = glass_palette();
        let mut call = crate::session::ToolCall::default();
        call.stats = (1, 1);
        call.diffs = vec![crate::session::Diff {
            path: "a.txt".into(),
            old: Some("a\nb\n".into()),
            new: "a\nc\n".into(),
            old_start: None,
            new_start: None,
            snippet: true,
        }];
        let patch = crate::session::patch::TurnPatch::build("", [&call]);
        let view = crate::ui::diff_view::DiffView::new(
            &patch,
            vec![],
            crate::store::DiffLayout::Unified,
            "",
            cx,
        );
        assert_eq!((view.added, view.removed, view.sections), (1, 1, 1));
        // One fill per card: the viewer paints none over the card's.
        let mut card = view.element(&p, "Mono".into(), gpui_kit::px(12.), true, false);
        assert_eq!(
            card.style().background,
            Some(gpui_kit::transparent_black().into())
        );
    });
}

// quick-panel / Expanded tool details without a material
#[gpui_kit::test]
fn expanded_tool_details_without_a_material() {
    for p in [
        crate::theme::Palette::dark(),
        crate::theme::Palette::light(),
    ] {
        assert_eq!(
            fill_of(crate::ui::session_view::tool_card_frame(&p)),
            Some(gpui_kit::Fill::from(p.bg))
        );
    }
}

// quick-panel / Running tool over glass
#[gpui_kit::test]
fn running_tool_over_glass() {
    let p = glass_palette();
    let (fill, border) = crate::ui::session_view::dock_fill(&p, true);
    assert!(fill.a < 0.2, "translucent, got {}", fill.a);
    assert_eq!(fill, p.chip, "the composer's fill");
    assert_eq!(border, Some(p.border));
}

// quick-panel / Waiting messages and scroll button over glass
#[gpui_kit::test]
fn waiting_messages_and_scroll_button_over_glass() {
    // The three pills share one helper.
    for user in [
        crate::theme::Palette::dark(),
        crate::theme::Palette::light(),
    ] {
        let p = crate::quick::hud::hud_palette(&user, true);
        let (fill, _) = crate::ui::session_view::dock_fill(&p, true);
        assert!(fill.a < 0.2);
        assert_eq!(fill, p.chip);
    }
}

/// The waiting messages offer Copy for a queued message and for steering
/// the run accepted (which has no Remove), next to Remove where there is
/// one. A message known only by its attachments, or still being sent, has
/// none. Copy puts the whole text on the clipboard.
#[gpui_kit::test]
fn waiting_messages_offer_copy(cx: &mut gpui_kit::TestAppContext) {
    use crate::session::PendingInput;
    let mut view = big_session(1);
    let input = |id: &str, delivery: &str, state: &str, text: &str, attachments| PendingInput {
        input_id: id.into(),
        delivery: delivery.into(),
        state: state.into(),
        text: text.into(),
        attachments,
        discard_pending: false,
        at: None,
    };
    let long = "check the docs\nthen the tests";
    view.add_pending_input(input("q", "queue", "queued", long, 0));
    view.add_pending_input(input("s", "steer", "accepted", "go faster", 0));
    view.add_pending_input(input("img", "queue", "queued", "", 1));
    view.add_pending_input(input("new", "steer", "sending", "in flight", 0));
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    // An agent that controls runs and removes queued input.
    let mut store = crate::store::automations::schedule_ui_fixture();
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(serde_json::json!({
        "features": { "steering": true },
        "methods": ["querymt/session/steer", "querymt/session/queue",
                    "querymt/session/runtimeState", "querymt/session/discardQueuedInput"],
    }));
    let (handle, pane) = open_pane_with_density_for_test(cx, store, view, Density::Comfortable);
    cx.update(|cx| pane.update(cx, |pane, _| pane.chrome.waiting_open = true));
    cx.update_window(handle, |_, window, cx| {
        window.refresh();
        window.render_frame(cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    for (id, shown, why) in [
        ("waiting-copy-q", true, "queued text"),
        ("waiting-rm-q", true, "Remove stays"),
        ("waiting-copy-s", true, "accepted steering"),
        ("waiting-rm-s", false, "steering has no Remove"),
        ("waiting-copy-img", false, "no text to copy"),
        ("waiting-rm-img", true, "Remove stays"),
        ("waiting-copy-new", false, "still sending"),
    ] {
        assert_eq!(vcx.debug_bounds(id).is_some(), shown, "{id}: {why}");
    }

    // The pointer layer covers exactly the copy button (icon and padding),
    // not the rest of the 24px slot or the row.
    let pointer_over_button =
        |vcx: &mut gpui_kit::VisualTestContext, [slot, button, hand]: [&'static str; 3]| {
            let (slot, button, hand) = (
                vcx.debug_bounds(slot).unwrap(),
                vcx.debug_bounds(button).unwrap(),
                vcx.debug_bounds(hand).unwrap(),
            );
            assert_eq!(hand, button, "the pointer covers the button");
            assert!(button.size.width > gpui_kit::px(0.));
            assert!(button.size.width <= slot.size.width);
            hand
        };
    let q = [
        "waiting-copy-q",
        "waiting-copy-button-q",
        "waiting-copy-hand-q",
    ];
    pointer_over_button(
        &mut vcx,
        [
            "waiting-copy-s",
            "waiting-copy-button-s",
            "waiting-copy-hand-s",
        ],
    );
    let copy = pointer_over_button(&mut vcx, q);
    // Clicking through the pointer layer still copies.
    vcx.simulate_click(copy.center(), gpui_kit::Modifiers::none());
    vcx.run_until_parked();
    let copied = vcx.update(|_, cx| cx.read_from_clipboard().and_then(|c| c.text()));
    assert_eq!(copied.as_deref(), Some(long));
    // Copied (the check shows): the layer still covers the button.
    vcx.update(|window, cx| window.render_frame(cx));
    pointer_over_button(&mut vcx, q);
}

/// Waiting messages that do not fit the list keep the height of their text:
/// the list scrolls instead of squeezing them into each other.
#[gpui_kit::test]
fn waiting_messages_keep_their_height(cx: &mut gpui_kit::TestAppContext) {
    use crate::session::PendingInput;
    let mut view = big_session(1);
    for id in ["0", "1", "2", "3", "4", "5", "6", "7", "8", "9"] {
        view.add_pending_input(PendingInput {
            input_id: id.into(),
            delivery: "queue".into(),
            state: "queued".into(),
            text: "one\ntwo\nthree".into(),
            attachments: 0,
            discard_pending: false,
            at: None,
        });
    }
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let store = crate::store::automations::schedule_ui_fixture();
    let (handle, pane) = open_pane_with_density_for_test(cx, store, view, Density::Comfortable);
    cx.update(|cx| pane.update(cx, |pane, _| pane.chrome.waiting_open = true));
    let line = cx
        .update_window(handle, |_, window, cx| {
            window.refresh();
            window.render_frame(cx);
            crate::ui::kit::rpx(20.).to_pixels(window.rem_size())
        })
        .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let first = vcx.debug_bounds("waiting-copy-0").unwrap();
    let second = vcx.debug_bounds("waiting-copy-1").unwrap();
    let step = second.top() - first.top();
    assert!(
        step >= line * 3.,
        "three lines need {line} each, got {step}"
    );
}

/// An agent that withdraws steering (`features.steering_discard`) gets a
/// Remove on the steer the run accepted, still none on one being sent.
#[gpui_kit::test]
fn accepted_steering_has_remove_when_the_agent_withdraws_it(cx: &mut gpui_kit::TestAppContext) {
    use crate::session::PendingInput;
    let mut view = big_session(1);
    for (id, state) in [("s", "accepted"), ("new", "sending")] {
        view.add_pending_input(PendingInput {
            input_id: id.into(),
            delivery: "steer".into(),
            state: state.into(),
            text: "go faster".into(),
            attachments: 0,
            discard_pending: false,
            at: None,
        });
    }
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut store = crate::store::automations::schedule_ui_fixture();
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(serde_json::json!({
        "features": { "steering": true, "steering_discard": true },
        "methods": ["querymt/session/steer", "querymt/session/queue",
                    "querymt/session/runtimeState", "querymt/session/discardQueuedInput"],
    }));
    let (handle, pane) = open_pane_with_density_for_test(cx, store, view, Density::Comfortable);
    cx.update(|cx| pane.update(cx, |pane, _| pane.chrome.waiting_open = true));
    cx.update_window(handle, |_, window, cx| {
        window.refresh();
        window.render_frame(cx);
    })
    .unwrap();
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("waiting-rm-s").is_some());
    assert!(vcx.debug_bounds("waiting-copy-s").is_some(), "Copy stays");
    assert!(vcx.debug_bounds("waiting-rm-new").is_none());
}

// quick-panel / Activity row without a material
#[gpui_kit::test]
fn activity_row_without_a_material() {
    for p in [
        crate::theme::Palette::dark(),
        crate::theme::Palette::light(),
        crate::quick::hud::hud_palette(&crate::theme::Palette::dark(), false),
    ] {
        assert_eq!(crate::ui::session_view::dock_fill(&p, false), (p.bg, None));
    }
}

#[gpui_kit::test]
fn compact_running_group_folds_to_its_last_block(cx: &mut gpui_kit::TestAppContext) {
    // Comfortable shows up to three calls of a running turn whole.
    let (handle, _pane) = pane(cx, 3, Density::Comfortable);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    for id in ["tool-row-t0", "tool-row-t1", "tool-row-t2"] {
        assert!(vcx.debug_bounds(id).is_some(), "{id} in a comfortable pane");
    }
    drop(vcx);

    // Compact keeps only the last one behind "+N previous work entries".
    let (handle, _pane) = pane(cx, 3, Density::Compact);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("tool-row-t0").is_none());
    assert!(vcx.debug_bounds("tool-row-t1").is_none());
    assert!(vcx.debug_bounds("tool-row-t2").is_some());
}

#[gpui_kit::test]
fn compact_composer_has_no_options_panel(cx: &mut gpui_kit::TestAppContext) {
    let (handle, _main) = pane(cx, 1, Density::Comfortable);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(
        vcx.debug_bounds("composer-options").is_some(),
        "main window options"
    );
    let comfortable_h = vcx
        .debug_bounds("composer-input")
        .expect("input")
        .size
        .height;
    drop(vcx);
    let (handle, _pane) = pane(cx, 1, Density::Compact);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("composer-options").is_none());
    let compact_h = vcx
        .debug_bounds("composer-input")
        .expect("input")
        .size
        .height;
    assert!(
        compact_h < comfortable_h,
        "{compact_h:?} vs {comfortable_h:?}"
    );
}

/// `big_session` where the agent offers Build, Plan and Review.
fn with_modes(current: &str) -> crate::session::SessionView {
    let mut view = big_session(1);
    view.apply_modes(Some(&serde_json::json!({
        "currentModeId": current,
        "availableModes": [
            { "id": "build", "name": "Build" },
            { "id": "plan", "name": "Plan" },
            { "id": "review", "name": "Review" },
        ],
    })));
    view
}

fn pane_of(
    cx: &mut gpui_kit::TestAppContext,
    view: crate::session::SessionView,
    density: Density,
) -> gpui_kit::AnyWindowHandle {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let (handle, _pane) = open_pane_with_density_for_test(
        cx,
        crate::store::automations::schedule_ui_fixture(),
        view,
        density,
    );
    cx.update_window(handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    handle
}

// quick-panel / Mode in a conversation
#[gpui_kit::test]
fn compact_composer_shows_the_mode(cx: &mut gpui_kit::TestAppContext) {
    let handle = pane_of(cx, with_modes("plan"), Density::Compact);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let chip = vcx
        .debug_bounds("composer-mode")
        .expect("a mode chip is shown");
    assert!(
        vcx.debug_bounds("composer-mode:Plan").is_some(),
        "named Plan"
    );
    // The send button follows it, with no model chip between (design D20).
    let send = vcx.debug_bounds("composer-send").expect("the send button");
    assert!(chip.right() <= send.left(), "{chip:?} vs {send:?}");
    drop(vcx);

    // The comfortable composer has the Options control instead.
    let handle = pane_of(cx, with_modes("plan"), Density::Comfortable);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("composer-mode:Plan").is_none());
}

#[gpui_kit::test]
fn no_mode_chip_when_the_agent_offers_no_modes(cx: &mut gpui_kit::TestAppContext) {
    let handle = pane_of(cx, big_session(1), Density::Compact);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("composer-options").is_none());
    assert!(
        vcx.debug_bounds("composer-mode").is_none(),
        "no chip without modes"
    );
}

// quick-panel / Mode in a conversation: the chip is the mode's name, not
// colour alone.
#[gpui_kit::test]
fn the_mode_chip_follows_the_session_mode(cx: &mut gpui_kit::TestAppContext) {
    for (mode, selector) in [
        ("build", "composer-mode:Build"),
        ("review", "composer-mode:Review"),
    ] {
        let handle = pane_of(cx, with_modes(mode), Density::Compact);
        let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
        assert!(vcx.debug_bounds(selector).is_some(), "{selector}");
    }
}

// quick-panel / Compact conversation: the HUD's composer floats and is lit
// along its top edge, where the main window's has a border and no highlight.
#[gpui_kit::test]
fn compact_composer_is_a_pill_with_a_top_highlight(cx: &mut gpui_kit::TestAppContext) {
    let (handle, _main) = pane(cx, 1, Density::Comfortable);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    assert!(vcx.debug_bounds("composer-highlight").is_none());
    drop(vcx);
    let (handle, _pane) = pane(cx, 1, Density::Compact);
    let mut vcx = gpui_kit::VisualTestContext::from_window(handle, cx);
    let line = vcx
        .debug_bounds("composer-highlight")
        .expect("the highlight shows");
    assert_eq!(f32::from(line.size.height), 1.);
}

/// An assistant reply from a view, and a render context at `density`.
fn agent_reply(
    cx: &mut gpui_kit::TestAppContext,
    density: Density,
) -> (crate::session::Item, crate::ui::session_view::RenderCtx) {
    use std::collections::{HashMap, HashSet};
    let (_, pane) = pane(cx, 1, density);
    let mut view = crate::session::SessionView::new("test-agent", "s", "/w", "t");
    view.apply(&serde_json::json!({ "sessionUpdate": "agent_message_chunk",
        "messageId": "a1", "content": { "type": "text", "text": "an answer" } }));
    let item = view.items.last().expect("the reply").clone();
    let rc = cx.update(|cx| crate::ui::session_view::RenderCtx {
        p: *crate::theme::palette(cx),
        syntax: crate::theme::syntax(crate::theme::palette(cx)),
        weak: pane.downgrade(),
        density,
        smooth_scroll: Default::default(),
        expanded: HashSet::new(),
        running: false,
        last_turn_start: 0,
        last_ix: 0,
        turn_end: HashMap::new(),
        clock: crate::clock::Clock::now(cx),
        copied: None,
        block_scrolls: Default::default(),
        diff_cards: Default::default(),
        diff_card_h: Default::default(),
        cwd: String::new(),
        turn_user: HashMap::new(),
        undo: Default::default(),
        fork_points: HashSet::new(),
        diff_open: None,
        reverted_from: None,
        agent_id: "test-agent".into(),
        delegations: Default::default(),
        stream_fade: false,
        md: Default::default(),
        references: None,
        quotable: false,
        tool_fetch: Default::default(),
        developer: false,
        rem: gpui_kit::px(16.),
        sans: crate::ui::session_view::kit::sans_family(cx),
        mono: crate::ui::session_view::kit::mono_family(cx),
        mono_scale: crate::ui::session_view::kit::mono_scale(cx),
        radius: crate::ui::session_view::kit::radius(cx),
    });
    (item, rc)
}

// quick-panel / Looks like a HUD: assistant text without a card.
#[gpui_kit::test]
fn compact_assistant_message_has_no_card(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::Styled as _;
    let (item, rc) = agent_reply(cx, Density::Compact);
    let crate::ui::session_view::ItemKind::Agent { text } = &item.kind else {
        panic!("an assistant message");
    };
    let mut message = crate::ui::session_view::agent_message(0, &item, text, None, &rc);
    let style = message.style();
    assert!(style.background.is_none(), "no fill");
    assert!(style.border_color.is_none(), "no border");
    assert!(style.corner_radii.top_left.is_none(), "no rounded card");
}

#[gpui_kit::test]
fn compact_prose_uses_the_system_font_at_hud_size(cx: &mut gpui_kit::TestAppContext) {
    use gpui_kit::Styled as _;
    for (density, size) in [(Density::Compact, Some(14.5)), (Density::Comfortable, None)] {
        let (item, rc) = agent_reply(cx, density);
        let crate::ui::session_view::ItemKind::Agent { text } = &item.kind else {
            panic!("an assistant message");
        };
        let mut message = crate::ui::session_view::agent_message(0, &item, text, None, &rc);
        let text_style = &message.style().text;
        let font = text_style.font_family.as_ref().map(|f| f.as_ref());
        match size {
            Some(px) => {
                assert_eq!(font, Some(crate::ui::kit::SYSTEM_UI));
                assert_eq!(
                    text_style.font_size,
                    Some(gpui_kit::AbsoluteLength::Pixels(gpui_kit::px(px)))
                );
            }
            None => assert_eq!(font, None, "the main window keeps the theme's font"),
        }
    }
}

// quick-panel / Transcript uses the panel's colours
#[cfg(not(target_family = "wasm"))]
#[gpui_kit::test]
fn a_pane_given_the_hud_palette_paints_its_transcript_with_it(cx: &mut gpui_kit::TestAppContext) {
    use crate::quick::hud::hud_palette;
    let (handle, pane) = pane(cx, 2, Density::Compact);
    let global = cx.update(|cx| *crate::theme::palette(cx));
    let hud = hud_palette(&crate::theme::Palette::light(), false);
    assert_ne!(hud, global);
    let render = |cx: &mut gpui_kit::TestAppContext| {
        cx.update_window(handle, |_, window, cx| {
            window.refresh();
            window.render_frame(cx)
        })
        .unwrap()
    };
    let unset = pane.read_with(cx, |p, _| p.transcript.sigs.clone());
    assert!(!unset.is_empty());

    // A pane without a palette uses the app's.
    assert_eq!(pane.read_with(cx, |p, cx| p.palette(cx)), global);

    // With one, the rows are built from it: their signatures change.
    pane.update(cx, |p, cx| p.set_palette(Some(hud), cx));
    render(cx);
    assert_eq!(pane.read_with(cx, |p, cx| p.palette(cx)), hud);
    let themed = pane.read_with(cx, |p, _| p.transcript.sigs.clone());
    assert_ne!(themed, unset, "rows were rebuilt with the HUD palette");

    // Back to none: the app's palette again, the same rows as before.
    pane.update(cx, |p, cx| p.set_palette(None, cx));
    render(cx);
    assert_eq!(pane.read_with(cx, |p, cx| p.palette(cx)), global);
    assert_eq!(pane.read_with(cx, |p, _| p.transcript.sigs.clone()), unset);
}

// quick-panel / Transcript uses the panel's colours: code and markdown take
// the palette they are given instead of reading the app's.
#[test]
fn code_and_markdown_take_the_palette_they_are_given() {
    use gpui_kit::Styled as _;
    let mut p = crate::theme::Palette::dark();
    p.bg = gpui_kit::red();
    p.muted = gpui_kit::green();
    p.border = gpui_kit::blue();
    let mut block =
        crate::ui::session_view::code_block("let x = 1;".into(), &p, &"IBM Plex Mono".into(), 1.);
    let style = block.style();
    assert_eq!(style.background, Some(p.bg.into()));
    assert_eq!(style.border_color, Some(p.border));
    assert_eq!(style.text.color, Some(p.muted));

    // The markdown view is handed the palette (no global read to override).
    let md = crate::ui::session_view::md::Kept::default().markdown("m", "`code`", &p);
    assert_eq!(md.palette(), &p);
}

#[test]
fn compact_limits_are_below_comfortable() {
    let (c, k) = (Density::Comfortable, Density::Compact);
    assert!(k.output_lines() < c.output_lines());
    assert!(k.read_lines() < c.read_lines());
    assert!(k.diff_block_h() < c.diff_block_h());
    assert!(k.column_max() < c.column_max());
    assert!(k.hover_actions() && !c.hover_actions());
    assert!(!k.has_panels() && c.has_panels());
    // One line at rest, growing to six; the main window's composer is
    // taller at rest.
    assert_eq!(k.composer_lines(), (1, 6));
    assert!(k.composer_lines().0 < c.composer_lines().0);
    assert!(k.composer_lines().1 < c.composer_lines().1);
}

#[gpui_kit::test]
#[ignore = "timing measurement, run by hand"]
fn compact_frame_cost_stays_within_comfortable(cx: &mut gpui_kit::TestAppContext) {
    fn measure(cx: &mut gpui_kit::TestAppContext, density: Density) -> f64 {
        let (handle, pane) = pane(cx, 1600, density);
        cx.update_window(handle, |_, window, cx| {
            pane.update(cx, |pane, _| {
                pane.items.expanded.insert("tool-t0".into());
            });
            for _ in 0..3 {
                window.refresh();
                window.render_frame(cx);
            }
            let frames = 60;
            let started = std::time::Instant::now();
            for _ in 0..frames {
                pane.update(cx, |pane, _| {
                    pane.transcript.list.scroll_by(gpui_kit::px(-40.))
                });
                window.refresh();
                window.render_frame(cx);
            }
            started.elapsed().as_secs_f64() * 1000. / f64::from(frames)
        })
        .unwrap()
    }
    let comfortable = measure(cx, Density::Comfortable);
    let compact = measure(cx, Density::Compact);
    eprintln!(
        "compact_frame_cost: comfortable {comfortable:.1} ms/frame, compact {compact:.1} ms/frame"
    );
    assert!(
        compact <= comfortable * 1.1,
        "compact {compact:.1} ms vs comfortable {comfortable:.1} ms"
    );
}
