//! A session's model follows its mode (change `gpui-mode-models`, capability
//! `mode-models`). The sessions are driven the way the app drives them: Tab
//! goes through `SessionPane::cycle_session_mode`, and the agent is the
//! store's fake RPC, answered by hand.

use std::rc::Rc;

use gpui_kit::{AnyWindowHandle, Entity, TestAppContext};
use serde_json::{Value, json};

use super::session_pane::{SessionPane, open_pane_for_test};
use crate::rpc::RpcClient;
use crate::session::SessionView;
use crate::session::open::{Delivery, OpenSession};
use crate::store::AgentsStore;

const AGENT: &str = "test-agent";
const MODELS: [&str; 4] = ["inkling-2", "claude-opus-5", "gpt-5", "qwen3"];

fn mode_option(current: &str) -> Value {
    json!({ "id": "mode", "name": "Mode", "type": "select", "currentValue": current, "options": [
        { "value": "build", "name": "Build" },
        { "value": "plan", "name": "Plan" },
        { "value": "review", "name": "Review" },
    ] })
}

fn model_option(current: &str) -> Value {
    let options: Vec<Value> = MODELS
        .iter()
        .map(|m| json!({ "value": m, "name": m }))
        .collect();
    json!({ "id": "model", "name": "Model", "type": "select", "currentValue": current, "options": options })
}

struct Rig {
    window: AnyWindowHandle,
    pane: Entity<SessionPane>,
    store: Entity<AgentsStore>,
    session: Entity<OpenSession>,
    rpc: Rc<RpcClient>,
    requests: async_channel::Receiver<String>,
}

/// A session in Build mode on `inkling-2`. `setup` runs on the store first.
fn rig(cx: &mut TestAppContext, setup: impl FnOnce(&mut AgentsStore)) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut store = crate::store::automations::schedule_ui_fixture();
    let entries: Vec<Value> = MODELS
        .iter()
        .map(|id| json!({ "id": id, "provider": "p", "model": id }))
        .collect();
    crate::store::launch::add_models_for_test(&mut store, json!(entries));
    let (rpc, requests) = store.rpc_for_test(AGENT);
    setup(&mut store);
    let mut view = SessionView::new(AGENT, "s", "/w", "t");
    view.mode = Some("build".into());
    view.model = Some("inkling-2".into());
    view.options = vec![mode_option("build"), model_option("inkling-2")];
    let (window, pane) = open_pane_for_test(cx, store, view);
    let store = pane.read_with(cx, |p, _| p.store.clone());
    let session = pane.read_with(cx, |p, _| p.session().cloned().expect("a session"));
    Rig {
        window,
        pane,
        store,
        session,
        rpc,
        requests,
    }
}

/// Record that `model` was used in `mode`.
fn used(store: &mut AgentsStore, mode: &str, model: &str) {
    store.note_model_use(AGENT, Some(mode), model);
}

impl Rig {
    /// Requests sent since the last call.
    fn sent(&self, cx: &mut TestAppContext) -> Vec<Value> {
        cx.run_until_parked();
        std::iter::from_fn(|| self.requests.try_recv().ok())
            .map(|text| serde_json::from_str(&text).unwrap())
            .collect()
    }

    fn reply(&self, cx: &mut TestAppContext, request: &Value, result: Result<Value, &str>) {
        let reply = match result {
            Ok(result) => json!({ "id": request["id"], "result": result }),
            Err(message) => {
                json!({ "id": request["id"], "error": { "code": -32000, "message": message } })
            }
        };
        self.rpc.handle(&reply.to_string());
        cx.run_until_parked();
    }

    /// Tab in the composer.
    fn tab(&self, cx: &mut TestAppContext) {
        cx.update(|cx| {
            self.pane
                .update(cx, |p, cx| p.cycle_session_mode(false, cx))
        });
    }

    fn mode(&self, cx: &mut TestAppContext) -> Option<String> {
        self.session.read_with(cx, |o, _| o.view.mode.clone())
    }

    fn model(&self, cx: &mut TestAppContext) -> Option<String> {
        self.session.read_with(cx, |o, _| o.view.model.clone())
    }

    /// Tab and let the agent confirm the mode; returns what was sent after
    /// the confirmation (the model request, if any).
    fn tab_and_confirm(&self, cx: &mut TestAppContext) -> Vec<Value> {
        self.tab(cx);
        let sent = self.sent(cx);
        let mode = mode_requests(&sent);
        assert_eq!(mode.len(), 1, "one mode request: {sent:?}");
        assert!(
            model_requests(&sent).is_empty(),
            "the model waits for the mode: {sent:?}"
        );
        self.reply(cx, &mode[0], Ok(json!({})));
        self.sent(cx)
    }

