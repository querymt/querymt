//! "Fork into a new session" from a reply (desktop `SessionForkDialog`):
//! confirm what the fork keeps, then create it and open it.

use gpui_kit::assets::IconName;
use gpui_kit::component::{StyledExt as _, h_flex, v_flex};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::*;

use super::agents::modal_scrim;
use super::{QmtApp, kit};
use crate::session::ForkTarget;
use crate::session::open::SessionKey;
use crate::theme::palette;

/// The fork confirmation: what the fork keeps, and its progress.
pub(super) struct ForkDialog {
    /// The session forked: the one shown when the fork was asked for.
    pub(super) key: SessionKey,
    pub(super) target: ForkTarget,
    /// Title of the source session, for the description.
    source: String,
    pub(super) pending: bool,
    pub(super) error: Option<String>,
}

impl QmtApp {
    /// Ask before forking the open session from turn `turn` at `message_id`
    /// (desktop `openForkDialog`). Nothing is asked when that turn is gone or
    /// no longer forks there.
    pub(super) fn request_fork(&mut self, turn: &str, message_id: &str, cx: &mut Context<Self>) {
        let store = self.store.read(cx);
        let Some(skey) = self.main_key(cx) else {
            return;
        };
        if !store.session_supports_fork(&skey, cx) || store.fork_pending(&skey) {
            return;
        }
        let Some(view) = self.main_view(cx) else {
            return;
        };
        if view.loading || view.running() || view.undo_pending {
            return;
        }
        let Some(target) = view.fork_target_of(turn, message_id) else {
            return;
        };
        self.fork = Some(ForkDialog {
            key: skey,
            target,
            source: view.title.clone(),
            pending: false,
            error: None,
        });
        cx.notify();
    }

    /// Create the fork; the store opens it, then the dialog closes. A
    /// failure stays in the dialog.
    pub(super) fn confirm_fork(&mut self, cx: &mut Context<Self>) {
        let Some(dialog) = self.fork.as_mut().filter(|d| !d.pending) else {
            return;
        };
        // The message belongs to the session the fork was asked from, not
        // necessarily the one shown now.
        let skey = dialog.key.clone();
        let message_id = dialog.target.message_id.clone();
        let Some(task) = self
            .store
            .update(cx, |s, cx| s.fork_session_at(&skey, message_id, cx))
        else {
            dialog.error = Some("The session can't be forked right now.".into());
            cx.notify();
            return;
        };
        dialog.pending = true;
        dialog.error = None;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = task.await;
            let _ = this.update(cx, |this, cx| {
                // Only this request's dialog: another may have replaced it.
                let ours = this
                    .fork
                    .as_ref()
                    .is_some_and(|d| d.pending && d.key == skey);
                if !ours {
                    if let Err(err) = result {
                        tracing::warn!(error = %err, "fork failed");
                    }
                    return;
                }
                match result {
                    Ok(_) => this.fork = None,
                    // A retry is offered only over the session it forks.
                    Err(err) if this.main_key(cx).as_ref() == Some(&skey) => {
                        if let Some(dialog) = this.fork.as_mut() {
                            dialog.pending = false;
                            dialog.error = Some(err);
                        }
                    }
                    Err(err) => {
                        tracing::warn!(error = %err, "fork failed after the session changed");
                        this.fork = None;
                    }
                }
                cx.notify();
            });
        })
        .detach();
    }

    /// Escape / scrim: close unless the fork is being created.
    pub(super) fn close_fork_dialog(&mut self) -> bool {
        match &self.fork {
            Some(d) if d.pending => true,
            Some(_) => {
                self.fork = None;
                true
            }
            None => false,
        }
    }

    pub(super) fn render_fork_dialog(
        &self,
        radii: Corners<Pixels>,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let dialog = self.fork.as_ref()?;
        let p = *palette(cx);
        let pending = dialog.pending;
        let source = if dialog.source.trim().is_empty() {
            "this session"
        } else {
            dialog.source.as_str()
        };
        let section = |label: &'static str, text: String| {
            v_flex()
                .gap_1()
                .child(div().text_sm().font_medium().child(label))
                .child(
                    div()
                        .id(label)
                        .max_h(kit::rpx(140.))
                        .overflow_y_scroll()
                        .px_3()
                        .py_2()
                        .rounded(kit::rpx(10.))
                        .bg(p.chip)
                        .text_sm()
                        .text_color(p.muted)
                        .whitespace_normal()
                        .child(text),
                )
        };
        let target = &dialog.target;
        let prompt = if target.prompt.is_empty() {
            "Selected conversation boundary".to_string()
        } else {
            clip_text(&target.prompt)
        };
        let card = self
            .modal_card(&p)
            .w(kit::rpx(520.))
            .child(div().text_lg().font_semibold().child("Create a new fork?"))
            .child(div().text_sm().text_color(p.muted).child(format!(
                "A new independent session will branch from {source}. \
                 The source and current workspace stay unchanged."
            )))
            .child(section("Prompt", prompt))
            .when(
                target.includes_response && !target.response.is_empty(),
                |el| el.child(section("Included response", clip_text(&target.response))),
            )
            .when_some(dialog.error.clone(), |el, error| {
                el.child(
                    h_flex()
                        .gap_1p5()
                        .text_xs()
                        .text_color(p.danger)
                        .child(kit::icon(IconName::TriangleAlert, 13., p.danger))
                        .child(div().flex_1().min_w_0().child(error)),
                )
            })
            .child(
                h_flex()
                    .justify_end()
                    .gap_2()
                    .child(
                        kit::flat_btn("fork-cancel", !pending, true, &p)
                            .child("Cancel")
                            .when(!pending, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| {
                                    this.fork = None;
                                    cx.notify();
                                }))
                            }),
                    )
                    .child(
                        kit::accent_btn("fork-ok", !pending, true, &p)
                            .when(pending, |el| {
                                el.child(kit::spinner("fork-spin", 13., p.on_accent))
                            })
                            .child(if pending {
                                "Creating fork…"
                            } else {
                                "Create and open fork"
                            })
                            .when(!pending, |el| {
                                el.on_click(cx.listener(|this, _, _, cx| this.confirm_fork(cx)))
                            }),
                    ),
            );
        Some(self.centered(modal_scrim("scrim-fork", radii, &p), card, cx))
    }
}

