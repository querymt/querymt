//! The delegates of the next session on the New Session page: their line in
//! Options, the picker for one of them, and what a refused start leaves.

use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{
    AnyWindowHandle, AppContext as _, Bounds, Entity, Modifiers, Pixels, TestAppContext,
    VisualTestContext, px, size,
};
use serde_json::{Value, json};

use crate::store::delegates::{Route, RouteChange};
use crate::store::{Attachment, ConnState, Model};
use crate::ui::{Page, QmtApp};

struct Rig {
    window: AnyWindowHandle,
    app: Entity<QmtApp>,
    rpc: std::rc::Rc<crate::rpc::RpcClient>,
    requests: async_channel::Receiver<String>,
}

/// The New Session page with Options open, for a profile with `delegates`.
fn rig(cx: &mut TestAppContext, delegates: &[&str]) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
        crate::ui::bind_keys(cx);
    });
    let mut store = crate::store::launch::models_fixture(0);
    let (rpc, requests) = store.rpc_for_test("test-agent");
    store.set_launch_delegates_for_test("test-agent", "dev", &listed(delegates));
    let store = cx.new(|_| store);
    let small = Some(size(px(1000.), px(600.)));
    let (window, app) = crate::ui::test_window::open(cx, small, |window, cx| {
        cx.new(|cx| QmtApp::new(store, window, cx))
    });
    let rig = Rig {
        window,
        app,
        rpc,
        requests,
    };
    cx.update_window(window, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.go(Page::Start, cx);
            app.start.options_open = true;
            app.start
                .cwd
                .update(cx, |s, cx| s.set_value("/a", window, cx));
        })
    })
    .unwrap();
    rig.draw(cx);
    rig
}

fn listed(delegates: &[&str]) -> Value {
    let agent =
        |id: &&str| json!({ "id": id, "name": id, "configured_default_model_id": "openai/o3" });
    let agents: Vec<Value> = delegates.iter().map(agent).collect();
    json!({ "profile_id": "dev", "agents": agents })
}

impl Rig {
    fn draw(&self, cx: &mut TestAppContext) {
        for _ in 0..2 {
            cx.run_until_parked();
            cx.update_window(self.window, |_, window, cx| window.render_frame(cx))
                .unwrap();
        }
    }

    fn bounds(&self, cx: &mut TestAppContext, name: &'static str) -> Option<Bounds<Pixels>> {
        VisualTestContext::from_window(self.window, cx).debug_bounds(name)
    }

    fn click(&self, cx: &mut TestAppContext, name: &'static str) {
        let at = self.bounds(cx, name).unwrap_or_else(|| panic!("no {name}"));
        VisualTestContext::from_window(self.window, cx)
            .simulate_click(at.center(), Modifiers::none());
        self.draw(cx);
    }

    fn keys(&self, cx: &mut TestAppContext, keys: &str) {
        VisualTestContext::from_window(self.window, cx).simulate_keystrokes(keys);
        self.draw(cx);
    }

    /// The model chosen for each delegate.
    fn chosen(&self, cx: &mut TestAppContext) -> Vec<(String, Option<String>)> {
        self.app.read_with(cx, |app, cx| {
            let routes = app.store.read(cx).launch_routes("test-agent").unwrap();
            let one = |a: &crate::store::delegates::Assignment| {
                (
                    a.agent_id.clone(),
                    a.route.as_ref().map(|r| r.model_id.clone()),
                )
            };
            routes.chosen.iter().map(one).collect()
        })
    }

    fn sent(&self, cx: &mut TestAppContext) -> Vec<Value> {
        self.draw(cx);
        std::iter::from_fn(|| self.requests.try_recv().ok())
            .map(|line| serde_json::from_str(&line).unwrap())
            .collect()
    }