    /// Answer every model request in `sent` and return the model they asked for.
    fn confirm_models(&self, cx: &mut TestAppContext, sent: &[Value]) {
        for request in model_requests(sent) {
            self.reply(cx, &request, Ok(json!({})));
        }
    }

    fn mode_list(&self, cx: &mut TestAppContext, mode: &str) -> Vec<String> {
        self.store.read_with(cx, |s, _| {
            s.prefs
                .mode_models
                .get(AGENT)
                .and_then(|m| m.get(mode))
                .cloned()
                .unwrap_or_default()
        })
    }
}

fn config_requests(sent: &[Value], config: &str) -> Vec<Value> {
    sent.iter()
        .filter(|r| r["method"] == "session/set_config_option" && r["params"]["configId"] == config)
        .cloned()
        .collect()
}

fn mode_requests(sent: &[Value]) -> Vec<Value> {
    config_requests(sent, "mode")
}

fn model_requests(sent: &[Value]) -> Vec<Value> {
    config_requests(sent, "model")
}

fn value_of(request: &Value) -> &str {
    request["params"]["value"].as_str().unwrap()
}

#[gpui_kit::test]
fn mode_change_switches_the_model(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| {
        used(s, "plan", "claude-opus-5");
        used(s, "plan", "gpt-5");
        used(s, "plan", "claude-opus-5");
    });
    let before = rig.mode_list(cx, "plan");
    let sent = rig.tab_and_confirm(cx);
    assert_eq!(rig.mode(cx).as_deref(), Some("plan"));
    let model = model_requests(&sent);
    assert_eq!(model.len(), 1, "{sent:?}");
    assert_eq!(value_of(&model[0]), "claude-opus-5");
    rig.confirm_models(cx, &sent);
    assert_eq!(rig.model(cx).as_deref(), Some("claude-opus-5"));
    // The switch is not a use: the mode's list keeps its order.
    assert_eq!(rig.mode_list(cx, "plan"), before);
}

#[gpui_kit::test]
fn mode_without_a_model_sends_no_model_change(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| used(s, "plan", "claude-opus-5"));
    // Build -> Plan -> Review: Review has no recorded model.
    let sent = rig.tab_and_confirm(cx);
    rig.confirm_models(cx, &sent);
    let sent = rig.tab_and_confirm(cx);
    assert_eq!(rig.mode(cx).as_deref(), Some("review"));
    assert!(model_requests(&sent).is_empty(), "{sent:?}");
    assert_eq!(rig.model(cx).as_deref(), Some("claude-opus-5"));
}

#[gpui_kit::test]
fn same_model_sends_nothing(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| used(s, "plan", "inkling-2"));
    let sent = rig.tab_and_confirm(cx);
    assert_eq!(rig.mode(cx).as_deref(), Some("plan"));
    assert!(model_requests(&sent).is_empty(), "{sent:?}");
}

#[gpui_kit::test]
fn round_trip_through_the_modes(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| {
        used(s, "plan", "claude-opus-5");
        used(s, "review", "gpt-5");
    });
    for _ in 0..3 {
        let sent = rig.tab_and_confirm(cx);
        rig.confirm_models(cx, &sent);
    }
    assert_eq!(rig.mode(cx).as_deref(), Some("build"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
}

#[gpui_kit::test]
fn another_sessions_use_does_not_leak_in(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| used(s, "plan", "claude-opus-5"));
    let sent = rig.tab_and_confirm(cx);
    rig.confirm_models(cx, &sent);
    // Meanwhile another session used `qwen3` in Build mode.
    cx.update(|cx| rig.store.update(cx, |s, _| used(s, "build", "qwen3")));
    // Plan -> Review -> Build: S returns to what it had, not `qwen3`.
    for _ in 0..2 {
        let sent = rig.tab_and_confirm(cx);
        rig.confirm_models(cx, &sent);
    }
    assert_eq!(rig.mode(cx).as_deref(), Some("build"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
    // Restoring the session's own model is not a use.
    assert_eq!(
        rig.mode_list(cx, "build").first().map(String::as_str),
        Some("qwen3")
    );
}

#[gpui_kit::test]
fn two_mode_changes_in_quick_succession(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| {
        used(s, "plan", "claude-opus-5");
        used(s, "review", "gpt-5");
    });
    // To Plan; the model change to `claude-opus-5` is held back.
    let first = rig.tab_and_confirm(cx);
    let held = model_requests(&first);
    assert_eq!(held.len(), 1);
    assert_eq!(value_of(&held[0]), "claude-opus-5");
    // On to Review before it is confirmed: its model change waits.
    let second = rig.tab_and_confirm(cx);
    assert_eq!(rig.mode(cx).as_deref(), Some("review"));
    assert!(model_requests(&second).is_empty(), "{second:?}");
    // The slow confirmation arrives; then `gpt-5` is sent.
    rig.reply(cx, &held[0], Ok(json!({})));
    let third = rig.sent(cx);
    let next = model_requests(&third);
    assert_eq!(next.len(), 1, "{third:?}");
    assert_eq!(value_of(&next[0]), "gpt-5");
    rig.reply(cx, &next[0], Ok(json!({})));
    assert_eq!(rig.mode(cx).as_deref(), Some("review"));
    assert_eq!(rig.model(cx).as_deref(), Some("gpt-5"));
}

#[gpui_kit::test]
fn round_trip_before_the_model_change_is_confirmed(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| {
        used(s, "plan", "claude-opus-5");
        used(s, "review", "gpt-5");
    });
    // To Plan; the model change to `claude-opus-5` is held back.
    let held = model_requests(&rig.tab_and_confirm(cx));
    assert_eq!(held.len(), 1);
    // Review, then Build again, all before it is confirmed. The session
    // still reports `inkling-2`, but Build's model must supersede the
    // pending and the waiting change.
    assert!(model_requests(&rig.tab_and_confirm(cx)).is_empty());
    assert!(model_requests(&rig.tab_and_confirm(cx)).is_empty());
    assert_eq!(rig.mode(cx).as_deref(), Some("build"));
    rig.reply(cx, &held[0], Ok(json!({})));
    let next = model_requests(&rig.sent(cx));
    assert_eq!(next.len(), 1, "{next:?}");
    assert_eq!(value_of(&next[0]), "inkling-2");
    rig.reply(cx, &next[0], Ok(json!({})));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
}