/// Long prompts and replies: the first part is enough to recognise them.
fn clip_text(text: &str) -> String {
    const MAX: usize = 1200;
    match text.char_indices().nth(MAX) {
        Some((at, _)) => format!("{}…", text[..at].trim_end()),
        None => text.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use serde_json::{Value, json};

    use super::super::{Page, QmtApp};
    use crate::session::SessionView;

    struct Harness {
        handle: gpui_kit::AnyWindowHandle,
        app: gpui_kit::Entity<QmtApp>,
        rpc: std::rc::Rc<crate::rpc::RpcClient>,
        requests: async_channel::Receiver<String>,
    }

    /// Ask to fork the main session's turn closing at row `row`, as its
    /// fork button does.
    fn ask_fork(app: &mut QmtApp, row: usize, cx: &mut gpui_kit::Context<QmtApp>) {
        let (turn, message_id) = {
            let view = app.main_view(cx).expect("main view");
            (
                view.turn_key(row).expect("turn").to_owned(),
                view.fork_point(row).expect("fork point").to_owned(),
            )
        };
        app.request_fork(&turn, &message_id, cx);
    }

    /// The open session `s` with turns u1 → r-u1 and u2 → r-u2, on an agent
    /// that can fork.
    fn harness(cx: &mut gpui_kit::TestAppContext) -> Harness {
        let mut view = SessionView::new("test-agent", "s", "/w", "Source");
        for id in ["u1", "u2"] {
            view.apply(
                &json!({ "sessionUpdate": "user_message_chunk", "messageId": id,
                "content": { "type": "text", "text": format!("prompt {id}") } }),
            );
            view.apply(
                &json!({ "sessionUpdate": "agent_message_chunk", "messageId": format!("r-{id}"),
                "content": { "type": "text", "text": format!("reply {id}") } }),
            );
        }
        view.settle();
        harness_of(cx, view)
    }

    fn harness_of(cx: &mut gpui_kit::TestAppContext, view: SessionView) -> Harness {
        use gpui_kit::AppContext as _;
        cx.update(|cx| {
            gpui_kit::init(cx);
            crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        });
        let mut store = crate::store::automations::schedule_ui_fixture();
        let (rpc, requests) = store.rpc_for_test("test-agent");
        store
            .runtime_mut_for_test("test-agent")
            .catalog
            .can_fork_sessions = true;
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
        Harness {
            handle,
            app,
            rpc,
            requests,
        }
    }

    fn fork_request(h: &Harness, cx: &mut gpui_kit::TestAppContext) -> Value {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                ask_fork(app, 1, cx);
                let dialog = app.fork.as_ref().expect("fork dialog");
                assert_eq!(dialog.target.message_id, "r-u1");
                assert_eq!(dialog.target.prompt, "prompt u1");
            });
            window.render_frame(cx);
            h.app.update(cx, |app, cx| app.confirm_fork(cx));
            window.render_frame(cx);
            // Creating: the dialog stays open, and Escape keeps it.
            h.app.update(cx, |app, _| {
                assert!(app.fork.as_ref().is_some_and(|d| d.pending));
                assert!(app.close_fork_dialog() && app.fork.is_some());
            });
        })
        .unwrap();
        cx.run_until_parked();
        serde_json::from_str(&h.requests.try_recv().unwrap()).unwrap()
    }

    /// The dialog previews a reply without its agent-message header, with the
    /// indentation of the first line.
    #[gpui_kit::test]
    fn the_preview_keeps_an_indented_first_line(cx: &mut gpui_kit::TestAppContext) {
        use gpui_kit::AppContext as _;
        use gpui_kit::test::TestWindowExt as _;
        let mut view = SessionView::new("test-agent", "s", "/w", "Source");
        let text = "---\ntype: agent_message\nkind: answer\nfrom: a\nto: b\nmessage_id: m-1\n\
                    ---\n\n    first()\n    second()\n";
        for update in [
            json!({ "sessionUpdate": "user_message_chunk", "messageId": "u",
                "content": { "type": "text", "text": "prompt" } }),
            json!({ "sessionUpdate": "tool_call", "toolCallId": "t", "title": "Run shell",
                "kind": "execute", "status": "completed" }),
            json!({ "sessionUpdate": "agent_message_chunk", "messageId": "r",
                "content": { "type": "text", "text": text } }),
        ] {
            view.apply(&update);
        }
        view.settle();
        let row = view.items.len() - 1;
        let h = harness_of(cx, view);
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                ask_fork(app, row, cx);
            });
            window.render_frame(cx);
            let dialog = h.app.read(cx).fork.as_ref().expect("fork dialog");
            assert!(dialog.target.includes_response);
            let preview = super::clip_text(&dialog.target.response);
            assert_eq!(preview, "    first()\n    second()");
        })
        .unwrap();
    }

    #[gpui_kit::test]
    fn forking_a_reply_opens_the_fork(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let request = fork_request(&h, cx);
        assert_eq!(request["method"], "session/fork");
        assert_eq!(request["params"]["sessionId"], "s");
        assert_eq!(request["params"]["cwd"], "/w");
        assert_eq!(request["params"]["_meta"]["querymt"]["message_id"], "r-u1");
        h.rpc
            .handle(&json!({ "id": request["id"], "result": { "sessionId": "f1" } }).to_string());
        cx.run_until_parked();
        cx.update(|cx| {
            let app = h.app.read(cx);
            assert!(app.fork.is_none());
            let store = app.store.read(cx);
            let view = app.main_view(cx).unwrap();
            assert_eq!(
                (view.session_id.as_str(), view.title.as_str()),
                ("f1", "Fork of Source")
            );
            let fork = store.session_summary("test-agent", "f1").unwrap();
            assert_eq!(fork.parent.as_deref(), Some("s"));
            assert_eq!(fork.fork_origin.as_deref(), Some("user"));
            assert!(!store.fork_pending(&crate::session::open::SessionKey::new("test-agent", "s")));
        });
    }

    /// A fork or undo asked from session `s` (as a quick panel hand-off
    /// does) is dropped when another session is shown before it is
    /// confirmed: its message belongs to `s`, not to the new session.
    #[gpui_kit::test]
    fn confirmations_do_not_survive_a_session_change(cx: &mut gpui_kit::TestAppContext) {
        use crate::session::open::{SessionKey, SessionRef};
        use crate::ui::session_pane::SessionPaneEvent;
        use gpui_kit::AppContext as _;
        let h = harness(cx);
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                ask_fork(app, 1, cx);
                app.apply_pane_event(SessionPaneEvent::ConfirmUndo("u1".into()), window, cx);
                let dialog = app.fork.as_ref().expect("fork dialog");
                assert_eq!(dialog.key, SessionKey::new("test-agent", "s"));
                assert_eq!(
                    app.confirm_undo.as_ref().map(|(k, _)| k.clone()),
                    Some(SessionKey::new("test-agent", "s"))
                );
                // Showing the same session again keeps them.
                app.show_session(
                    SessionRef {
                        key: SessionKey::new("test-agent", "s"),
                        cwd: "/w".into(),
                        title: "Source".into(),
                    },
                    cx,
                );
                assert!(app.fork.is_some() && app.confirm_undo.is_some());
                // Another session: both are dropped.
                app.show_session(
                    SessionRef {
                        key: SessionKey::new("test-agent", "b"),
                        cwd: "/w".into(),
                        title: "Other".into(),
                    },
                    cx,
                );
                assert!(app.fork.is_none(), "the fork dialog is dropped");
                assert!(app.confirm_undo.is_none(), "the undo is dropped");
                // Confirming afterwards forks nothing.
                app.confirm_fork(cx);
            });
        })
        .unwrap();
        cx.run_until_parked();
        let forks: Vec<Value> = std::iter::from_fn(|| h.requests.try_recv().ok())
            .map(|text| serde_json::from_str(&text).unwrap())
            .filter(|r: &Value| r["method"] == "session/fork")
            .collect();
        assert!(forks.is_empty(), "no fork was sent: {forks:?}");
    }

    /// A hand-off names its turn and message: a turn that is gone, or no
    /// longer forks at that message, asks nothing.
    #[gpui_kit::test]
    fn a_fork_request_no_longer_matching_its_turn_asks_nothing(cx: &mut gpui_kit::TestAppContext) {
        use crate::ui::session_pane::SessionPaneEvent;
        use gpui_kit::AppContext as _;
        let h = harness(cx);
        cx.update_window(h.handle, |_, window, cx| {
            h.app.update(cx, |app, cx| {
                app.go(Page::Session, cx);
                let turn = app.main_view(cx).unwrap().turn_key(1).unwrap().to_owned();
                let event = |turn: &str, message_id: &str| SessionPaneEvent::Fork {
                    turn: turn.into(),
                    message_id: message_id.into(),
                };
                app.apply_pane_event(event(&turn, "r-u2"), window, cx);
                assert!(app.fork.is_none(), "another turn's message");
                app.apply_pane_event(event("gone", "r-u1"), window, cx);
                assert!(app.fork.is_none(), "a turn no longer shown");
                app.apply_pane_event(event(&turn, "r-u1"), window, cx);
                let dialog = app.fork.as_ref().expect("the turn itself");
                assert_eq!(dialog.target.message_id, "r-u1");
            });
        })
        .unwrap();
    }

    /// A fork still being created when another session is shown finishes
    /// on its own, but its failure is not offered for retry over that
    /// other session.
    #[gpui_kit::test]
    fn a_fork_failing_after_a_session_change_is_not_retried_there(
        cx: &mut gpui_kit::TestAppContext,
    ) {
        use crate::session::open::{SessionKey, SessionRef};
        let h = harness(cx);
        let request = fork_request(&h, cx);
        h.app.update(cx, |app, cx| {
            app.show_session(
                SessionRef {
                    key: SessionKey::new("test-agent", "b"),
                    cwd: "/w".into(),
                    title: "Other".into(),
                },
                cx,
            );
            assert!(
                app.fork.as_ref().is_some_and(|d| d.pending),
                "still creating"
            );
        });
        h.rpc.handle(
            &json!({ "id": request["id"], "error": { "code": -32603, "message": "boom" } })
                .to_string(),
        );
        cx.run_until_parked();
        cx.update(|cx| assert!(h.app.read(cx).fork.is_none(), "no retry over b"));
    }

    #[gpui_kit::test]
    fn a_failed_fork_stays_in_the_dialog(cx: &mut gpui_kit::TestAppContext) {
        let h = harness(cx);
        let request = fork_request(&h, cx);
        h.rpc.handle(
            &json!({ "id": request["id"], "error": { "code": -32603, "message": "boom" } })
                .to_string(),
        );
        cx.run_until_parked();
        cx.update(|cx| {
            let app = h.app.read(cx);
            let dialog = app.fork.as_ref().expect("dialog stays open");
            assert!(!dialog.pending);
            assert!(dialog.error.as_deref().unwrap().contains("boom"));
            assert_eq!(app.main_view(cx).unwrap().session_id, "s");
        });
    }
}