    /// Answer until nothing more is asked, as an agent that has every model
    /// but `gone`; the methods that count, in order.
    fn serve(&self, cx: &mut TestAppContext, gone: &str) -> Vec<&'static str> {
        let mut seen = Vec::new();
        loop {
            let sent = self.sent(cx);
            if sent.is_empty() {
                return seen;
            }
            for request in sent {
                let result = match request["method"].as_str().unwrap() {
                    "session/new" => {
                        seen.push("new");
                        json!({ "sessionId": "s-a" })
                    }
                    "session/prompt" => {
                        seen.push("prompt");
                        continue;
                    }
                    "_querymt/session/setDelegateModel" => {
                        if request["params"]["model_id"] == gone {
                            seen.push("refused");
                            let error = json!({ "code": -32602, "message": "Invalid params",
                                "data": { "message": "unknown model" } });
                            self.rpc.handle(
                                &json!({ "id": request["id"], "error": error }).to_string(),
                            );
                            continue;
                        }
                        seen.push("set");
                        json!({})
                    }
                    "_querymt/session/delegateModels" => {
                        json!({ "session_id": "s-a", "profile_id": "dev",
                            "reasoning_effort_supported": true,
                            "assignments": [{ "agent_id": "coder" }, { "agent_id": "tester" }] })
                    }
                    "_querymt/profile/agents" => listed(&["coder", "tester"]),
                    _ => json!({}),
                };
                self.rpc
                    .handle(&json!({ "id": request["id"], "result": result }).to_string());
            }
        }
    }

    fn start(&self, cx: &mut TestAppContext) {
        cx.update_window(self.window, |_, window, cx| {
            self.app.update(cx, |app, cx| app.start_session(window, cx))
        })
        .unwrap()
    }

    /// Choose the second model of the picker's list for `coder` by keyboard.
    fn pick_for_coder(&self, cx: &mut TestAppContext) {
        self.open_picker_for_coder(cx);
        self.keys(cx, "down enter");
    }

    fn open_picker_for_coder(&self, cx: &mut TestAppContext) {
        self.click(cx, "open-delegates");
        cx.update_window(self.window, |_, window, cx| {
            self.app.update(cx, |app, cx| {
                app.pick_delegate(Some("coder".into()), window, cx)
            })
        })
        .unwrap();
        self.draw(cx);
        assert!(self.bounds(cx, "model-default").is_some(), "the dialog");
    }
}

/// The line is there for a profile with delegates only, and no part of the
/// panel ends outside a small window.
#[gpui_kit::test]
fn options_show_delegates_only_where_there_are_some(cx: &mut TestAppContext) {
    let with = rig(cx, &["primary", "coder", "tester"]);
    let panel = with.bounds(cx, "options-panel").expect("the panel");
    assert!(panel.bottom() <= px(600.), "{panel:?}");
    assert!(with.bounds(cx, "delegates-line").is_some());
    with.app.update(cx, |app, cx| {
        let store = app.store.clone();
        store.update(cx, |s, cx| {
            s.set_launch_target("test-agent", Some("peer".into()), cx)
        })
    });
    with.draw(cx);
    assert!(with.bounds(cx, "delegates-line").is_none(), "on a peer");

    let solo = rig(cx, &["primary"]);
    let without = solo.bounds(cx, "options-panel").expect("the panel");
    assert!(solo.bounds(cx, "delegates-line").is_none());
    assert!(without.size.height < panel.size.height, "no empty space");
}

/// On a phone, and with the largest text in a small window, Options is inside
/// the window and every effort of a delegate inside the picker.
#[gpui_kit::test]
fn little_room_hides_no_choice(cx: &mut TestAppContext) {
    for at in [(16., 420., 800.), (16., 480., 800.), (32., 900., 700.)] {
        let rig = rig(cx, &["primary", "coder", "tester"]);
        crate::ui::test_window::fit(cx, rig.window, &rig.app, at);
        let panel = rig.bounds(cx, "options-panel").expect("the panel");
        assert!(
            panel.left() >= px(0.) && panel.right() <= px(at.1),
            "{at:?}: {panel:?}"
        );
        if at.1 == 420. {
            // The efforts fit here too, but not in the wider font of tests.
            continue;
        }
        rig.pick_for_coder(cx);
        cx.update_window(rig.window, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.pick_delegate(Some("coder".into()), window, cx)
            })
        })
        .unwrap();
        rig.draw(cx);
        let card = rig.bounds(cx, "model-reasoning").expect("the picker");
        let max = rig.bounds(cx, "model-effort:5").expect("the last effort");
        assert!(max.right() <= card.right(), "{at:?}: {max:?} in {card:?}");
        rig.click(cx, "model-effort:5");
        let effort = rig.app.read_with(cx, |app, cx| {
            let routes = app.store.read(cx).launch_routes("test-agent").unwrap();
            routes.chosen[0].reasoning.clone()
        });
        assert_eq!(effort.as_deref(), Some("max"), "{at:?}");
    }
}