#[gpui_kit::test]
fn switch_turned_off_keeps_the_model(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| {
        used(s, "plan", "claude-opus-5");
        s.prefs.mode_switches_model = Some(false);
    });
    let sent = rig.tab_and_confirm(cx);
    assert_eq!(rig.mode(cx).as_deref(), Some("plan"));
    assert!(model_requests(&sent).is_empty(), "{sent:?}");
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
}

#[gpui_kit::test]
fn mode_change_fails(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| used(s, "plan", "claude-opus-5"));
    rig.tab(cx);
    let sent = rig.sent(cx);
    let mode = mode_requests(&sent);
    assert_eq!(mode.len(), 1);
    assert!(model_requests(&sent).is_empty(), "{sent:?}");
    rig.reply(cx, &mode[0], Err("refused"));
    assert_eq!(rig.mode(cx).as_deref(), Some("build"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
    assert!(model_requests(&rig.sent(cx)).is_empty());
}

#[gpui_kit::test]
fn agent_reports_a_mode_change(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| used(s, "plan", "claude-opus-5"));
    let notify = |cx: &mut TestAppContext, update: Value| {
        cx.update(|cx| {
            rig.store.update(cx, |s, cx| {
                s.notify_for_test(
                    AGENT,
                    "session/update",
                    json!({ "sessionId": "s", "update": update }),
                    cx,
                )
            })
        });
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(50));
        cx.run_until_parked();
    };
    notify(
        cx,
        json!({ "sessionUpdate": "current_mode_update", "currentModeId": "plan" }),
    );
    assert_eq!(rig.mode(cx).as_deref(), Some("plan"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
    // Review has a target, and the agent reports its own model for it.
    cx.update(|cx| rig.store.update(cx, |s, _| used(s, "review", "gpt-5")));
    notify(
        cx,
        json!({ "sessionUpdate": "config_option_update",
                "configOptions": [mode_option("review"), model_option("qwen3")] }),
    );
    // The shown mode (the composer's mode option) is Review now, on the
    // agent's model, not the app's target.
    let shown = rig
        .session
        .read_with(cx, |o, _| o.view.mode_option().map(|m| m.current));
    assert_eq!(shown.as_deref(), Some("review"));
    assert_eq!(rig.model(cx).as_deref(), Some("qwen3"));
    assert!(rig.sent(cx).is_empty(), "no request of any kind");
}

/// Tab, and the agent confirms the mode with its own model for it; returns
/// what was sent after the confirmation.
fn tab_with_agent_model(rig: &Rig, cx: &mut TestAppContext, mode: &str, model: &str) -> Vec<Value> {
    rig.tab(cx);
    let sent = rig.sent(cx);
    let request = mode_requests(&sent);
    assert_eq!(request.len(), 1, "{sent:?}");
    let options = json!({ "configOptions": [mode_option(mode), model_option(model)] });
    rig.reply(cx, &request[0], Ok(options));
    rig.sent(cx)
}

// mode-models / The app's target replaces the agent's model.
#[gpui_kit::test]
fn the_apps_target_replaces_the_agents_model(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| used(s, "plan", "claude-opus-5"));
    let sent = tab_with_agent_model(&rig, cx, "plan", "qwen3");
    let model = model_requests(&sent);
    assert_eq!(model.len(), 1, "{sent:?}");
    assert_eq!(value_of(&model[0]), "claude-opus-5");
    rig.reply(cx, &model[0], Ok(json!({})));
    assert_eq!(rig.model(cx).as_deref(), Some("claude-opus-5"));
}

