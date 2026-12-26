//! Turn diff panel (desktop `SessionTurnDiffPanel`): every file one turn
//! changed, opened from the turn's change pill.
//!
//! Unlike the desktop app, the panel sits beside the chat on the same level
//! instead of floating over it: a hairline separates the two, and dragging
//! it resizes the panel. The width is remembered across sessions and runs.
//! A slim top bar replaces the desktop's floating close / file-count pills.
//! The files are shown by the kit's diff viewer (`diff_view.rs`): virtualized
//! rows, pinned file headers and folding come from it.

use gpui_kit::assets::IconName;
use gpui_kit::component::{Sizable as _, StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::diff_view::DiffView;
use super::kit;
use super::session_pane::SessionPane;
use super::session_view::CHAT_MAX;
use crate::store::DiffLayout;
use crate::theme::Palette;

/// Narrowest panel, and the room always left for the chat.
pub(super) const MIN_W: f32 = 320.;
const MIN_CHAT_W: f32 = 380.;
/// With less than this left for the chat, the diff takes the whole page.
pub(super) const LEAST_CHAT_W: f32 = 300.;
/// Share of the page the panel takes until the user drags it.
const DEFAULT_SHARE: f32 = 0.44;
/// Height of the panel's top bar (file count, fold all, close).
const HEADER_H: f32 = 36.;
/// Hit area of the separator around its hairline.
pub(super) const SEPARATOR_W: f32 = 9.;

#[derive(Default)]
pub(super) struct TurnDiff {
    /// `agent/session` and the key of the first item of the turn shown.
    pub(super) open: Option<(String, String)>,
    /// The turn's files in the viewer, built for `open`; rebuilt only when
    /// the turn's edit calls change (design D2).
    pub(super) view: Option<TurnDiffView>,
    /// Pointer x and panel width when the separator was pressed.
    drag: Option<(Pixels, f32)>,
    /// Width while dragging; saved on release.
    live_width: Option<f32>,
}

/// The viewer of the turn that is open.
pub(super) struct TurnDiffView {
    /// The turn it shows: `open` when it was built.
    key: (String, String),
    pub(super) diff: DiffView,
}

/// Drag payload of a [`separator`].
pub(super) struct ResizeDrag;

impl Render for ResizeDrag {
    fn render(&mut self, _: &mut Window, _: &mut Context<Self>) -> impl IntoElement {
        Empty
    }
}

/// A hairline, inset at both ends, with a wider hit area that is dragged to
/// resize what is beside it.
pub(super) fn separator(id: &'static str, dragging: bool, p: &Palette) -> Stateful<Div> {
    let (line, active) = (p.border, p.accent);
    div()
        .id(id)
        .group(id)
        .debug_selector(move || id.into())
        .flex_none()
        .w(kit::rpx(SEPARATOR_W))
        .h_full()
        .flex()
        .justify_center()
        .py_3()
        .cursor_col_resize()
        .occlude()
        .child(
            div()
                .w(px(1.))
                .h_full()
                .bg(if dragging { active } else { line })
                .group_hover(id, move |s| s.bg(active)),
        )
        .on_drag(ResizeDrag, |_, _, _, cx| {
            cx.stop_propagation();
            cx.new(|_| ResizeDrag)
        })
}

fn session_key(agent_id: &str, session_id: &str) -> String {
    format!("{agent_id}/{session_id}")
}

impl SessionPane {
    /// Open the diff of the turn closing at item `end`, or close it when it
    /// is the one shown (desktop `toggleTurnDiff`).
    pub(super) fn toggle_turn_diff(&mut self, end: usize, cx: &mut Context<Self>) {
        let Some(view) = self.view(cx) else {
            return;
        };
        let Some(turn) = view.turn_key(end) else {
            return;
        };
        let target = (
            session_key(&view.agent_id, &view.session_id),
            turn.to_string(),
        );
        if self.items.turn_diff.open.as_ref() == Some(&target) {
            self.items.turn_diff.open = None;
        } else {
            self.items.turn_diff.open = Some(target);
            // Every file expanded, at the top.
            self.items.turn_diff.view = None;
        }
        cx.notify();
    }

    /// Escape / close button.
    pub(super) fn close_turn_diff(&mut self) -> bool {
        self.items.turn_diff.open.take().is_some()
    }

    /// Items of the turn whose diff is shown in the open session; `None`
    /// when closed, or once that turn is gone (undo, reload).
    pub(super) fn turn_diff_range(&self, cx: &App) -> Option<std::ops::Range<usize>> {
        let (session, turn) = self.items.turn_diff.open.as_ref()?;
        let view = self.view(cx)?;
        (session_key(&view.agent_id, &view.session_id) == *session)
            .then(|| view.turn_range(turn))
            .flatten()
    }

    /// The layout of every diff: remembered, else unified.
    pub(super) fn diff_layout(&self, cx: &App) -> DiffLayout {
        self.store.read(cx).prefs().diff_layout.unwrap_or_default()
    }

    /// Width of the chat and the panel together, in design pixels.
    fn page_width(&self, window: &Window, cx: &App) -> f32 {
        f32::from(window.viewport_size().width - self.reserved_w) / kit::rem_scale(cx)
    }

    /// Panel width in design pixels ([`kit::rpx`]): dragged, remembered, or
    /// the default share, clamped so the chat keeps its room.
    fn turn_diff_width(&self, window: &Window, cx: &App) -> f32 {
        let page = self.page_width(window, cx);
        let default = (page * DEFAULT_SHARE).min(CHAT_MAX);
        let max = (page - MIN_CHAT_W - SEPARATOR_W).max(MIN_W);
        self.items
            .turn_diff
            .live_width
            .or(self.store.read(cx).prefs().widths.turn_diff_width)
            .unwrap_or(default)
            .clamp(MIN_W, max)
    }

    fn finish_turn_diff_resize(&mut self, cx: &mut Context<Self>) {
        self.items.turn_diff.drag = None;
        if let Some(width) = self.items.turn_diff.live_width.take() {
            self.store.update(cx, |s, cx| {
                s.update_prefs(|p| p.widths.turn_diff_width = Some(width.round()), cx)
            });
        }
        cx.notify();
    }

    /// Make the viewer show the open turn: built when the turn opens, its
    /// files replaced only when the turn's edit calls changed. No diff work
    /// happens otherwise, so scrolling and re-rendering are free.
    fn sync_turn_diff(&mut self, range: std::ops::Range<usize>, cx: &mut Context<Self>) {
        let Some(key) = self.items.turn_diff.open.clone() else {
            return;
        };
        let layout = self.diff_layout(cx);
        let Some(view) = self.view(cx) else {
            return;
        };
        let signature = view.turn_signature(range.clone());
        let fresh = self
            .items
            .turn_diff
            .view
            .as_ref()
            .is_none_or(|v| v.key != key || v.diff.signature != signature);
        if fresh {
            let patch = view.turn_patch(range);
            let cwd = view.cwd.clone();
            match self.items.turn_diff.view.as_mut().filter(|v| v.key == key) {
                Some(v) => v.diff.set_patch(&patch, signature, &cwd, cx),
                None => {
                    self.items.turn_diff.view = Some(TurnDiffView {
                        key,
                        diff: DiffView::new(&patch, signature, layout, &cwd, cx),
                    })
                }
            }
        }
        if let Some(v) = self.items.turn_diff.view.as_mut() {
            v.diff.sync(layout, cx);
        }
    }

    /// Put the open turn diff beside `chat`, behind a draggable separator.
    pub(super) fn with_turn_diff(
        &mut self,
        chat: AnyElement,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let Some(range) = self.turn_diff_range(cx) else {
            if self.items.turn_diff.open.is_some() {
                // The turn is gone: nothing to come back to.
                self.items.turn_diff.open = None;
            }
            self.items.turn_diff.view = None;
            return chat;
        };
        self.sync_turn_diff(range, cx);
        let p = self.palette(cx);
        let width = self.turn_diff_width(window, cx);
        let page = self.page_width(window, cx);
        if page < LEAST_CHAT_W + SEPARATOR_W + MIN_W {
            // No room for both: the diff has the page until it is closed.
            return self.turn_diff_panel(page, &p, cx).into_any_element();
        }
        let dragging = self.items.turn_diff.drag.is_some();
        h_flex()
            .size_full()
            .when(dragging, |el| el.cursor_col_resize())
            .child(div().flex_1().min_w_0().h_full().child(chat))
            .child(self.turn_diff_separator(width, dragging, &p, cx))
            .child(self.turn_diff_panel(width, &p, cx))
            .into_any_element()
    }

    /// The line between chat and panel; it drags the panel's width.
    fn turn_diff_separator(
        &self,
        width: f32,
        dragging: bool,
        p: &Palette,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        separator("turn-diff-separator", dragging, p)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, ev: &MouseDownEvent, _, cx| {
                    this.items.turn_diff.drag = Some((ev.position.x, width));
                    cx.notify();
                }),
            )
            .on_drag_move(
                cx.listener(|this, ev: &DragMoveEvent<ResizeDrag>, window, cx| {
                    let Some((x, start)) = this.items.turn_diff.drag else {
                        return;
                    };
                    // Dragging left widens the panel.
                    let moved = f32::from(x - ev.event.position.x) / kit::rem_scale(cx);
                    let wanted = start + moved;
                    this.items.turn_diff.live_width = Some(wanted);
                    let clamped = this.turn_diff_width(window, cx);
                    this.items.turn_diff.live_width = Some(clamped);
                    cx.notify();
                }),
            )
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.finish_turn_diff_resize(cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.items.turn_diff.drag.is_some() {
                        this.finish_turn_diff_resize(cx);
                    }
                }),
            )
    }

    fn turn_diff_panel(&self, width: f32, p: &Palette, cx: &mut Context<Self>) -> impl IntoElement {
        let header = self.panel_header(p, cx);
        let diff = self.items.turn_diff.view.as_ref().map(|v| &v.diff);
        let body = match diff.filter(|d| d.files > 0) {
            Some(diff) => div()
                .id("turn-diff-body")
                .debug_selector(|| "turn-diff-body".into())
                .size_full()
                .child(
                    diff.element(
                        p,
                        kit::mono_family(cx),
                        kit::mono_px(cx, super::session_view::CODE_PX),
                        false,
                        false,
                    )
                    .size_full(),
                )
                .into_any_element(),
            None => div()
                .id("turn-diff-body")
                .debug_selector(|| "turn-diff-empty".into())
                .size_full()
                .child(div().px_3().py_2p5().text_xs().text_color(p.muted).child(
                    "Diff preview unavailable. The saved tool calls do not contain \
                     enough source content to display these changes.",
                ))
                .into_any_element(),
        };
        div()
            .flex_none()
            .w(kit::rpx(width))
            .h_full()
            .pr_1p5()
            .pb_3()
            .child(
                v_flex()
                    .id("turn-diff-panel")
                    .relative()
                    .size_full()
                    .rounded(kit::rpx(12.))
                    .bg(p.surface)
                    .overflow_hidden()
                    .child(header)
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(body),
                    )
                    // GPUI clips to rectangles: scrolled rows would show
                    // square corners past the rounding. Last child, so it
                    // paints over everything else.
                    .child(kit::corner_mask(12., p.bg)),
            )
    }

    /// Slim bar on top of the panel: what the turn changed, then the layout
    /// toggle, fold-all and close, as the app's small icon buttons.
    fn panel_header(&self, p: &Palette, cx: &mut Context<Self>) -> AnyElement {
        let diff = self.items.turn_diff.view.as_ref().map(|v| &v.diff);
        let count = diff.map_or(0, |d| d.files);
        let (added, removed) = diff.map_or((0, 0), |d| (d.added, d.removed));
        // Any folded file makes the control expand; only when all show, it folds.
        let any_collapsed = diff.is_some_and(|d| d.any_collapsed(cx));
        let layout = self.diff_layout(cx);
        h_flex()
            .flex_none()
            .h(kit::rpx(HEADER_H))
            .pl_3()
            .pr_1p5()
            .gap_2()
            .border_b_1()
            .border_color(p.border)
            .child(kit::icon(IconName::Diff, 14., p.dim))
            .child(
                h_flex()
                    .id("turn-diff-summary")
                    .flex_1()
                    .min_w_0()
                    .gap_2()
                    .text_size(kit::rpx(12.5))
                    .child(div().font_medium().text_color(p.text).child(match count {
                        0 => "Turn changes".to_string(),
                        1 => "1 file".to_string(),
                        n => format!("{n} files"),
                    }))
                    .when(count > 0, |el| {
                        el.child(
                            h_flex()
                                .gap_1p5()
                                .font_family(kit::mono_family(cx))
                                .text_size(kit::mono_px(cx, 11.))
                                .font_semibold()
                                .child(div().text_color(p.success).child(format!("+{added}")))
                                .child(div().text_color(p.danger).child(format!("-{removed}"))),
                        )
                    }),
            )
            .when(count > 0, |el| {
                el.child(
                    div().debug_selector(|| "turn-diff-layout".into()).child(
                        kit::icon_button(
                            "turn-diff-layout",
                            match layout {
                                DiffLayout::Unified => IconName::Columns2,
                                DiffLayout::Split => IconName::Rows2,
                            },
                            match layout {
                                DiffLayout::Unified => "Split layout",
                                DiffLayout::Split => "Unified layout",
                            },
                        )
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            this.set_diff_layout(layout.toggled(), cx);
                        })),
                    ),
                )
            })
            .when(count > 1, |el| {
                el.child(
                    div().debug_selector(|| "turn-diff-fold".into()).child(
                        kit::icon_button(
                            "turn-diff-fold",
                            if any_collapsed {
                                IconName::ChevronsUpDown
                            } else {
                                IconName::ChevronsDownUp
                            },
                            if any_collapsed {
                                "Expand all files"
                            } else {
                                "Collapse all files"
                            },
                        )
                        .xsmall()
                        .on_click(cx.listener(move |this, _, _, cx| {
                            if let Some(v) = &this.items.turn_diff.view {
                                v.diff.set_all_collapsed(!any_collapsed, cx);
                            }
                            cx.notify();
                        })),
                    ),
                )
            })
            .child(
                div().debug_selector(|| "turn-diff-close".into()).child(
                    kit::icon_button("turn-diff-close", IconName::X, "Close turn diff (Esc)")
                        .xsmall()
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.items.turn_diff.open = None;
                            cx.notify();
                        })),
                ),
            )
            .into_any_element()
    }

    /// Choose the layout of every diff and remember it with the app's other
    /// preferences. Live viewers follow it when they render.
    pub(super) fn set_diff_layout(&mut self, layout: DiffLayout, cx: &mut Context<Self>) {
        self.store.update(cx, |s, cx| {
            s.update_prefs(|p| p.diff_layout = Some(layout), cx)
        });
        cx.notify();
    }
}