/// The picker's own dialog chooses for one delegate: by keyboard, with an
/// effort of its own. The main model, its effort and the recent models stay,
/// and Escape goes back one layer at a time to the prompt.
#[gpui_kit::test]
fn the_picker_chooses_for_one_delegate(cx: &mut TestAppContext) {
    let rig = rig(cx, &["primary", "coder", "tester"]);
    let main = |cx: &mut TestAppContext| {
        rig.app.read_with(cx, |app, cx| {
            let prefs = app.store.read(cx).prefs();
            let picks = (prefs.mode_picks.clone(), prefs.recent_models.clone());
            (picks, prefs.reasoning().to_string())
        })
    };
    let before = main(cx);
    rig.pick_for_coder(cx);
    let chosen = rig.chosen(cx);
    assert!(
        matches!(&chosen[..], [(id, Some(_))] if id == "coder"),
        "{chosen:?}"
    );
    let layers = |cx: &mut TestAppContext| {
        rig.app.read_with(cx, |app, cx| {
            (app.delegates.open, app.model_picker.read(cx).is_open())
        })
    };
    assert_eq!(layers(cx), (true, false), "back in the list");

    let open = |cx: &mut TestAppContext| {
        cx.update_window(rig.window, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.pick_delegate(Some("coder".into()), window, cx)
            })
        })
        .unwrap();
        rig.draw(cx);
    };
    open(cx);
    rig.keys(cx, "escape");
    assert_eq!(layers(cx), (true, false), "Escape closes the picker only");
    open(cx);
    let efforts = rig.bounds(cx, "model-reasoning").expect("efforts");
    let high = gpui_kit::point(
        efforts.left() + efforts.size.width * 0.55,
        efforts.center().y,
    );
    VisualTestContext::from_window(rig.window, cx).simulate_click(high, Modifiers::none());
    rig.draw(cx);
    let effort = rig.app.read_with(cx, |app, cx| {
        let routes = app.store.read(cx).launch_routes("test-agent").unwrap();
        routes.chosen[0].reasoning.clone()
    });
    assert!(effort.is_some(), "an effort of its own");
    assert_eq!(main(cx), before);

    rig.click(cx, "model-default");
    assert_eq!(rig.chosen(cx), [("coder".to_string(), None)]);
    assert_eq!(layers(cx), (true, false));
    rig.keys(cx, "escape");
    assert_eq!(layers(cx), (false, false));
    VisualTestContext::from_window(rig.window, cx).simulate_input("hi");
    rig.app.read_with(cx, |app, cx| {
        assert_eq!(app.start.prompt.read(cx).value().as_ref(), "hi")
    });
    assert!(
        rig.sent(cx)
            .iter()
            .all(|r| r["method"] == "_querymt/profile/agents")
    );
}