// mode-models / Without a target the agent's model stays.
#[gpui_kit::test]
fn without_a_target_the_agents_model_stays(cx: &mut TestAppContext) {
    let rig = rig(cx, |_| {});
    // Build -> Plan -> Review, none with a target.
    tab_with_agent_model(&rig, cx, "plan", "inkling-2");
    let sent = tab_with_agent_model(&rig, cx, "review", "qwen3");
    assert!(model_requests(&sent).is_empty(), "{sent:?}");
    assert_eq!(rig.model(cx).as_deref(), Some("qwen3"));
}

/// A model change queued for one mode is dropped once the session has moved
/// to a mode with no target of its own.
#[gpui_kit::test]
fn a_queued_model_does_not_follow_into_another_mode(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| {
        used(s, "plan", "claude-opus-5");
        used(s, "review", "gpt-5");
    });
    // A pick in Build is in flight; another pick waits behind it.
    cx.update(|cx| {
        rig.store.update(cx, |s, cx| {
            s.set_session_option(&rig.session, "model", "qwen3", cx);
            s.set_session_option(&rig.session, "model", "gpt-5", cx);
        })
    });
    let held = model_requests(&rig.sent(cx));
    assert_eq!(held.len(), 1);
    assert_eq!(value_of(&held[0]), "qwen3");
    // The mode moves on to Plan, whose target supersedes the waiting pick,
    // then the setting is turned off and the session moves to Review.
    assert!(model_requests(&rig.tab_and_confirm(cx)).is_empty());
    cx.update(|cx| {
        rig.store
            .update(cx, |s, _| s.prefs.mode_switches_model = Some(false))
    });
    assert!(model_requests(&rig.tab_and_confirm(cx)).is_empty());
    assert_eq!(rig.mode(cx).as_deref(), Some("review"));
    // The slow confirmation arrives: Plan's waiting model is not sent in Review.
    rig.reply(cx, &held[0], Ok(json!({})));
    assert!(model_requests(&rig.sent(cx)).is_empty());
    assert_eq!(rig.model(cx).as_deref(), Some("qwen3"));
}

/// A model the agent refuses is not remembered for the mode: coming back
/// returns to the model the session had.
#[gpui_kit::test]
fn a_refused_model_is_not_remembered(cx: &mut TestAppContext) {
    let rig = rig(cx, |_| {});
    // Round the modes once: the session remembers `inkling-2` for Build.
    for _ in 0..3 {
        assert!(model_requests(&rig.tab_and_confirm(cx)).is_empty());
    }
    // A pick in Build, and on to Plan before the agent answers it.
    cx.update(|cx| {
        rig.store.update(cx, |s, cx| {
            s.set_session_option(&rig.session, "model", "qwen3", cx)
        })
    });
    let pick = model_requests(&rig.sent(cx));
    assert_eq!(pick.len(), 1);
    assert!(model_requests(&rig.tab_and_confirm(cx)).is_empty());
    rig.reply(cx, &pick[0], Err("refused"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
    // Plan -> Review -> Build: back on the model Build had, nothing sent.
    for _ in 0..2 {
        assert!(model_requests(&rig.tab_and_confirm(cx)).is_empty());
    }
    assert_eq!(rig.mode(cx).as_deref(), Some("build"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
}

#[gpui_kit::test]
fn mode_change_during_a_running_turn(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| used(s, "plan", "claude-opus-5"));
    cx.update(|cx| {
        rig.store.update(cx, |s, cx| {
            s.send_prompt(
                &rig.session,
                "work".into(),
                Vec::new(),
                Delivery::Prompt,
                cx,
            )
        })
    });
    let sent = rig.sent(cx);
    let prompt = sent
        .iter()
        .find(|r| r["method"] == "session/prompt")
        .expect("the turn started")
        .clone();
    // The prompt stays unanswered: the turn is running.
    assert!(rig.session.read_with(cx, |o, _| o.view.running()));
    let after = rig.tab_and_confirm(cx);
    let model = model_requests(&after);
    assert_eq!(model.len(), 1, "{after:?}");
    assert_eq!(value_of(&model[0]), "claude-opus-5");
    let everything: Vec<&str> = after.iter().filter_map(|r| r["method"].as_str()).collect();
    assert!(
        !everything
            .iter()
            .any(|m| m.contains("cancel") || *m == "session/prompt"),
        "{everything:?}"
    );
    assert!(
        rig.session.read_with(cx, |o, _| o.view.running()),
        "still running"
    );
    let _ = (prompt, rig.window);
}