#[cfg(test)]
mod tests {
    use gpui_kit::AppContext as _;
    use serde_json::json;

    use super::super::{Page, QmtApp};
    use super::MIN_W;
    use crate::session::SessionView;

    struct Harness {
        handle: gpui_kit::AnyWindowHandle,
        app: gpui_kit::Entity<QmtApp>,
    }

    /// The open session: prompt u1, two edits, a reply (turn closing at item
    /// 2), then prompt u2 with its reply.
    fn harness(cx: &mut gpui_kit::TestAppContext) -> Harness {
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut view = SessionView::new("test-agent", "s", "/w", "Source");
        let text = |kind: &str, id: &str, text: &str| {
            json!({ "sessionUpdate": kind, "messageId": id,
                "content": { "type": "text", "text": text } })
        };
        view.apply(&text("user_message_chunk", "u1", "change things"));
        view.apply(&crate::session::undo_tests::edit(
            "t1", "a.rs", "a\n", "b\nc\n",
        ));
        view.apply(&crate::session::undo_tests::edit(
            "t2",
            "b.rs",
            "",
            "1\n2\n3\n4\n5\n",
        ));
        view.apply(&text("agent_message_chunk", "r1", "done"));
        view.apply(&text("user_message_chunk", "u2", "thanks"));
        view.apply(&text("agent_message_chunk", "r2", "sure"));
        let store = crate::store::automations::schedule_ui_fixture();
        let main_view = view;
        let store = cx.update(|cx| {
            cx.new(|cx| {
                let mut store = store;
                store.install_main_for_test(main_view, cx);
                store
            })
        });
        let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
            cx.new(|cx| QmtApp::new(store, window, cx))
        });
        Harness { handle, app }
    }

    #[gpui_kit::test]
    fn the_pill_toggles_the_turn_diff(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let h = harness(cx);
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                // Item 2 closes the first turn.
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(2, cx));
                assert_eq!(app.pane.read(cx).turn_diff_range(cx), Some(0..3));
            });
            window.render_frame(cx);
            h.app.update(cx, |app, cx| {
                // The header says `2 files +7 -1`, and lists the files in
                // the order the turn touched them with their own counts.
                let pane = app.pane.read(cx);
                let diff = &pane
                    .items
                    .turn_diff
                    .view
                    .as_ref()
                    .expect("the panel is built")
                    .diff;
                assert_eq!((diff.files, diff.added, diff.removed), (2, 7, 1));
                let state = diff.state.read(cx);
                let counts: Vec<_> = state
                    .files()
                    .iter()
                    .map(|f| (f.path().to_string(), f.additions(), f.deletions()))
                    .collect();
                assert_eq!(counts, [("f0".to_string(), 2, 1), ("f1".to_string(), 5, 0)]);
                // The same pill closes it.
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(2, cx));
                assert!(app.pane.read(cx).items.turn_diff.open.is_none());
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(2, cx));
                // Escape closes it once no popover or dialog is open.
                assert!(app.close_topmost(cx));
                assert!(app.pane.read(cx).items.turn_diff.open.is_none());
                assert!(!app.close_topmost(cx));
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_running_turn_has_its_pill_and_live_diff(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let h = harness(cx);
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                {
                    app.edit_main_for_test(cx, |view| {
                        view.apply(
                            &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u3",
                        "content": { "type": "text", "text": "more" } }),
                        );
                        view.apply(&crate::session::undo_tests::edit("t3", "c.rs", "", "e\n"));
                        view.prompting = true;
                    });
                }
            });
            window.render_frame(cx);
        })
        .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
        // Items: u1, edits, r1, u2, r2, u3, edit t3 (6, still running).
        assert!(
            vcx.debug_bounds("diff-pill-6").is_some(),
            "live turn shows its pill"
        );
        assert!(vcx.debug_bounds("diff-pill-2").is_some());
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(6, cx));
                assert_eq!(app.pane.read(cx).turn_diff_range(cx), Some(5..7));
                // A new edit while it runs joins the open panel.
                {
                    app.edit_main_for_test(cx, |view| {
                        view.apply(&crate::session::undo_tests::edit("t4", "d.rs", "", "f\n"));
                    });
                }
                let range = app.pane.read(cx).turn_diff_range(cx).unwrap();
                let patch = app.main_view(cx).unwrap().turn_patch(range);
                assert_eq!(patch.files.len(), 2);
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn a_gone_turn_closes_the_panel(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let h = harness(cx);
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(2, cx));
                let other = app.store.update(cx, |s, cx| {
                    s.adopt_for_test(SessionView::new("test-agent", "other", "/w", "Other"), cx)
                });
                app.pane.update(cx, |pane, cx| pane.show(other, cx));
            });
            window.render_frame(cx);
            h.app.update(cx, |app, cx| {
                assert!(app.pane.read(cx).items.turn_diff.open.is_none())
            });
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn the_mouse_drags_the_separator(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        use gpui_kit::{Modifiers, MouseButton, point, px};
        let h = harness(cx);
        let (start, vw) = cx
            .update_window(h.handle, |_, window, cx| {
                h.app.update(cx, |app, cx| {
                    app.go(Page::Session, cx);
                    app.pane.update(cx, |p, cx| p.toggle_turn_diff(2, cx));
                });
                window.render_frame(cx);
                let vw = f32::from(window.viewport_size().width);
                (
                    h.app
                        .update(cx, |app, cx| app.pane.read(cx).turn_diff_width(window, cx)),
                    vw,
                )
            })
            .unwrap();
        let mut vcx = gpui_kit::VisualTestContext::from_window(h.handle, cx);
        // The separator's hairline sits just left of the panel.
        let x = vw - start - super::SEPARATOR_W / 2.;
        let at = |x: f32| point(px(x), px(300.));
        vcx.simulate_mouse_move(at(x), None, Modifiers::none());
        vcx.simulate_mouse_down(at(x), MouseButton::Left, Modifiers::none());
        for step in 1..=4 {
            vcx.simulate_mouse_move(
                at(x - 20. * step as f32),
                MouseButton::Left,
                Modifiers::none(),
            );
        }
        vcx.simulate_mouse_up(at(x - 80.), MouseButton::Left, Modifiers::none());
        vcx.run_until_parked();
        cx.update(|cx| {
            let saved = h.app.read(cx).store.read(cx).prefs().widths.turn_diff_width;
            assert_eq!(saved, Some((start + 80.).round()));
        });
    }

    #[gpui_kit::test]
    fn dragging_the_separator_resizes_and_remembers(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let h = harness(cx);
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(2, cx));
                let page = f32::from(window.viewport_size().width - app.pane.read(cx).reserved_w);
                let default = app.pane.read(cx).turn_diff_width(window, cx);
                assert_eq!(default, (page * 0.44).clamp(MIN_W, super::CHAT_MAX));
                // A drag 60px to the left widens the panel by 60px…
                app.pane.update(cx, |p, _| {
                    p.items.turn_diff.drag = Some((gpui_kit::px(500.), default));
                    p.items.turn_diff.live_width = Some(default + 60.);
                });
                let live = app.pane.read(cx).turn_diff_width(window, cx);
                app.pane.update(cx, |p, cx| p.finish_turn_diff_resize(cx));
                assert_eq!(
                    app.store.read(cx).prefs().widths.turn_diff_width,
                    Some(live.round())
                );
                assert!(
                    app.pane.read(cx).items.turn_diff.drag.is_none()
                        && app.pane.read(cx).items.turn_diff.live_width.is_none()
                );
                // …and is kept for the next panel; it never squeezes the chat.
                assert_eq!(app.pane.read(cx).turn_diff_width(window, cx), live.round());
                app.store.update(cx, |s, cx| {
                    s.update_prefs(|p| p.widths.turn_diff_width = Some(99_999.), cx)
                });
                assert!(app.pane.read(cx).turn_diff_width(window, cx) < page);
            });
            window.render_frame(cx);
        })
        .unwrap();
    }

    /// The widest sidebar makes room for the panel while it is open, also at
    /// a large interface size, and takes it back afterwards.
    #[gpui_kit::test]
    fn an_open_panel_narrows_a_wide_sidebar(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let h = harness(cx);
        cx.update_window(h.handle, |_, window, cx| {
            let mut widths = |open: bool, cx: &mut gpui_kit::App| {
                h.app.update(cx, |app, cx| {
                    app.go(Page::Session, cx);
                    if app.pane.read(cx).turn_diff_range(cx).is_some() != open {
                        app.pane.update(cx, |p, cx| p.toggle_turn_diff(2, cx));
                    }
                });
                window.render_frame(cx);
                let sidebar = f32::from(h.app.read(cx).sidebar_width(cx));
                let window_w = f32::from(window.viewport_size().width);
                let panel = h.app.read(cx).pane.read(cx).turn_diff_width(window, cx);
                (sidebar, window_w - sidebar - panel - super::SEPARATOR_W)
            };
            h.app.update(cx, |app, cx| {
                app.store.update(cx, |s, cx| {
                    s.update_prefs(|p| p.widths.sidebar_width = Some(5_000.), cx)
                })
            });
            let (wide, _) = widths(false, cx);
            let (narrow, chat) = widths(true, cx);
            assert!(narrow < wide, "{narrow} {wide}");
            assert!(chat >= 399., "the chat has {chat}");
            assert_eq!(widths(false, cx).0, wide);
        })
        .unwrap();
    }

    // ---- the viewer ----

    use gpui_kit::component::diff::{
        DiffLinePosition, DiffLineRange, DiffMode, DiffSide, DiffState,
    };
    use gpui_kit::{Entity, VisualTestContext};

    /// The session's open panel for the turn closing at item 2, drawn.
    fn open_panel(cx: &mut gpui_kit::TestAppContext, h: &Harness) -> Entity<DiffState> {
        use gpui_kit::test::TestWindowExt as _;
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(2, cx));
            });
            window.render_frame(cx);
            window.render_frame(cx);
        })
        .unwrap();
        state_of(cx, h)
    }

    fn state_of(cx: &mut gpui_kit::TestAppContext, h: &Harness) -> Entity<DiffState> {
        cx.update(|cx| {
            h.app
                .read(cx)
                .pane
                .read(cx)
                .items
                .turn_diff
                .view
                .as_ref()
                .expect("the panel's viewer")
                .diff
                .state
                .clone()
        })
    }

    fn draw(cx: &mut gpui_kit::TestAppContext, h: &Harness) {
        use gpui_kit::test::TestWindowExt as _;
        for _ in 0..3 {
            cx.run_until_parked();
            cx.update_window(h.handle, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
    }

    /// Replace the open session's turn with one edit of `path`.
    fn big_turn(cx: &mut gpui_kit::TestAppContext, h: &Harness, edits: &[(&str, &str, String)]) {
        cx.update_window(h.handle, |_, _, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.edit_main_for_test(cx, |view| {
                    view.apply(
                        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u3",
                            "content": { "type": "text", "text": "big" } }),
                    );
                    for (id, path, new) in edits {
                        view.apply(&crate::session::undo_tests::edit(id, path, "", new));
                    }
                });
                // The turn closing at the last edit.
                let end = app.main_view(cx).unwrap().items.len() - 1;
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(end, cx));
            });
        })
        .unwrap();
        draw(cx, h);
    }

    // desktop-diff-view / Turn without displayable changes
    #[gpui_kit::test]
    fn turn_without_displayable_changes(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update_window(h.handle, |_, _, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.edit_main_for_test(cx, |view| {
                    view.apply(
                        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u3",
                            "content": { "type": "text", "text": "edit" } }),
                    );
                    // An edit loaded without its arguments or diffs.
                    view.apply(&json!({ "sessionUpdate": "tool_call", "toolCallId": "t5",
                        "title": "edit", "kind": "edit", "status": "completed" }));
                });
                let end = app.main_view(cx).unwrap().items.len() - 1;
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(end, cx));
            });
        })
        .unwrap();
        draw(cx, &h);
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        assert!(vcx.debug_bounds("turn-diff-empty").is_some(), "the note");
        cx.update(|cx| {
            let pane = h.app.read(cx).pane.read(cx);
            assert_eq!(pane.items.turn_diff.view.as_ref().unwrap().diff.files, 0);
        });
    }

    // desktop-diff-view / Collapse one file
    #[gpui_kit::test]
    fn collapse_one_file(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let state = open_panel(cx, &h);
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let header = vcx.debug_bounds("diff-header-a.rs").expect("a.rs header");
        vcx.simulate_click(header.center(), gpui_kit::Modifiers::none());
        draw(cx, &h);
        cx.update(|cx| {
            let state = state.read(cx);
            // Files are named by section key, not by path: a.rs is `f0`.
            assert!(state.is_file_collapsed("f0"));
            assert!(!state.is_file_collapsed("f1"));
        });
    }

    // desktop-diff-view / Collapse all files
    #[gpui_kit::test]
    fn collapse_all_files(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let state = open_panel(cx, &h);
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let fold = vcx.debug_bounds("turn-diff-fold").expect("fold button");
        vcx.simulate_click(fold.center(), gpui_kit::Modifiers::none());
        cx.update(|cx| {
            let state = state.read(cx);
            assert!(
                state
                    .files()
                    .iter()
                    .all(|f| state.is_file_collapsed(f.path()))
            );
        });
        // The same button expands them again.
        draw(cx, &h);
        let fold = vcx.debug_bounds("turn-diff-fold").unwrap();
        vcx.simulate_click(fold.center(), gpui_kit::Modifiers::none());
        cx.update(|cx| {
            let state = state.read(cx);
            assert!(
                state
                    .files()
                    .iter()
                    .all(|f| !state.is_file_collapsed(f.path()))
            );
        });
        let close = vcx.debug_bounds("turn-diff-close").unwrap();
        vcx.simulate_click(close.center(), gpui_kit::Modifiers::none());
        cx.update(|cx| assert!(h.app.read(cx).pane.read(cx).items.turn_diff.open.is_none()));
    }

    // desktop-diff-view / Files fold from their header: the control expands
    // all files once any is collapsed.
    #[gpui_kit::test]
    fn the_fold_control_expands_when_only_some_files_are_folded(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let state = open_panel(cx, &h);
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let header = vcx.debug_bounds("diff-header-a.rs").expect("a.rs header");
        vcx.simulate_click(header.center(), gpui_kit::Modifiers::none());
        draw(cx, &h);
        cx.update(|cx| assert!(state.read(cx).is_file_collapsed("f0")));
        let fold = vcx.debug_bounds("turn-diff-fold").expect("fold button");
        vcx.simulate_click(fold.center(), gpui_kit::Modifiers::none());
        cx.update(|cx| {
            let state = state.read(cx);
            assert!(
                state
                    .files()
                    .iter()
                    .all(|f| !state.is_file_collapsed(f.path())),
                "one folded file of two: the control expands"
            );
        });
    }

    // desktop-diff-view / Scrolling through a long file
    #[gpui_kit::test]
    fn scrolling_through_a_long_file(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let long: String = (0..300).map(|i| format!("line {i}\n")).collect();
        big_turn(
            cx,
            &h,
            &[("t9", "long.rs", long), ("t10", "after.rs", "x\n".into())],
        );
        let state = state_of(cx, &h);
        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state.scroll_to_line(
                    DiffLinePosition::new("long.rs", DiffSide::Modified, 150),
                    cx,
                )
            })
        });
        draw(cx, &h);
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let body = vcx.debug_bounds("turn-diff-body").expect("panel body");
        let header = vcx
            .debug_bounds("diff-header-long.rs")
            .expect("the first file's header stays visible");
        assert!(
            header.top() >= body.top() && header.top() < body.top() + gpui_kit::px(48.),
            "header {header:?} at the top of {body:?}"
        );
    }

    // Design D2: a running turn that gains an edit keeps the panel at the
    // file that was at the top (its header; the exact line is not kept).
    #[gpui_kit::test]
    fn a_new_edit_keeps_the_file_at_the_top(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{Modifiers, ScrollDelta, ScrollEvent, point, px};
        let h = harness(cx);
        let long: String = (0..300).map(|i| format!("line {i}\n")).collect();
        big_turn(
            cx,
            &h,
            &[
                ("t9", "first.rs", long.clone()),
                ("t10", "second.rs", long.clone()),
            ],
        );
        let state = state_of(cx, &h);
        cx.update(|cx| state.update(cx, |state, cx| state.scroll_to_file("f1", cx)));
        draw(cx, &h);
        // Into the second file's lines: its header is the pinned one.
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let body = vcx.debug_bounds("turn-diff-body").unwrap();
        vcx.simulate_event(ScrollEvent {
            position: body.center(),
            delta: ScrollDelta::Pixels(point(px(0.), px(-120.))),
            modifiers: Modifiers::none(),
            ..Default::default()
        });
        draw(cx, &h);
        let top = |cx: &mut gpui_kit::TestAppContext| {
            cx.update(|cx| {
                let pane = h.app.read(cx).pane.read(cx);
                pane.items.turn_diff.view.as_ref().unwrap().diff.top_file()
            })
        };
        assert_eq!(top(cx).as_deref(), Some("f1"));

        // The turn is still running and writes another file.
        cx.update_window(h.handle, |_, _, cx| {
            h.app.update(cx, |app, cx| {
                app.edit_main_for_test(cx, |view| {
                    view.prompting = true;
                    view.apply(&crate::session::undo_tests::edit(
                        "t11", "third.rs", "", "z\n",
                    ));
                });
            });
        })
        .unwrap();
        draw(cx, &h);
        cx.update(|cx| {
            let pane = h.app.read(cx).pane.read(cx);
            assert_eq!(
                pane.items.turn_diff.view.as_ref().unwrap().diff.files,
                3,
                "rebuilt"
            );
        });
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let body = vcx.debug_bounds("turn-diff-body").unwrap();
        let header = vcx
            .debug_bounds("diff-header-second.rs")
            .expect("the second file is still in view");
        assert!(
            header.top() >= body.top() && header.top() < body.top() + px(48.),
            "header {header:?} at the top of {body:?}"
        );
        assert_eq!(top(cx).as_deref(), Some("f1"));
    }

    // desktop-diff-view / Scrolling does not recompute diffs
    #[gpui_kit::test]
    fn scrolling_does_not_recompute_diffs(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::{Modifiers, ScrollDelta, ScrollEvent, point, px};
        let h = harness(cx);
        let long: String = (0..300).map(|i| format!("line {i}\n")).collect();
        let before = crate::session::patch::BUILDS.with(|b| b.get());
        big_turn(cx, &h, &[("t9", "long.rs", long)]);
        let built = crate::session::patch::BUILDS.with(|b| b.get());
        assert_eq!(built, before + 1, "built once when the panel opened");
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let body = vcx.debug_bounds("turn-diff-body").unwrap();
        for _ in 0..10 {
            vcx.simulate_event(ScrollEvent {
                position: body.center(),
                delta: ScrollDelta::Pixels(point(px(0.), px(-60.))),
                modifiers: Modifiers::none(),
                ..Default::default()
            });
            draw(cx, &h);
        }
        assert_eq!(crate::session::patch::BUILDS.with(|b| b.get()), built);
    }

    // desktop-diff-view / Turn that wrote a large file
    #[gpui_kit::test]
    fn turn_that_wrote_a_large_file(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let huge: String = (0..20_000).map(|i| format!("let v{i} = {i};\n")).collect();
        big_turn(cx, &h, &[("t9", "huge.rs", huge)]);
        let (plain, language, inline) = cx.update(|cx| {
            let pane = h.app.read(cx).pane.read(cx);
            let diff = &pane.items.turn_diff.view.as_ref().unwrap().diff;
            let state = diff.state.read(cx);
            (
                diff.plain.clone(),
                state.files()[0].language(),
                state.inline_unit(),
            )
        });
        assert_eq!(plain.len(), 1, "no colours for a file over the limit");
        assert_eq!(language.as_ref(), "text");
        // Word emphasis stays on for the viewer's other files; it is bounded
        // per line (design D5), and a creation pairs no lines.
        assert_eq!(
            inline,
            Some(gpui_kit::component::diff::DiffInlineUnit::Word)
        );
        // Count the rows the panel's viewer lays out, through the test
        // hook on a marker on each of the first 300 lines.
        let rows = std::rc::Rc::new(std::cell::Cell::new(0usize));
        super::super::diff_view::probe::ROWS.with(|r| *r.borrow_mut() = Some(rows.clone()));
        {
            use gpui_kit::test::TestWindowExt as _;
            cx.update_window(h.handle, |_, window, cx| {
                window.refresh();
                window.render_frame(cx);
            })
            .unwrap();
        }
        draw(cx, &h);
        // One more frame, counted alone.
        rows.set(0);
        {
            use gpui_kit::test::TestWindowExt as _;
            cx.update_window(h.handle, |_, window, cx| {
                window.refresh();
                window.render_frame(cx);
            })
            .unwrap();
        }
        let shown = rows.get();
        assert!(shown > 0, "the first lines show at once");
        assert!(shown <= 120, "{shown} of 300 rows laid out for the panel");
    }

    // desktop-diff-view / Colours arrive after the lines
    #[gpui_kit::test]
    fn colours_arrive_after_the_lines(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let state = open_panel(cx, &h);
        // The lines are laid out before any colour is prepared…
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let before = vcx
            .debug_bounds("diff-header-b.rs")
            .expect("rows are shown");
        // …and preparing them moves nothing.
        draw(cx, &h);
        let after = vcx.debug_bounds("diff-header-b.rs").unwrap();
        assert_eq!(before, after);
        cx.update(|cx| assert_eq!(state.read(cx).files().len(), 2));
    }

    // desktop-diff-view / Unchanged middle of a file
    #[gpui_kit::test]
    fn unchanged_middle_of_a_file(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let old: String = (1..=250).map(|i| format!("line {i}\n")).collect();
        let new = old
            .replace("line 10\n", "ten\n")
            .replace("line 200\n", "two hundred\n");
        cx.update_window(h.handle, |_, _, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.edit_main_for_test(cx, |view| {
                    view.apply(
                        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u3",
                            "content": { "type": "text", "text": "mid" } }),
                    );
                    view.apply(&crate::session::undo_tests::edit(
                        "t9", "mid.rs", &old, &new,
                    ));
                });
                let end = app.main_view(cx).unwrap().items.len() - 1;
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(end, cx));
            });
        })
        .unwrap();
        draw(cx, &h);
        let state = state_of(cx, &h);
        cx.update(|cx| {
            let state = state.read(cx);
            // Three lines around each change are shown; the run between
            // them is in the patch, folded, for a click to open.
            assert_eq!(state.context_lines(), Some(3));
            let file = &state.files()[0];
            assert_eq!(file.source_lines().count(), 249 + 2 + 1 - 1 + 1 - 1 + 1);
            assert!(state.has_line(&DiffLinePosition::new("f0", DiffSide::Modified, 100)));
        });
    }

    // desktop-diff-view / One word renamed
    #[gpui_kit::test]
    fn one_word_renamed(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update_window(h.handle, |_, _, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.edit_main_for_test(cx, |view| {
                    view.apply(
                        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u3",
                            "content": { "type": "text", "text": "rename" } }),
                    );
                    view.apply(&crate::session::undo_tests::edit(
                        "t9",
                        "r.rs",
                        "let total = 1;\n",
                        "let count = 1;\n",
                    ));
                });
                let end = app.main_view(cx).unwrap().items.len() - 1;
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(end, cx));
            });
        })
        .unwrap();
        draw(cx, &h);
        let state = state_of(cx, &h);
        cx.update(|cx| {
            // The viewer pairs the removed and the added line and marks the
            // words that differ, in words (not characters).
            assert_eq!(
                state.read(cx).inline_unit(),
                Some(gpui_kit::component::diff::DiffInlineUnit::Word)
            );
            let file = &state.read(cx).files()[0];
            assert_eq!((file.additions(), file.deletions()), (1, 1));
        });
    }

    // desktop-diff-view / Copy two added lines
    #[gpui_kit::test]
    fn copy_two_added_lines(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update_window(h.handle, |_, _, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                app.edit_main_for_test(cx, |view| {
                    view.apply(
                        &json!({ "sessionUpdate": "user_message_chunk", "messageId": "u3",
                            "content": { "type": "text", "text": "two" } }),
                    );
                    view.apply(&crate::session::undo_tests::edit(
                        "t9",
                        "c.rs",
                        "",
                        "a = 1\nb = 2\n",
                    ));
                });
                let end = app.main_view(cx).unwrap().items.len() - 1;
                app.pane.update(cx, |p, cx| p.toggle_turn_diff(end, cx));
            });
        })
        .unwrap();
        draw(cx, &h);
        let state = state_of(cx, &h);
        cx.update(|cx| {
            state.update(cx, |state, cx| {
                state.set_selected_lines(
                    Some(DiffLineRange::new("f0", DiffSide::Modified, 1, 2)),
                    cx,
                )
            });
            // The code only: no line numbers, no signs.
            assert_eq!(state.read(cx).selected_text(cx).trim_end(), "a = 1\nb = 2");
        });
        // The copy action puts it on the clipboard.
        cx.update_window(h.handle, |_, window, cx| {
            use gpui_kit::Focusable as _;
            let focus = state.read(cx).focus_handle(cx);
            window.focus(&focus, cx);
            window.dispatch_action(Box::new(gpui_kit::component::input::Copy), cx);
        })
        .unwrap();
        cx.run_until_parked();
        let copied = cx.read_from_clipboard().and_then(|c| c.text());
        assert_eq!(copied.as_deref().map(str::trim_end), Some("a = 1\nb = 2"));
    }

    // desktop-diff-view / Switch to split
    #[gpui_kit::test]
    fn switch_to_split(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let state = open_panel(cx, &h);
        cx.update(|cx| assert_eq!(state.read(cx).mode(), DiffMode::Unified));
        let mut vcx = VisualTestContext::from_window(h.handle, cx);
        let toggle = vcx.debug_bounds("turn-diff-layout").expect("layout button");
        vcx.simulate_click(toggle.center(), gpui_kit::Modifiers::none());
        draw(cx, &h);
        cx.update(|cx| {
            assert_eq!(state.read(cx).mode(), DiffMode::Split);
            let saved = h.app.read(cx).store.read(cx).prefs().diff_layout;
            assert_eq!(saved, Some(crate::store::DiffLayout::Split));
        });
    }

    // desktop-diff-view / Layout survives a restart
    #[gpui_kit::test]
    fn layout_survives_a_restart(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        // What the app saved, read back by the next start.
        let saved = {
            let prefs = crate::store::Prefs {
                diff_layout: Some(crate::store::DiffLayout::Split),
                ..Default::default()
            };
            serde_json::to_string(&prefs).unwrap()
        };
        let loaded: crate::store::Prefs = serde_json::from_str(&saved).unwrap();
        cx.update(|cx| {
            let store = h.app.read(cx).store.clone();
            store.update(cx, |s, cx| {
                s.update_prefs(|p| p.diff_layout = loaded.diff_layout, cx)
            });
        });
        let state = open_panel(cx, &h);
        cx.update(|cx| assert_eq!(state.read(cx).mode(), DiffMode::Split));
    }

    // desktop-diff-view / First start uses unified
    #[gpui_kit::test]
    fn first_start_uses_unified(cx: &mut gpui_kit::TestAppContext) {
        // A preferences file from before the layout existed.
        let loaded: crate::store::Prefs = serde_json::from_str("{}").unwrap();
        assert_eq!(loaded.diff_layout, None);
        let h = harness(cx);
        let state = open_panel(cx, &h);
        cx.update(|cx| assert_eq!(state.read(cx).mode(), DiffMode::Unified));
    }

    // desktop-diff-view / Rust file is coloured
    #[gpui_kit::test]
    fn rust_file_is_coloured(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            let theme = gpui_kit::component::Theme::global(cx)
                .highlight_theme
                .clone();
            // The viewer colours a file by its path's language, with the
            // highlighter code blocks use: the same colour for `fn`.
            let line = "fn main() {}";
            let diff = super::super::diff_view::highlighter(theme.clone())("rs", line);
            let fence = crate::highlight::highlight_code("rust", line, theme.as_ref());
            assert!(!diff.is_empty());
            assert_eq!(diff[0].0, 0..2, "the keyword");
            assert_eq!(diff[0].1.color, fence[0].1.color);
        });
        let state = open_panel(cx, &h);
        cx.update(|cx| {
            let lang = state.read(cx).files()[0].language();
            assert_eq!(lang.as_ref(), "rs", "from src/lib.rs's path");
        });
    }

    // desktop-diff-view / Unknown language is plain
    #[gpui_kit::test]
    fn unknown_language_is_plain(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        cx.update(|cx| {
            let theme = gpui_kit::component::Theme::global(cx)
                .highlight_theme
                .clone();
            let spans = super::super::diff_view::highlighter(theme)("unknownext", "fn main() {}");
            assert!(spans.is_empty());
        });
        big_turn(cx, &h, &[("t9", "notes.unknownext", "hello\n".into())]);
        let state = state_of(cx, &h);
        cx.update(|cx| assert_eq!(state.read(cx).files()[0].language().as_ref(), "unknownext"));
    }

    // desktop-diff-view / Theme change recolours
    #[gpui_kit::test]
    fn theme_change_recolours(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::test::TestWindowExt as _;
        let h = harness(cx);
        open_panel(cx, &h);
        let recolours = |cx: &mut gpui_kit::TestAppContext| {
            cx.update_window(h.handle, |_, window, cx| {
                window.refresh();
                window.render_frame(cx);
                h.app
                    .read(cx)
                    .pane
                    .read(cx)
                    .items
                    .turn_diff
                    .view
                    .as_ref()
                    .unwrap()
                    .diff
                    .recolours
            })
            .unwrap()
        };
        assert_eq!(recolours(cx), 0, "unchanged theme: nothing to do");
        cx.update(|cx| {
            crate::theme::apply(
                crate::theme::Appearance {
                    theme: crate::theme::ThemeId::resolve("solarized-light", false),
                    accent: crate::theme::Accent::Theme,
                },
                cx,
            )
        });
        assert_eq!(recolours(cx), 1, "light theme: colours set again");
        assert_eq!(recolours(cx), 1);
    }
}