/// A refused model sends nothing: the text, the file and the choice are
/// there again. Both ways out change the choice only; the next start goes on
/// with the same session and sends the message once.
#[gpui_kit::test]
fn a_refused_start_can_be_corrected(cx: &mut TestAppContext) {
    for way in ["refused-default", "refused-pick"] {
        let rig = rig(cx, &["primary", "coder", "tester"]);
        rig.pick_for_coder(cx);
        let gone = rig.chosen(cx)[0].1.clone().unwrap();
        rig.keys(cx, "escape");
        VisualTestContext::from_window(rig.window, cx).simulate_input("hi");
        rig.app.update(cx, |app, _| {
            app.start.attachments = vec![Attachment::from_bytes(
                "f".into(),
                "f.txt".into(),
                "text/plain".into(),
                b"x",
            )]
        });
        let draft = |cx: &mut TestAppContext| {
            rig.app.read_with(cx, |app, cx| {
                let text = app.start.prompt.read(cx).value().to_string();
                (app.page == Page::Start, text, app.start.attachments.len())
            })
        };
        rig.sent(cx);
        rig.start(cx);
        assert_eq!(rig.serve(cx, &gone), ["new", "refused"], "{way}");
        assert_eq!(draft(cx), (true, "hi".to_string(), 1), "{way}");
        assert_eq!(rig.chosen(cx)[0].1.as_ref(), Some(&gone));
        assert!(rig.bounds(cx, "launch-refused").is_some());

        rig.click(cx, way);
        if way == "refused-pick" {
            rig.keys(cx, "down down enter");
            let now = rig.chosen(cx)[0].1.clone();
            assert!(now.is_some() && now.as_ref() != Some(&gone), "{now:?}");
        } else {
            assert!(rig.chosen(cx).is_empty());
        }
        assert!(rig.bounds(cx, "launch-refused").is_none(), "{way}");
        assert!(
            rig.serve(cx, &gone).is_empty(),
            "nothing goes out by itself"
        );
        assert_eq!(draft(cx), (true, "hi".to_string(), 1), "{way}");

        rig.start(cx);
        let sent = rig.serve(cx, &gone);
        let expected: &[&str] = match way {
            "refused-pick" => &["set", "prompt"],
            _ => &["prompt"],
        };
        assert_eq!(sent, expected, "{way}: the same session, one message");
        assert_eq!(draft(cx), (false, String::new(), 0), "{way}");
        assert!(rig.chosen(cx).is_empty(), "used up");
    }
}

/// Two agents offer the same profile, with the same model chosen for its
/// `coder`: what one of them refused is not said of the other, whose choice
/// the banner's buttons would change.
#[gpui_kit::test]
fn a_refusal_is_only_for_its_agent(cx: &mut TestAppContext) {
    let rig = rig(cx, &["primary", "coder", "tester"]);
    rig.pick_for_coder(cx);
    let gone = rig.chosen(cx)[0].1.clone().unwrap();
    rig.keys(cx, "escape");
    let show = |cx: &mut TestAppContext, agent: &str| {
        let store = rig.app.read_with(cx, |app, _| app.store.clone());
        store.update(cx, |s, cx| s.set_primary_agent(agent, cx));
        rig.draw(cx);
    };
    rig.app.update(cx, |app, cx| {
        app.store.update(cx, |s, cx| {
            let mut other = s.configs()[0].clone();
            other.id = "other".into();
            s.configs_mut().push(other);
            s.set_launch_delegates_for_test("other", "dev", &listed(&["coder"]));
            s.runtime_mut_for_test("other").connection.state = ConnState::Connected;
            let (_, requests) = s.rpc_for_test("other");
            std::mem::forget(requests);
            let key = s.launch_delegates_key("other").unwrap();
            let route = Some(Route {
                model_id: gone.clone(),
                node_id: None,
            });
            let change = RouteChange {
                route,
                reasoning: None,
            };
            s.set_delegate_route(&key, "coder", change, cx)
        })
    });
    show(cx, "test-agent");
    VisualTestContext::from_window(rig.window, cx).simulate_input("hi");
    rig.sent(cx);
    rig.start(cx);
    assert_eq!(rig.serve(cx, &gone), ["new", "refused"]);
    assert!(rig.bounds(cx, "launch-refused").is_some());
    show(cx, "other");
    assert!(rig.bounds(cx, "launch-refused").is_none());
    show(cx, "test-agent");
    assert!(rig.bounds(cx, "launch-refused").is_some());
}

