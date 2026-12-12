//! A session's model follows its mode (change `gpui-mode-models`, capability
//! `mode-models`). The sessions are driven the way the app drives them: Tab
//! goes through `SessionPane::cycle_session_mode`, and the agent is the
//! store's fake RPC, answered by hand. Like the agent, the fake can move the
//! session's model on every confirmed mode change (`Rig::agent_model`).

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
    /// The model the agent moves the session to when it confirms a mode
    /// change (its own binding for the mode); `None`: it leaves the model.
    agent_model: Option<&'static str>,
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
        agent_model: None,
    }
}

/// The user picked `model` in `mode`.
fn picked(store: &mut AgentsStore, mode: &str, model: &str) {
    store.note_pick(AGENT, Some(mode), model);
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

    /// Tab and let the agent confirm the mode, moving the model as
    /// `agent_model` says; returns what was sent after the confirmation (the
    /// model request, if any).
    fn tab_and_confirm(&self, cx: &mut TestAppContext) -> Vec<Value> {
        let mode = self.tab_request(cx);
        self.confirm_mode(cx, &mode);
        self.sent(cx)
    }

    /// Tab; returns the mode request, which the agent has not answered.
    fn tab_request(&self, cx: &mut TestAppContext) -> Value {
        self.tab(cx);
        let sent = self.sent(cx);
        let mode = mode_requests(&sent);
        assert_eq!(mode.len(), 1, "one mode request: {sent:?}");
        assert!(
            model_requests(&sent).is_empty(),
            "the model waits for the mode: {sent:?}"
        );
        mode[0].clone()
    }

    /// The agent confirms a mode request.
    fn confirm_mode(&self, cx: &mut TestAppContext, request: &Value) {
        let reply = match self.agent_model {
            Some(model) => json!({ "configOptions": [
                mode_option(value_of(request)), model_option(model)] }),
            None => json!({}),
        };
        self.reply(cx, request, Ok(reply));
    }

    /// Answer every model request in `sent` and return the model they asked for.
    fn confirm_models(&self, cx: &mut TestAppContext, sent: &[Value]) {
        for request in model_requests(sent) {
            self.reply(cx, &request, Ok(json!({})));
        }
    }

    /// What picks write: each mode's model and the recent list.
    fn picks(&self, cx: &mut TestAppContext) -> (Value, Value) {
        self.store.read_with(cx, |s, _| {
            (
                serde_json::to_value(&s.prefs().mode_picks).unwrap(),
                serde_json::to_value(&s.prefs().recent_models).unwrap(),
            )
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
    let mut rig = rig(cx, |s| picked(s, "plan", "claude-opus-5"));
    rig.agent_model = Some("qwen3");
    let before = rig.picks(cx);
    let sent = rig.tab_and_confirm(cx);
    assert_eq!(rig.mode(cx).as_deref(), Some("plan"));
    let model = model_requests(&sent);
    assert_eq!(model.len(), 1, "{sent:?}");
    assert_eq!(value_of(&model[0]), "claude-opus-5");
    rig.confirm_models(cx, &sent);
    assert_eq!(rig.model(cx).as_deref(), Some("claude-opus-5"));
    // The switch is not a pick: nothing is written.
    assert_eq!(rig.picks(cx), before);
}

#[gpui_kit::test]
fn mode_without_a_model_keeps_the_sessions_model(cx: &mut TestAppContext) {
    let mut rig = rig(cx, |_| {});
    rig.agent_model = Some("qwen3");
    // Build -> Plan -> Review: no mode has a model; the agent moves the
    // session to `qwen3`, and the app sends it back to `inkling-2`.
    for mode in ["plan", "review"] {
        let sent = rig.tab_and_confirm(cx);
        assert_eq!(rig.mode(cx).as_deref(), Some(mode));
        let model = model_requests(&sent);
        assert_eq!(model.len(), 1, "{sent:?}");
        assert_eq!(value_of(&model[0]), "inkling-2");
        rig.confirm_models(cx, &sent);
        assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
    }
}

#[gpui_kit::test]
fn agent_already_on_the_target(cx: &mut TestAppContext) {
    let mut rig = rig(cx, |s| picked(s, "plan", "claude-opus-5"));
    rig.agent_model = Some("claude-opus-5");
    let sent = rig.tab_and_confirm(cx);
    assert_eq!(rig.mode(cx).as_deref(), Some("plan"));
    assert!(model_requests(&sent).is_empty(), "{sent:?}");
    assert_eq!(rig.model(cx).as_deref(), Some("claude-opus-5"));
}

#[gpui_kit::test]
fn round_trip_through_the_modes(cx: &mut TestAppContext) {
    let mut rig = rig(cx, |s| {
        picked(s, "plan", "claude-opus-5");
        picked(s, "review", "gpt-5");
    });
    rig.agent_model = Some("qwen3");
    for _ in 0..3 {
        let sent = rig.tab_and_confirm(cx);
        rig.confirm_models(cx, &sent);
    }
    assert_eq!(rig.mode(cx).as_deref(), Some("build"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
}

#[gpui_kit::test]
fn another_sessions_pick_does_not_leak_in(cx: &mut TestAppContext) {
    let mut rig = rig(cx, |s| picked(s, "plan", "claude-opus-5"));
    rig.agent_model = Some("qwen3");
    let sent = rig.tab_and_confirm(cx);
    rig.confirm_models(cx, &sent);
    // Meanwhile the user picked `qwen3` in another session in Build mode.
    cx.update(|cx| rig.store.update(cx, |s, _| picked(s, "build", "qwen3")));
    // Plan -> Review -> Build: S returns to what it had, not `qwen3`.
    for _ in 0..2 {
        let sent = rig.tab_and_confirm(cx);
        rig.confirm_models(cx, &sent);
    }
    assert_eq!(rig.mode(cx).as_deref(), Some("build"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
}

#[gpui_kit::test]
fn two_mode_changes_in_quick_succession(cx: &mut TestAppContext) {
    let mut rig = rig(cx, |s| {
        picked(s, "plan", "claude-opus-5");
        picked(s, "review", "gpt-5");
    });
    rig.agent_model = Some("qwen3");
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
    let mut rig = rig(cx, |s| {
        picked(s, "plan", "claude-opus-5");
        picked(s, "review", "gpt-5");
    });
    rig.agent_model = Some("qwen3");
    // To Plan; the model change to `claude-opus-5` is held back.
    let held = model_requests(&rig.tab_and_confirm(cx));
    assert_eq!(held.len(), 1);
    // Review, then Build again, all before it is confirmed. Build's model
    // must supersede the pending and the waiting change.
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
fn mode_change_fails(cx: &mut TestAppContext) {
    let mut rig = rig(cx, |s| picked(s, "plan", "claude-opus-5"));
    rig.agent_model = Some("qwen3");
    let mode = rig.tab_request(cx);
    rig.reply(cx, &mode, Err("refused"));
    assert_eq!(rig.mode(cx).as_deref(), Some("build"));
    assert_eq!(rig.model(cx).as_deref(), Some("inkling-2"));
    assert!(model_requests(&rig.sent(cx)).is_empty());
}

#[gpui_kit::test]
fn agent_reports_a_mode_change(cx: &mut TestAppContext) {
    let rig = rig(cx, |s| picked(s, "plan", "claude-opus-5"));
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
    cx.update(|cx| rig.store.update(cx, |s, _| picked(s, "review", "gpt-5")));
    notify(
        cx,
        json!({ "sessionUpdate": "config_option_update",
                "configOptions": [mode_option("review"), model_option("qwen3")] }),
    );
    let shown = rig
        .session
        .read_with(cx, |o, _| o.view.mode_option().map(|m| m.current));
    assert_eq!(shown.as_deref(), Some("review"));
    assert_eq!(rig.model(cx).as_deref(), Some("qwen3"));
    assert!(rig.sent(cx).is_empty(), "no request of any kind");
}

/// mode-models / Pick during a mode change: the model control is busy.
#[gpui_kit::test]
fn pick_during_a_mode_change(cx: &mut TestAppContext) {
    let mut rig = rig(cx, |s| picked(s, "plan", "claude-opus-5"));
    rig.agent_model = Some("qwen3");
    let before = rig.picks(cx);
    let mode = rig.tab_request(cx);
    // The user tries to pick `gpt-5` before the agent confirms.
    cx.update(|cx| {
        rig.store.update(cx, |s, cx| {
            s.set_session_option(&rig.session, "model", "gpt-5", cx)
        })
    });
    assert!(rig.sent(cx).is_empty(), "no request for the pick");
    assert_eq!(rig.picks(cx), before, "and no pick recorded");
    rig.confirm_mode(cx, &mode);
    let sent = rig.sent(cx);
    let model = model_requests(&sent);
    assert_eq!(model.len(), 1, "{sent:?}");
    assert_eq!(value_of(&model[0]), "claude-opus-5");
    rig.reply(cx, &model[0], Ok(json!({})));
    assert_eq!(rig.mode(cx).as_deref(), Some("plan"));
    assert_eq!(rig.model(cx).as_deref(), Some("claude-opus-5"));
}

#[gpui_kit::test]
fn mode_change_during_a_running_turn(cx: &mut TestAppContext) {
    let mut rig = rig(cx, |s| picked(s, "plan", "claude-opus-5"));
    rig.agent_model = Some("qwen3");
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