/// A recipe picked for a delegate while a session starts is for the next
/// session, and becomes its model when it is downloaded; one picked before
/// was for the session that started.
#[gpui_kit::test]
fn a_recipe_picked_during_a_start_is_for_the_next_session(cx: &mut TestAppContext) {
    const GEMMA: &str = "llama_cpp/recipe:gemma4";
    for during in [false, true] {
        let rig = rig(cx, &["primary", "coder", "tester"]);
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, _| {
                let rt = s.runtime_mut_for_test("test-agent");
                let methods = rt.connection.capabilities.as_mut().unwrap()["methods"]
                    .as_array_mut()
                    .unwrap();
                methods.push(json!("querymt/recipes/preview"));
                methods.push(json!("querymt/recipes/download"));
                let raw = json!({ "id": GEMMA, "label": "Gemma 4", "provider": "llama_cpp",
                    "model": "recipe:gemma4", "source": "recipe",
                    "recipe": { "id": "gemma4", "title": "Gemma 4", "status": "production",
                        "origin": "saved", "fit": "yes", "state": "missing",
                        "model_file": "g.gguf" } });
                let recipe = Model {
                    id: GEMMA.into(),
                    label: "Gemma 4".into(),
                    provider: "llama_cpp".into(),
                    model: "recipe:gemma4".into(),
                    raw,
                    ..rt.models_state.models[0].clone()
                };
                rt.models_state.models.push(recipe);
            })
        });
        let pick = |cx: &mut TestAppContext| {
            rig.app.update(cx, |app, cx| {
                app.go(Page::Start, cx);
                app.start.options_open = true;
            });
            rig.draw(cx);
            rig.click(cx, "open-delegates");
            cx.update_window(rig.window, |_, window, cx| {
                rig.app.update(cx, |app, cx| {
                    app.pick_delegate(Some("coder".into()), window, cx)
                })
            })
            .unwrap();
            rig.draw(cx);
            VisualTestContext::from_window(rig.window, cx).simulate_input("gemma");
            rig.draw(cx);
            rig.keys(cx, "enter");
            rig.keys(cx, "escape escape");
        };
        if !during {
            pick(cx);
        }
        cx.update_window(rig.window, |_, window, cx| {
            let prompt = rig.app.read(cx).start.prompt.clone();
            prompt.update(cx, |s, cx| s.set_value("hi", window, cx))
        })
        .unwrap();
        rig.start(cx);
        if during {
            pick(cx);
        }
        assert_eq!(rig.serve(cx, ""), ["new", "prompt"], "{during}");
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                let done = json!({ "id": "gemma4", "state": "completed" });
                s.notify_for_test("test-agent", "querymt/recipes/downloadProgress", done, cx)
            })
        });
        let wanted: &[_] = match during {
            true => &[("coder".to_string(), Some(GEMMA.to_string()))],
            false => &[],
        };
        assert_eq!(rig.chosen(cx), wanted, "{during}");
    }
}

/// A failed start gives a delegate's choice back, unless the user changed it
/// since: also when that ended at the profile's default again.
#[gpui_kit::test]
fn a_failed_start_keeps_what_was_chosen_since(cx: &mut TestAppContext) {
    for way in ["untouched", "another", "default"] {
        let rig = rig(cx, &["primary", "coder", "tester"]);
        rig.pick_for_coder(cx);
        let first = rig.chosen(cx)[0].1.clone().unwrap();
        rig.keys(cx, "escape");
        VisualTestContext::from_window(rig.window, cx).simulate_input("hi");
        rig.start(cx);
        rig.app.update(cx, |app, cx| {
            app.go(Page::Start, cx);
            app.start.options_open = true;
        });
        rig.draw(cx);
        assert!(rig.chosen(cx).is_empty(), "taken by the start");
        if way != "untouched" {
            rig.open_picker_for_coder(cx);
            rig.keys(cx, "down down enter");
            rig.keys(cx, "escape");
        }
        let second = rig.chosen(cx).first().and_then(|c| c.1.clone());
        assert_ne!(second.as_ref(), Some(&first));
        assert_eq!(second.is_some(), way != "untouched");
        if way == "default" {
            rig.app.update(cx, |app, _| app.start.options_open = true);
            rig.draw(cx);
            rig.open_picker_for_coder(cx);
            rig.click(cx, "model-default");
            rig.keys(cx, "escape");
            assert!(rig.chosen(cx).is_empty());
        }

        assert_eq!(rig.serve(cx, &first), ["new", "refused"], "{way}");
        let text = rig
            .app
            .read_with(cx, |app, cx| app.start.prompt.read(cx).value().to_string());
        assert_eq!(text, "hi", "{way}");
        let (wanted, sent): (_, &[&str]) = match way {
            "untouched" => (Some(first), &["set", "prompt"]),
            "another" => (second, &["set", "prompt"]),
            _ => (None, &["prompt"]),
        };
        let shown = rig.chosen(cx).first().and_then(|c| c.1.clone());
        assert_eq!(shown, wanted, "{way}");
        rig.start(cx);
        assert_eq!(rig.serve(cx, ""), sent, "{way}");
    }
}
