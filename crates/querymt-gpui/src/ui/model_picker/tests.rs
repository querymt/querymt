use crate::session::SessionView;
use crate::store::AgentsStore;
use crate::ui::{Page, QmtApp};
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext, VisualTestContext};
use serde_json::json;

struct Rig {
    handle: AnyWindowHandle,
    app: Entity<QmtApp>,
    requests: async_channel::Receiver<String>,
}

/// A window on `page` with the fixture's models, the picker open.
fn rig(
    cx: &mut TestAppContext,
    bulk: usize,
    page: Page,
    setup: impl FnOnce(&mut AgentsStore),
) -> Rig {
    rig_with(cx, bulk, page, setup, |_| {})
}

/// [`rig`], with `edit` applied to the Session page's view.
fn rig_with(
    cx: &mut TestAppContext,
    bulk: usize,
    page: Page,
    setup: impl FnOnce(&mut AgentsStore),
    edit: impl FnOnce(&mut SessionView),
) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut store = crate::store::launch::models_fixture(bulk);
    let (_rpc, requests) = store.rpc_for_test("test-agent");
    setup(&mut store);
    let store = cx.update(|cx| {
        cx.new(|cx| {
            let mut store = store;
            if page == Page::Session {
                let mut view = SessionView::new("test-agent", "s", "/w", "t");
                edit(&mut view);
                store.install_main_for_test(view, cx);
            }
            store
        })
    });
    let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
        cx.new(|cx| QmtApp::new(store, window, cx))
    });
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| {
            app.go(page, cx);
            app.aim_model_picker(cx);
            app.open_model_picker(window, cx);
            // The list setup, the delegate dialog and the quick panel show; the column has
            // tests of its own.
            app.model_picker
                .update(cx, |p, _| p.one_list_for_test = true);
        });
        window.render_frame(cx);
    })
    .unwrap();
    Rig {
        handle,
        app,
        requests,
    }
}

fn picker(cx: &mut TestAppContext, rig: &Rig) -> Entity<super::ModelPicker> {
    rig.app.read_with(cx, |app, _| app.model_picker.clone())
}

fn search(cx: &mut TestAppContext, rig: &Rig, text: &str) {
    let picker = picker(cx, rig);
    cx.update_window(rig.handle, |_, window, cx| {
        let query = picker.read(cx).query.clone();
        query.update(cx, |s, cx| s.set_value(text.to_string(), window, cx));
        window.render_frame(cx);
    })
    .unwrap();
}

fn keys(cx: &mut TestAppContext, rig: &Rig, keys: &str) {
    VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(keys);
}

/// Press `key` with the platform's secondary modifier: Cmd on macOS, Ctrl elsewhere. On
/// Linux and Windows `cmd-` is the Super key, which the picker does not listen to, and the
/// input binds Ctrl+Backspace (delete to word start), not Cmd+Backspace.
fn secondary_key(cx: &mut TestAppContext, rig: &Rig, key: &str) {
    let mac = cx.update(|cx| cx.platform_info().is_mac());
    let modifier = if mac { "cmd" } else { "ctrl" };
    keys(cx, rig, &format!("{modifier}-{key}"));
}

/// Ids of the listed models, in order.
fn listed(cx: &mut TestAppContext, rig: &Rig) -> Vec<String> {
    picker(cx, rig).read_with(cx, |picker, cx| {
        picker
            .groups(cx)
            .into_iter()
            .flat_map(|g| g.shown.into_iter().map(|m| m.id))
            .collect()
    })
}

fn headings(cx: &mut TestAppContext, rig: &Rig) -> Vec<String> {
    picker(cx, rig).read_with(cx, |picker, cx| {
        picker.groups(cx).into_iter().map(|g| g.label).collect()
    })
}

/// Position of the keyboard among the pickable rows.
fn cursor(cx: &mut TestAppContext, rig: &Rig) -> usize {
    picker(cx, rig).read_with(cx, |picker, cx| {
        let pickable = picker.pickable(cx);
        picker.cursor_at(&pickable, cx)
    })
}

/// Selection key (the id: the fixture has no nodes) of the highlighted model.
fn highlighted(cx: &mut TestAppContext, rig: &Rig) -> String {
    picker(cx, rig).read_with(cx, |picker, cx| {
        let pickable = picker.pickable(cx);
        let at = picker.cursor_at(&pickable, cx);
        pickable[at].key.clone()
    })
}

/// Close the picker and open it again.
fn open_again(cx: &mut TestAppContext, rig: &Rig) {
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.model_picker.update(cx, |picker, cx| picker.close(cx));
            app.open_model_picker(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
}

fn is_open(cx: &mut TestAppContext, rig: &Rig) -> bool {
    picker(cx, rig).read_with(cx, |picker, _| picker.is_open())
}

/// A provider whose models the agent could not list is named under the
/// search field; without errors nothing is shown.
#[gpui_kit::test]
fn listing_errors_are_shown_under_the_search(cx: &mut TestAppContext) {
    let shown = |cx: &mut TestAppContext, rig: &Rig| {
        VisualTestContext::from_window(rig.handle, cx)
            .debug_bounds("model-listing-errors")
            .is_some()
    };
    let clean = rig(cx, 0, Page::Start, |_| {});
    assert!(!shown(cx, &clean));

    let failing = rig(cx, 0, Page::Start, |s| {
        s.runtime_mut_for_test("test-agent")
            .models_state
            .model_errors
            .insert("anthropic".into(), "401 Unauthorized".into());
    });
    assert!(shown(cx, &failing));
}

#[test]
fn listing_error_lines_are_short_and_single_line() {
    assert_eq!(
        super::listing_error_line("anthropic", "401 Unauthorized"),
        "Could not list anthropic models: 401 Unauthorized"
    );
    let long = "x".repeat(500);
    let line = super::listing_error_line("p", &long);
    assert!(line.ends_with('…'));
    assert!(line.chars().count() < 200);
    assert_eq!(
        super::listing_error_line("p", "first\nsecond"),
        "Could not list p models: first…"
    );
}

#[gpui_kit::test]
fn model_search_cases(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |_| {});
    let first = |cx: &mut TestAppContext, q: &str| {
        search(cx, &rig, q);
        listed(cx, &rig)
    };
    assert_eq!(
        first(cx, "anthropic sonnet"),
        ["anthropic/claude-sonnet-4-5"]
    );
    assert_eq!(first(cx, "sonnet 4.5")[0], "anthropic/claude-sonnet-4-5");
    let gpt = first(cx, "gpt5");
    assert_eq!(gpt[0], "openai/gpt-5");
    assert!(!gpt.contains(&"google/gemini-2.5-pro".to_string()));
    assert_eq!(first(cx, "cl son")[0], "anthropic/claude-sonnet-4-5");
    assert_eq!(first(cx, "sonet")[0], "anthropic/claude-sonnet-4-5");
    assert!(first(cx, "zzzzzz").is_empty());
    // Groups follow their best match, and Recent is hidden while searching.
    rig.app.update(cx, |app, cx| {
        app.store.update(cx, |s, cx| {
            s.choose_launch_model("test-agent", "build", "openai/o3".into(), cx)
        })
    });
    search(cx, &rig, "");
    assert_eq!(headings(cx, &rig)[0], "Recent");
    search(cx, &rig, "o3");
    assert!(!headings(cx, &rig).contains(&"Recent".to_string()));
}

#[gpui_kit::test]
fn picker_opens_on_the_current_model(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |s| {
        s.prefs_mut()
            .launch_models
            .insert("test-agent".into(), "openai/gpt-5-mini".into());
    });
    // Nothing else was used recently: the current model leads the recent
    // group, is highlighted, and its row is in view.
    assert_eq!(highlighted(cx, &rig), "openai/gpt-5-mini");
    assert!(row_in_view(cx, &rig));
}

/// Regression: `op` listed an openrouter model first, on the provider's
/// name alone (`openrouter` begins with it), above `claude-opus-*`.
#[gpui_kit::test]
fn a_name_match_beats_a_provider_match(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |store| {
        crate::store::launch::add_models_for_test(
            store,
            json!([
                { "id": "openrouter/thinkingmachines/inkling-2-mini",
                  "label": "Inkling 2 Mini", "provider": "openrouter" },
                { "id": "anthropic/claude-opus-4",
                  "label": "Claude Opus 4", "provider": "anthropic" },
            ]),
        )
    });
    search(cx, &rig, "op");
    let found = listed(cx, &rig);
    assert_eq!(found[0], "anthropic/claude-opus-4", "{found:?}");
    // Still listed, through its provider, below the name match.
    assert!(
        found.contains(&"openrouter/thinkingmachines/inkling-2-mini".to_string()),
        "{found:?}"
    );
    // The provider alone still finds all of its models.
    search(cx, &rig, "openrouter");
    assert_eq!(
        listed(cx, &rig),
        ["openrouter/thinkingmachines/inkling-2-mini"]
    );
}

#[gpui_kit::test]
fn within_a_provider_the_better_name_leads(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |store| {
        crate::store::launch::add_models_for_test(
            store,
            json!([
                { "id": "openrouter/thinkingmachines/inkling-2-mini",
                  "label": "Inkling 2 Mini", "provider": "openrouter" },
                { "id": "openrouter/anthropic/claude-opus-4",
                  "label": "Claude Opus 4", "provider": "openrouter" },
            ]),
        )
    });
    search(cx, &rig, "op");
    let found = listed(cx, &rig);
    // Both openrouter models match through the provider, but only the
    // opus has `op` in its own name: it leads the flat list, and the
    // inkling, matching on the provider alone, comes after it.
    let at = |id: &str| found.iter().position(|f| f == id).expect(id);
    assert_eq!(found[0], "openrouter/anthropic/claude-opus-4", "{found:?}");
    assert!(
        at("openrouter/anthropic/claude-opus-4") < at("openrouter/thinkingmachines/inkling-2-mini"),
        "{found:?}"
    );
    assert_eq!(headings(cx, &rig), ["Ready to use"]);
}

#[gpui_kit::test]
fn search_highlights_the_first_result(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |s| {
        s.prefs_mut()
            .launch_models
            .insert("test-agent".into(), "openai/gpt-5-mini".into());
    });
    keys(cx, &rig, "down");
    keys(cx, &rig, "g p t");
    let first = listed(cx, &rig)[0].clone();
    assert_eq!(highlighted(cx, &rig), first);
    assert_eq!(cursor(cx, &rig), 0);
}

#[gpui_kit::test]
fn down_skips_headings_and_wraps(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |s| {
        s.prefs_mut()
            .launch_models
            .insert("test-agent".into(), "anthropic/claude-sonnet-4-5".into());
    });
    let all = listed(cx, &rig);
    assert_eq!(highlighted(cx, &rig), all[0]);
    // Last of the Anthropic group, then the first of the next group.
    keys(cx, &rig, "down");
    assert_eq!(highlighted(cx, &rig), all[1]);
    keys(cx, &rig, "down");
    assert_eq!(highlighted(cx, &rig), all[2]);
    // Back up and around.
    keys(cx, &rig, "up up up");
    assert_eq!(highlighted(cx, &rig), *all.last().unwrap());
    keys(cx, &rig, "down");
    assert_eq!(highlighted(cx, &rig), all[0]);
    // The arrows did not reach the text field.
    let picker = picker(cx, &rig);
    picker.read_with(cx, |picker, cx| {
        assert!(picker.query.read(cx).value().is_empty())
    });
}

#[gpui_kit::test]
fn hidden_rows_are_not_reachable(cx: &mut TestAppContext) {
    let rig = rig(cx, 45, Page::Start, |_| {});
    let listed_all = listed(cx, &rig);
    let bulk = listed_all
        .iter()
        .filter(|id| id.starts_with("bulk/"))
        .count();
    assert_eq!(bulk, super::GROUP_ROW_LIMIT);
    let hidden: Vec<usize> = picker(cx, &rig).read_with(cx, |picker, cx| {
        picker.groups(cx).iter().map(|g| g.hidden).collect()
    });
    assert_eq!(hidden.iter().filter(|h| **h == 5).count(), 1);
    // Walk the whole list: only listed models are visited, then it wraps.
    let total = listed_all.len();
    let mut seen = std::collections::HashSet::new();
    for _ in 0..total {
        seen.insert(highlighted(cx, &rig));
        keys(cx, &rig, "down");
    }
    assert_eq!(seen.len(), total);
    assert!(!seen.contains("bulk/m44"));
}

/// A mesh peer's provider shares its host account and provider-wide
/// quotas on the heading, once; a row shows only a quota set on that
/// model, and an alert icon once it blocks. The search list has no
/// headings: the shared budget goes on the provider's first row.
/// Launching on another node: that node pays, so neither shows this
/// machine's budget.
/// Another machine's group holds several providers: what a provider's models share is on
/// its first row, wherever that is listed; the other rows have only their own quotas.
#[gpui_kit::test]
fn remote_usage_sits_on_the_providers_first_row(cx: &mut TestAppContext) {
    const SHOWN: [&str; 3] = [
        "remote-usage:provider/model-0:meter",
        "remote-usage:provider/model-1:meter",
        "remote-usage:provider/model-2:blocked",
    ];
    let rig = rig(cx, 0, Page::Start, |s| {
        crate::store::remote_usage::fixtures::seed(s, "test-agent", crate::util::now_ms())
    });
    let shown = |cx: &mut TestAppContext| {
        let mut visual = VisualTestContext::from_window(rig.handle, cx);
        SHOWN.map(|selector| visual.debug_bounds(selector).is_some())
    };
    assert_eq!(shown(cx), [true, false, true]);

    // `model-1` has no quota of its own, but leads the matches.
    search(cx, &rig, "provider/model");
    assert_eq!(listed(cx, &rig)[0], "provider/model-1");
    assert_eq!(shown(cx), [true; 3]);

    // The first of the recent rows carries it too.
    search(cx, &rig, "");
    let store = rig.app.read_with(cx, |app, _| app.store.clone());
    cx.update_window(rig.handle, |_, window, cx| {
        store.update(cx, |s, cx| {
            let key = |m: &crate::store::Model| (m.model == "model-1").then(|| m.key());
            let key = s.models("test-agent").iter().find_map(key).unwrap();
            s.prefs_mut()
                .recent_models
                .insert("test-agent".into(), vec![key]);
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(shown(cx), [true; 3]);

    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                s.set_launch_target("test-agent", Some("thor-id".into()), cx)
            });
            app.open_model_picker(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
    search(cx, &rig, "provider/model");
    assert_eq!(listed(cx, &rig).len(), 3, "the rows are still listed");
    assert_eq!(shown(cx), [false; 3], "another node pays");
}

#[gpui_kit::test]
fn local_account_usage_moves_from_heading_to_first_recent_row(cx: &mut TestAppContext) {
    use crate::store::accounts::AccountEntry;
    use querymt::plugin::{ProviderAccount, UsageLimit};

    const FIRST: &str = "anthropic/claude-sonnet-4-5";
    const SECOND: &str = "anthropic/claude-haiku-4-5";
    const HEADING: &str = "model-usage:anthropic";
    const FIRST_ROW: &str = "model-usage:anthropic/claude-sonnet-4-5";
    const SECOND_ROW: &str = "model-usage:anthropic/claude-haiku-4-5";
    let rig = rig(cx, 0, Page::Start, |store| {
        let mut account = ProviderAccount::new();
        account.push_limit(UsageLimit::new("weekly", 100.));
        store
            .runtime_mut_for_test("test-agent")
            .auth_state
            .accounts
            .by_provider
            .insert("anthropic".into(), AccountEntry::Ok(account));
        store
            .prefs_mut()
            .recent_models
            .insert("test-agent".into(), vec![FIRST.into()]);
    });
    let shown = |cx: &mut TestAppContext, selector| {
        VisualTestContext::from_window(rig.handle, cx)
            .debug_bounds(selector)
            .is_some()
    };
    assert!(shown(cx, HEADING));
    assert!(!shown(cx, FIRST_ROW));

    cx.update_window(rig.handle, |_, window, cx| {
        let store = rig.app.read(cx).store.clone();
        store.update(cx, |store, cx| {
            store
                .prefs_mut()
                .recent_models
                .insert("test-agent".into(), vec![FIRST.into(), SECOND.into()]);
            cx.notify();
        });
        window.render_frame(cx);
    })
    .unwrap();
    assert!(!shown(cx, HEADING));
    assert!(shown(cx, FIRST_ROW));
    assert!(!shown(cx, SECOND_ROW));
}

#[gpui_kit::test]
fn a_nameless_node_shows_its_short_peer_id(cx: &mut TestAppContext) {
    let peer = "12D3KooWAbCdEfGhIjKlMnOpQrStUvWxYz1234";
    let named = "12D3KooWZyXwVuTsRqPoNmLkJiHgFeDcBa9876";
    let rig = rig(cx, 0, Page::Start, |store| {
        crate::store::launch::add_models_for_test(
            store,
            json!([
                { "id": "codex/gpt-6.2-sol", "label": "gpt-6.2-sol",
                  "provider": "codex", "node_id": peer },
                { "id": "codex/gpt-6.2-luna", "label": "gpt-6.2-luna",
                  "provider": "codex", "node_id": named },
            ]),
        );
        crate::store::launch::set_mesh_nodes_for_test(store, &[(named, "peer-beta")]);
    });
    let heads = headings(cx, &rig);
    assert!(
        heads.contains(&"12D3KooWAbCd\u{2026}WxYz1234".to_string()),
        "{heads:?}"
    );
    // The mesh's own name wins over the id.
    assert!(heads.contains(&"peer-beta".to_string()), "{heads:?}");
    // The full id still finds it.
    search(cx, &rig, peer);
    assert_eq!(listed(cx, &rig), ["codex/gpt-6.2-sol"]);
}

/// Two nodes with the same name keep a group each: the groups follow
/// the node ID, the name is only the heading.
#[gpui_kit::test]
fn nodes_with_the_same_name_stay_apart(cx: &mut TestAppContext) {
    let (a, b) = (
        "12D3KooWAbCdEfGhIjKlMnOpQrStUvWxYz1234",
        "12D3KooWZyXwVuTsRqPoNmLkJiHgFeDcBa9876",
    );
    let rig = rig(cx, 0, Page::Start, |store| {
        crate::store::launch::add_models_for_test(
            store,
            json!([
                { "id": "codex/gpt-6.2-sol", "label": "gpt-6.2-sol",
                  "provider": "codex", "node_id": a, "node_label": "peer-twin" },
                { "id": "codex/gpt-6.2-luna", "label": "gpt-6.2-luna",
                  "provider": "codex", "node_id": b, "node_label": "peer-twin" },
            ]),
        );
    });
    let twins = headings(cx, &rig)
        .into_iter()
        .filter(|h| h == "peer-twin")
        .count();
    assert_eq!(twins, 2);
}

#[gpui_kit::test]
fn the_heading_in_view_stays_pinned(cx: &mut TestAppContext) {
    let rig = rig(cx, 30, Page::Start, |_| {});
    let picker = picker(cx, &rig);
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    // At the top nothing is pinned.
    draw(cx);
    assert!(picker.read_with(cx, |p, _| p.sticky_heading()).is_none());
    // Into the long `bulk` group: its heading is pinned at the top.
    let (row, label) = picker.read_with(cx, |p, _| {
        let h = p.headings.borrow();
        let bulk = h.iter().find(|h| h.label == "bulk").unwrap();
        (bulk.row, bulk.label.clone())
    });
    let scroll = picker.read_with(cx, |p, _| p.scroll.clone());
    let origin = scroll.bounds().top();
    let top = scroll.bounds_for_item(row + 3).unwrap().top() - origin;
    scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), -top));
    draw(cx);
    draw(cx);
    let (heading, push) = picker
        .read_with(cx, |p, _| p.sticky_heading())
        .expect("pinned heading");
    assert_eq!(heading.label, label);
    assert_eq!(push, 0.);
    assert!(
        VisualTestContext::from_window(rig.handle, cx)
            .debug_bounds("model-sticky-heading")
            .is_some()
    );
}

#[gpui_kit::test]
fn highlight_scrolls_into_view(cx: &mut TestAppContext) {
    let rig = rig(cx, 30, Page::Start, |_| {});
    for _ in 0..20 {
        keys(cx, &rig, "down");
    }
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    picker(cx, &rig).read_with(cx, |picker, cx| {
        let pickable = picker.pickable(cx);
        let ix = pickable[picker.cursor_at(&pickable, cx)].child;
        let list = picker.scroll.bounds();
        let row = picker.scroll.bounds_for_item(ix).expect("row laid out");
        let offset = picker.scroll.offset().y;
        let (top, bottom) = (row.top() + offset, row.bottom() + offset);
        assert!(
            top >= list.top() && bottom <= list.bottom(),
            "row {row:?} at offset {offset:?} not in {list:?}"
        );
    });
}

/// Moving up keeps the row below the pinned heading, not under it.
#[gpui_kit::test]
fn moving_up_clears_the_pinned_heading(cx: &mut TestAppContext) {
    let rig = rig(cx, 30, Page::Start, |_| {});
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    for _ in 0..25 {
        keys(cx, &rig, "down");
    }
    draw(cx);
    let mut scrolled_up = 0;
    let mut last = picker(cx, &rig).read_with(cx, |p, _| p.scroll.offset().y);
    for _ in 0..22 {
        keys(cx, &rig, "up");
        draw(cx);
        draw(cx);
        picker(cx, &rig).read_with(cx, |picker, cx| {
            let pickable = picker.pickable(cx);
            let ix = pickable[picker.cursor_at(&pickable, cx)].child;
            let list = picker.scroll.bounds();
            let row = picker.scroll.bounds_for_item(ix).expect("row laid out");
            let offset = picker.scroll.offset().y;
            if offset > last {
                scrolled_up += 1;
            }
            last = offset;
            let top = row.top() + offset;
            // The pinned heading covers the top of the list.
            let covered = picker
                .sticky_heading()
                .map_or(gpui_kit::px(0.), |(h, push)| {
                    let height = picker
                        .scroll
                        .bounds_for_item(h.row)
                        .map_or(gpui_kit::px(0.), |b| b.size.height);
                    height + gpui_kit::px(push)
                });
            assert!(
                top >= list.top() + covered,
                "row {ix} at {top:?} under the heading (to {:?})",
                list.top() + covered
            );
        });
    }
    assert!(scrolled_up > 0, "moving up never scrolled");
}

/// Moving down across a group boundary scrolls the next group's first
/// row (and its heading) into view.
#[gpui_kit::test]
fn moving_down_shows_the_next_groups_first_row(cx: &mut TestAppContext) {
    let rig = rig(cx, 30, Page::Start, |_| {});
    let draw = |cx: &mut TestAppContext| {
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
    };
    draw(cx);
    let mut firsts = 0;
    for _ in 0..12 {
        keys(cx, &rig, "down");
        draw(cx);
        draw(cx);
        picker(cx, &rig).read_with(cx, |picker, cx| {
            let pickable = picker.pickable(cx);
            let ix = pickable[picker.cursor_at(&pickable, cx)].child;
            let list = picker.scroll.bounds();
            let row = picker.scroll.bounds_for_item(ix).expect("row laid out");
            let offset = picker.scroll.offset().y;
            let (top, bottom) = (row.top() + offset, row.bottom() + offset);
            if picker.headings.borrow().iter().any(|h| h.row + 1 == ix) {
                firsts += 1;
            }
            assert!(
                top >= list.top() && bottom <= list.bottom(),
                "row {ix} ({top:?}..{bottom:?}) not in {list:?}"
            );
        });
    }
    assert!(firsts >= 3, "crossed {firsts} group boundaries");
}

#[gpui_kit::test]
fn enter_picks_the_highlighted_model(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Session, |_| {});
    search(cx, &rig, "gpt");
    keys(cx, &rig, "down enter");
    cx.run_until_parked();
    let request: serde_json::Value =
        serde_json::from_str(&rig.requests.try_recv().unwrap()).unwrap();
    assert_eq!(request["method"], "session/set_config_option");
    assert_eq!(request["params"]["configId"], "model");
    assert_eq!(request["params"]["value"], "openai/gpt-5-mini");
    assert!(!is_open(cx, &rig));
}

#[gpui_kit::test]
fn enter_with_no_results_does_nothing(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Session, |_| {});
    search(cx, &rig, "zzzzzz");
    keys(cx, &rig, "enter");
    cx.run_until_parked();
    assert!(rig.requests.try_recv().is_err());
    assert!(is_open(cx, &rig));
}

/// model-picker / Enter on the Start page: the pick is the launch mode's model.
#[gpui_kit::test]
fn enter_on_the_start_page(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |s| {
        s.prefs_mut().launch_mode = "plan".into()
    });
    search(cx, &rig, "sonnet");
    keys(cx, &rig, "enter");
    rig.app.read_with(cx, |app, cx| {
        let store = app.store.read(cx);
        let model = store.launch_model("test-agent", "plan").unwrap();
        assert_eq!(model.id, "anthropic/claude-sonnet-4-5");
        assert_eq!(
            store.prefs().mode_picks["test-agent"]["plan"],
            "anthropic/claude-sonnet-4-5"
        );
        assert!(!store.prefs().mode_picks["test-agent"].contains_key("build"));
        assert_eq!(
            store.prefs().recent_models["test-agent"][0],
            "anthropic/claude-sonnet-4-5"
        );
    });
    assert!(!is_open(cx, &rig));
}

const SONNET: &str = "anthropic/claude-sonnet-4-5";
const GPT5: &str = "openai/gpt-5";
const MINI: &str = "openai/gpt-5-mini";
const O3: &str = "openai/o3";

/// Seed the agent's recent picks, oldest first (no mode).
fn recent(store: &mut AgentsStore, keys: &[&str]) {
    for key in keys {
        store.note_pick("test-agent", None, key);
    }
}

/// A session in `mode` on `model` (the Session page).
fn in_mode(mode: &'static str, model: Option<&'static str>) -> impl FnOnce(&mut SessionView) {
    move |view| {
        view.mode = Some(mode.into());
        view.model = model.map(str::to_owned);
    }
}

/// The first group: its heading and the ids of its rows.
fn first_group(cx: &mut TestAppContext, rig: &Rig) -> (String, Vec<String>) {
    picker(cx, rig).read_with(cx, |picker, cx| {
        let group = picker.groups(cx).into_iter().next().expect("a group");
        let rows = group.shown.iter().map(|m| m.id.clone()).collect();
        (group.label, rows)
    })
}

/// The scroller's rows' bounds fit inside the scroller (after a frame).
fn row_in_view(cx: &mut TestAppContext, rig: &Rig) -> bool {
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    picker(cx, rig).read_with(cx, |picker, cx| {
        let pickable = picker.pickable(cx);
        let child = pickable[picker.cursor_at(&pickable, cx)].child;
        let list = picker.scroll.bounds();
        let row = picker.scroll.bounds_for_item(child).expect("row laid out");
        let offset = picker.scroll.offset().y;
        row.top() + offset >= list.top() && row.bottom() + offset <= list.bottom()
    })
}

#[gpui_kit::test]
fn recent_group_in_a_session(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        0,
        Page::Session,
        |s| recent(s, &[GPT5, MINI, SONNET]),
        in_mode("plan", Some(MINI)),
    );
    let (heading, rows) = first_group(cx, &rig);
    assert_eq!(heading, "Recent");
    // The current model first, then the picks, newest first.
    assert_eq!(rows, [MINI, SONNET, GPT5]);
    // The highlight starts on the previous model, not the current one.
    assert_eq!(highlighted(cx, &rig), SONNET);
}

#[gpui_kit::test]
fn recent_group_in_the_delegate_dialog(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |_| {});
    // What the delegate dialog sets: no mode, its own recent models and route.
    let models = rig.app.read_with(cx, |app, cx| {
        let store = app.store.read(cx);
        [O3, GPT5]
            .iter()
            .map(|id| {
                store
                    .models("test-agent")
                    .iter()
                    .find(|m| m.id == *id)
                    .unwrap()
                    .clone()
            })
            .collect::<Vec<_>>()
    });
    picker(cx, &rig).update(cx, |picker, _| {
        picker.set_target(Some(super::Target::Launch {
            agent: "test-agent".into(),
            local: true,
            mode: None,
            delegate: None,
        }));
        picker.set_overrides(Some(models), Some(Some(MINI.into())));
    });
    let (heading, rows) = first_group(cx, &rig);
    assert_eq!(heading, "Recent");
    assert_eq!(rows, [MINI, O3, GPT5]);
}

#[gpui_kit::test]
fn recent_model_is_not_repeated_under_its_provider(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        0,
        Page::Session,
        |s| recent(s, &[SONNET]),
        in_mode("plan", Some(MINI)),
    );
    let (_, rows) = first_group(cx, &rig);
    assert!(rows.iter().any(|id| id == SONNET));
    let all = listed(cx, &rig);
    assert_eq!(all.iter().filter(|id| *id == SONNET).count(), 1, "{all:?}");
    assert_eq!(all.iter().filter(|id| *id == MINI).count(), 1, "{all:?}");
}

#[gpui_kit::test]
fn no_recent_group(cx: &mut TestAppContext) {
    let rig = rig_with(cx, 0, Page::Session, |_| {}, in_mode("build", None));
    picker(cx, &rig).read_with(cx, |picker, cx| {
        let first = picker.groups(cx).into_iter().next().unwrap();
        assert_eq!(
            first.kind,
            super::Kind::Source(super::Source::Provider("anthropic".into()))
        );
        assert_eq!(first.label, "anthropic");
    });
}

#[gpui_kit::test]
fn picker_opens_on_the_previous_model(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        0,
        Page::Session,
        |s| recent(s, &[SONNET, MINI]),
        in_mode("build", Some(MINI)),
    );
    assert_eq!(highlighted(cx, &rig), SONNET);
    keys(cx, &rig, "enter");
    cx.run_until_parked();
    let request: serde_json::Value =
        serde_json::from_str(&rig.requests.try_recv().unwrap()).unwrap();
    assert_eq!(request["params"]["configId"], "model");
    assert_eq!(request["params"]["value"], SONNET);
}

#[gpui_kit::test]
fn the_current_model_is_in_view_when_the_picker_opens(cx: &mut TestAppContext) {
    let rig = rig(cx, 30, Page::Start, |s| {
        s.prefs_mut()
            .launch_models
            .insert("test-agent".into(), "bulk/m25".into());
    });
    assert_eq!(highlighted(cx, &rig), "bulk/m25");
    assert!(row_in_view(cx, &rig));
}

/// The scroll position of an earlier opening does not hide the highlight
/// of the next one.
#[gpui_kit::test]
fn highlight_is_in_view_when_the_picker_opens(cx: &mut TestAppContext) {
    let rig = rig(cx, 30, Page::Start, |_| {});
    let scroll = picker(cx, &rig).read_with(cx, |p, _| p.scroll.clone());
    scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), -gpui_kit::px(900.)));
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.model_picker.update(cx, |picker, cx| {
                picker.close(cx);
            });
            app.open_model_picker(window, cx);
        });
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert!(row_in_view(cx, &rig));
    assert_eq!(scroll.offset().y, gpui_kit::px(0.), "back at the top");
}

#[gpui_kit::test]
fn refresh_while_open(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |_| {});
    for _ in 0..10 {
        if highlighted(cx, &rig) == GPT5 {
            break;
        }
        keys(cx, &rig, "down");
    }
    assert_eq!(highlighted(cx, &rig), GPT5);
    // A refresh brings three models that sort above it.
    rig.app.update(cx, |app, cx| {
        app.store.update(cx, |s, cx| {
            crate::store::launch::add_models_for_test(
                s,
                json!([
                    { "id": "new/a", "label": "New A", "provider": "new" },
                    { "id": "new/b", "label": "New B", "provider": "new" },
                    { "id": "new/c", "label": "New C", "provider": "new" },
                ]),
            );
            s.runtime_mut_for_test("test-agent")
                .models_state
                .models
                .rotate_right(3);
            cx.notify();
        })
    });
    assert_eq!(highlighted(cx, &rig), GPT5);
    keys(cx, &rig, "enter");
    rig.app.read_with(cx, |app, cx| {
        let model = app
            .store
            .read(cx)
            .launch_model("test-agent", "build")
            .unwrap();
        assert_eq!(model.id, GPT5);
    });
}

#[gpui_kit::test]
fn highlighted_model_disappears(cx: &mut TestAppContext) {
    let key = crate::store::types::model::model_key("codex/remote", Some("peer-thor"));
    let rig = rig(cx, 0, Page::Start, |store| {
        crate::store::launch::add_models_for_test(
            store,
            json!([{ "id": "codex/remote", "label": "Remote", "provider": "codex",
                     "node_id": "peer-thor", "node_label": "thor" }]),
        )
    });
    picker(cx, &rig).update(cx, |picker, _| *picker.cursor.get_mut() = Some(key.clone()));
    assert_eq!(highlighted(cx, &rig), key);
    // `thor` leaves the mesh.
    rig.app.update(cx, |app, cx| {
        app.store.update(cx, |s, cx| {
            s.runtime_mut_for_test("test-agent")
                .models_state
                .models
                .retain(|m| m.node_id.is_none());
            cx.notify();
        })
    });
    // Back where it starts when the picker opens: the current model.
    assert_eq!(highlighted(cx, &rig), SONNET);
    assert_eq!(cursor(cx, &rig), 0);
    // Drawn there, it stays there when `thor` comes back.
    assert!(is_open(cx, &rig));
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    rig.app.update(cx, |app, cx| {
        app.store.update(cx, |s, cx| {
            crate::store::launch::add_models_for_test(
                s,
                json!([{ "id": "codex/remote", "label": "Remote", "provider": "codex",
                         "node_id": "peer-thor", "node_label": "thor" }]),
            );
            cx.notify();
        })
    });
    assert_eq!(highlighted(cx, &rig), SONNET);
}

/// When the highlighted model leaves a scrolled list, the row the
/// highlight returns to is brought into view.
#[gpui_kit::test]
fn the_returned_highlight_is_in_view(cx: &mut TestAppContext) {
    let key = crate::store::types::model::model_key("codex/remote", Some("peer-thor"));
    let rig = rig(cx, 30, Page::Start, |store| {
        crate::store::launch::add_models_for_test(
            store,
            json!([{ "id": "codex/remote", "label": "Remote", "provider": "codex",
                     "node_id": "peer-thor", "node_label": "thor" }]),
        )
    });
    picker(cx, &rig).update(cx, |picker, _| *picker.cursor.get_mut() = Some(key.clone()));
    let scroll = picker(cx, &rig).read_with(cx, |p, _| p.scroll.clone());
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    scroll.set_offset(gpui_kit::point(gpui_kit::px(0.), -gpui_kit::px(900.)));
    rig.app.update(cx, |app, cx| {
        app.store.update(cx, |s, cx| {
            s.runtime_mut_for_test("test-agent")
                .models_state
                .models
                .retain(|m| m.node_id.is_none());
            cx.notify();
        })
    });
    cx.update_window(rig.handle, |_, window, cx| {
        window.render_frame(cx);
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(highlighted(cx, &rig), SONNET);
    assert!(row_in_view(cx, &rig));
}

/// The position (window coordinates) of the middle of the model row `n`.
fn row_centre(cx: &mut TestAppContext, rig: &Rig, n: usize) -> gpui_kit::Point<gpui_kit::Pixels> {
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    picker(cx, rig).read_with(cx, |picker, cx| {
        let child = picker.pickable(cx)[n].child;
        picker
            .scroll
            .bounds_for_item(child)
            .expect("row laid out")
            .center()
    })
}

fn move_mouse(cx: &mut TestAppContext, rig: &Rig, at: gpui_kit::Point<gpui_kit::Pixels>) {
    VisualTestContext::from_window(rig.handle, cx).simulate_mouse_move(
        at,
        None,
        gpui_kit::Modifiers::none(),
    );
    cx.run_until_parked();
}

#[gpui_kit::test]
fn hover_then_enter(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |_| {});
    assert_eq!(cursor(cx, &rig), 0);
    let fourth = picker(cx, &rig).read_with(cx, |p, cx| p.pickable(cx)[3].key.clone());
    let at = row_centre(cx, &rig, 3);
    move_mouse(cx, &rig, at);
    // One highlight, on the row under the mouse (the fill follows it).
    assert_eq!(highlighted(cx, &rig), fourth);
    assert_eq!(cursor(cx, &rig), 3);
    keys(cx, &rig, "enter");
    rig.app.read_with(cx, |app, cx| {
        let model = app
            .store
            .read(cx)
            .launch_model("test-agent", "build")
            .unwrap();
        assert_eq!(model.key(), fourth);
    });
}

#[gpui_kit::test]
fn arrow_keys_with_a_resting_mouse(cx: &mut TestAppContext) {
    let rig = rig(cx, 30, Page::Start, |_| {});
    let at = row_centre(cx, &rig, 1);
    move_mouse(cx, &rig, at);
    assert_eq!(cursor(cx, &rig), 1);
    for _ in 0..3 {
        keys(cx, &rig, "down");
    }
    // The list scrolled under the resting mouse; the highlight is three
    // models further down, not on the row under the mouse.
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(cursor(cx, &rig), 4);
}

/// Models for the search ranking tests: `claude-sonnet-4` ahead of the
/// fixture's `claude-sonnet-4-5` in the catalog.
fn with_sonnet_4(store: &mut AgentsStore) {
    crate::store::launch::add_models_for_test(
        store,
        json!([{ "id": "anthropic/claude-sonnet-4", "label": "Claude Sonnet 4",
                 "provider": "anthropic" }]),
    );
    store
        .runtime_mut_for_test("test-agent")
        .models_state
        .models
        .rotate_right(1);
}

#[gpui_kit::test]
fn one_list_across_providers(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |store| {
        let mut extra = vec![json!({ "id": "openrouter/anthropic/claude-sonnet-4-5",
            "label": "Claude Sonnet 4.5", "provider": "openrouter" })];
        extra.extend((0..10).map(|i| {
            json!({ "id": format!("openrouter/vendor/songbird-{i}"),
                    "label": format!("Songbird {i}"), "provider": "openrouter" })
        }));
        crate::store::launch::add_models_for_test(store, json!(extra));
    });
    search(cx, &rig, "sonnet 4 5");
    let found = listed(cx, &rig);
    let mut first_two = found[..2].to_vec();
    first_two.sort();
    assert_eq!(
        first_two,
        [
            "anthropic/claude-sonnet-4-5",
            "openrouter/anthropic/claude-sonnet-4-5"
        ],
        "{found:?}"
    );
    // One list for all providers.
    assert_eq!(headings(cx, &rig), ["Ready to use"]);
}

#[gpui_kit::test]
fn a_recent_pick_does_not_move_up(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |store| {
        crate::store::launch::add_models_for_test(
            store,
            json!([{ "id": "google/gemini-pro-t5", "label": "Gemini Pro T5",
                     "provider": "google" }]),
        );
        recent(store, &["google/gemini-pro-t5"]);
    });
    search(cx, &rig, "gpt5");
    let found = listed(cx, &rig);
    let at = |id: &str| found.iter().position(|f| f == id).expect(id);
    assert!(at(GPT5) < at("google/gemini-pro-t5"), "{found:?}");
}

/// `with_sonnet_4` puts the shorter name first in the catalog; a recent
/// pick of the longer one does not change that.
#[gpui_kit::test]
fn a_recent_pick_keeps_the_match_order(cx: &mut TestAppContext) {
    let rig = rig(cx, 0, Page::Start, |store| {
        with_sonnet_4(store);
        recent(store, &[SONNET]);
    });
    search(cx, &rig, "sonnet");
    assert_eq!(listed(cx, &rig)[0], "anthropic/claude-sonnet-4");
}

/// Whether the page's prompt (Start's or the session's) has the focus.
fn prompt_focused(cx: &mut TestAppContext, rig: &Rig) -> bool {
    cx.update_window(rig.handle, |_, window, cx| {
        let app = rig.app.read(cx);
        let prompt = if app.page == Page::Session {
            app.pane.read(cx).composer.prompt.clone()
        } else {
            app.start.prompt.clone()
        };
        gpui_kit::Focusable::focus_handle(&prompt, cx).is_focused(window)
    })
    .unwrap()
}

#[gpui_kit::test]
fn picking_a_model_returns_focus_to_the_prompt(cx: &mut TestAppContext) {
    for page in [Page::Start, Page::Session] {
        let rig = rig(cx, 0, page, |_| {});
        assert!(!prompt_focused(cx, &rig), "the picker's search has focus");
        search(cx, &rig, "sonnet");
        keys(cx, &rig, "enter");
        assert!(prompt_focused(cx, &rig), "{page:?}: prompt after picking");
    }
}

#[gpui_kit::test]
fn escape_closes_the_picker_and_focuses_the_prompt(cx: &mut TestAppContext) {
    for page in [Page::Start, Page::Session] {
        let rig = rig(cx, 0, page, |_| {});
        keys(cx, &rig, "escape");
        assert!(!is_open(cx, &rig));
        assert!(prompt_focused(cx, &rig), "{page:?}: prompt after Esc");
    }
}

#[gpui_kit::test]
fn escape_closes_the_options_and_focuses_the_prompt(cx: &mut TestAppContext) {
    for page in [Page::Start, Page::Session] {
        let rig = rig(cx, 0, page, |_| {});
        // Closed first: its closing hands the focus to the prompt.
        rig.app.update(cx, |app, cx| {
            app.model_picker.update(cx, |picker, cx| {
                picker.close(cx);
            })
        });
        cx.run_until_parked();
        cx.update_window(rig.handle, |_, window, cx| {
            rig.app.update(cx, |app, cx| {
                app.start.options_open = page == Page::Start;
                app.pane.update(cx, |pane, _| {
                    pane.composer.options_open = page == Page::Session
                });
                // A click on the Options button leaves the shell focused.
                app.app_focus.focus(window, cx);
            });
            window.render_frame(cx);
        })
        .unwrap();
        assert!(!prompt_focused(cx, &rig));
        keys(cx, &rig, "escape");
        rig.app.read_with(cx, |app, cx| {
            assert!(!app.start.options_open && !app.pane.read(cx).composer.options_open)
        });
        assert!(prompt_focused(cx, &rig), "{page:?}: prompt after Esc");
    }
}

#[gpui_kit::test]
fn a_read_only_session_keeps_focus_on_the_shell(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        0,
        Page::Session,
        |_| {},
        |view| {
            view.access = Some(crate::session::SessionAccess {
                reason: None,
                owner_session_id: None,
            })
        },
    );
    keys(cx, &rig, "escape");
    assert!(!prompt_focused(cx, &rig));
    cx.update_window(rig.handle, |_, window, cx| {
        assert!(rig.app.read(cx).app_focus.is_focused(window));
    })
    .unwrap();
}

// ---- recipes ------------------------------------------------------------------------

use crate::store::Model as StoreModel;

fn recipe_entry(
    id: &str,
    title: &str,
    state: &str,
    fit: &str,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut recipe = json!({
        "id": id, "title": title, "status": "production", "origin": "saved",
        "fit": fit, "state": state, "caveat_count": 0, "model_file": format!("{id}.gguf"),
    });
    if let (Some(r), Some(e)) = (recipe.as_object_mut(), extra.as_object()) {
        r.extend(e.clone());
    }
    json!({
        "id": format!("llama_cpp/recipe:{id}"), "label": title, "provider": "llama_cpp",
        "model": format!("recipe:{id}"), "source": "recipe", "recipe": recipe,
    })
}

/// The entry of the recipe `id` listed under `provider`.
fn recipe_entry_on(
    provider: &str,
    id: &str,
    title: &str,
    state: &str,
    extra: serde_json::Value,
) -> serde_json::Value {
    let mut entry = recipe_entry(id, title, state, "yes", extra);
    entry["id"] = json!(format!("{provider}/recipe:{id}"));
    entry["provider"] = json!(provider);
    entry
}

/// The agent advertises recipes and lists `entries`.
fn with_recipes(entries: Vec<serde_json::Value>) -> impl FnOnce(&mut AgentsStore) {
    move |store| {
        let rt = store.runtime_mut_for_test("test-agent");
        rt.connection.capabilities = Some(json!({"methods": [
            "querymt/recipes/preview", "querymt/recipes/add", "querymt/recipes/get",
            "querymt/recipes/remove", "querymt/recipes/download", "querymt/recipes/cancelDownload",
        ]}));
        rt.models_state
            .models
            .extend(entries.into_iter().map(|raw| StoreModel {
                id: raw["id"].as_str().unwrap().to_string(),
                label: raw["label"].as_str().unwrap().to_string(),
                provider: raw["provider"].as_str().unwrap().to_string(),
                model: raw["model"].as_str().unwrap_or("m").to_string(),
                node_id: None,
                node: None,
                context: None,
                modalities: Vec::new(),
                raw,
            }));
    }
}

fn reply(cx: &mut TestAppContext, rig: &Rig, request: &str, result: serde_json::Value) {
    let request: serde_json::Value = serde_json::from_str(request).unwrap();
    let rpc = rig.app.read_with(cx, |app, cx| {
        app.store.read(cx).rpc_of_for_test("test-agent").unwrap()
    });
    rpc.handle(&json!({ "id": request["id"], "result": result }).to_string());
    cx.run_until_parked();
}

fn reply_error(cx: &mut TestAppContext, rig: &Rig, request: &str, data: serde_json::Value) {
    let request: serde_json::Value = serde_json::from_str(request).unwrap();
    let rpc = rig.app.read_with(cx, |app, cx| {
        app.store.read(cx).rpc_of_for_test("test-agent").unwrap()
    });
    rpc.handle(&json!({ "id": request["id"], "error": {"code": -32602, "message": "Invalid params", "data": data} }).to_string());
    cx.run_until_parked();
}

fn sent(rig: &Rig, method: &str) -> Option<String> {
    let mut found = None;
    while let Ok(text) = rig.requests.try_recv() {
        if text.contains(method) {
            found = Some(text);
        }
    }
    found
}

fn highlight(cx: &mut TestAppContext, rig: &Rig, key: &str) {
    picker(cx, rig).update(cx, |p, cx| {
        *p.cursor.get_mut() = Some(key.to_string());
        p.reveal_cursor.set(true);
        cx.notify();
    });
}

fn notify(cx: &mut TestAppContext, rig: &Rig, params: serde_json::Value) {
    rig.app.update(cx, |app, cx| {
        app.store.update(cx, |s, cx| {
            s.notify_for_test("test-agent", "querymt/recipes/downloadProgress", params, cx)
        })
    });
    cx.run_until_parked();
}

/// Entries the agent lists, without advertising the recipe methods.
fn add_models(entries: Vec<serde_json::Value>) -> impl FnOnce(&mut AgentsStore) {
    move |store| {
        let rt = store.runtime_mut_for_test("test-agent");
        rt.models_state
            .models
            .extend(entries.into_iter().map(|raw| StoreModel {
                id: raw["id"].as_str().unwrap().to_string(),
                label: raw["label"].as_str().unwrap_or("m").to_string(),
                provider: raw["provider"].as_str().unwrap().to_string(),
                model: raw["model"].as_str().unwrap_or("m").to_string(),
                node_id: None,
                node: None,
                context: None,
                modalities: Vec::new(),
                raw,
            }));
    }
}

/// A cached GGUF file, with the recipe that covers it when `default_recipe` is given.
fn cached_entry(file: &str, default_recipe: Option<&str>) -> serde_json::Value {
    let mut entry = json!({
        "id": format!("llama_cpp/hf:o/r:{file}"), "label": file, "provider": "llama_cpp",
        "source": "cached", "takes_recipes": true,
    });
    if let Some(recipe) = default_recipe {
        entry["default_recipe"] = json!(recipe);
    }
    entry
}

/// The entry of a variant of the recipe `id`.
fn variant_entry(
    id: &str,
    title: &str,
    variant: &str,
    name: &str,
    state: &str,
) -> serde_json::Value {
    let mut entry = recipe_entry(
        id,
        title,
        state,
        "yes",
        json!({"variant": {"id": variant, "name": name}}),
    );
    entry["id"] = json!(format!("llama_cpp/recipe:{id}#{variant}"));
    entry["model"] = json!(format!("recipe:{id}#{variant}"));
    entry
}

fn recipe_info(
    cx: &mut TestAppContext,
    rig: &Rig,
    model_id: &str,
) -> crate::store::recipes::RecipeInfo {
    rig.app.read_with(cx, |app, cx| {
        app.store
            .read(cx)
            .models("test-agent")
            .iter()
            .find(|m| m.id == model_id)
            .and_then(StoreModel::recipe)
            .expect("a recipe row")
    })
}

fn row_state(
    cx: &mut TestAppContext,
    rig: &Rig,
    model_id: &str,
) -> crate::store::recipes::RowState {
    let info = recipe_info(cx, rig, model_id);
    rig.app.read_with(cx, |app, cx| {
        app.store.read(cx).recipe_row_state("test-agent", &info)
    })
}

/// What the recipe row of `model_id` says now.
fn facts(cx: &mut TestAppContext, rig: &Rig, model_id: &str) -> super::recipes::RowFacts {
    let info = recipe_info(cx, rig, model_id);
    let state = row_state(cx, rig, model_id);
    // The provider's name is shown only when several providers list the recipe.
    let provider = rig.app.read_with(cx, |app, cx| {
        let store = app.store.read(cx);
        let model = store
            .models("test-agent")
            .iter()
            .find(|m| m.id == model_id)
            .expect("a recipe row");
        (store.recipe_provider_count("test-agent", &info.id, model.node_id.as_deref()) > 1)
            .then(|| model.provider.clone())
    });
    super::recipes::row_facts(&info, &state, provider.as_deref(), None)
}

/// The model new sessions are given (what a pick in the Start page's picker sets).
fn launch_choice(cx: &mut TestAppContext, rig: &Rig) -> Option<String> {
    rig.app.read_with(cx, |app, cx| {
        app.store
            .read(cx)
            .prefs()
            .launch_models
            .get("test-agent")
            .cloned()
    })
}

/// Every request sent since the last read.
fn all_sent(rig: &Rig) -> Vec<String> {
    std::iter::from_fn(|| rig.requests.try_recv().ok()).collect()
}

/// The notifications on screen.
fn notifications(cx: &mut TestAppContext, rig: &Rig) -> usize {
    cx.run_until_parked();
    cx.update_window(rig.handle, |_, window, cx| {
        window.render_frame(cx);
        window.find_all("notification").len()
    })
    .unwrap()
}

/// What the agent's list says about the recipe `recipe_id` after a reload.
fn set_state(cx: &mut TestAppContext, rig: &Rig, recipe_id: &str, state: &str) {
    rig.app.update(cx, |app, cx| {
        app.store.update(cx, |s, cx| {
            for m in &mut s.runtime_mut_for_test("test-agent").models_state.models {
                if m.raw.pointer("/recipe/id").and_then(|v| v.as_str()) == Some(recipe_id) {
                    m.raw["recipe"]["state"] = json!(state);
                }
            }
            cx.notify();
        })
    });
}

fn has_element(cx: &mut TestAppContext, rig: &Rig, id: &'static str) -> bool {
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    VisualTestContext::from_window(rig.handle, cx)
        .debug_bounds(id)
        .is_some()
}

/// Open the menu on the row of the entry `row` with its button.
fn open_options(cx: &mut TestAppContext, rig: &Rig, row: &str) {
    highlight(cx, rig, row);
    assert!(row_in_view(cx, rig));
    click_id(
        cx,
        rig,
        crate::ui::kit::keyed("recipe-options", row.to_string()),
    );
}

fn click_id(cx: &mut TestAppContext, rig: &Rig, id: gpui_kit::ElementId) {
    cx.update_window(rig.handle, |_, window, cx| {
        window.render_frame(cx);
        window.click(id, cx);
    })
    .unwrap();
    cx.run_until_parked();
}

/// Choose the entry `entry` in the menu on the row of the entry `row`.
fn choose_option(cx: &mut TestAppContext, rig: &Rig, row: &str, entry: &str) {
    open_options(cx, rig, row);
    click_id(
        cx,
        rig,
        crate::ui::kit::keyed("recipe-option", entry.to_string()),
    );
}

/// The menu of a recipe's options is on screen.
fn menu_open(cx: &mut TestAppContext, rig: &Rig) -> bool {
    VisualTestContext::from_window(rig.handle, cx)
        .debug_bounds("recipe-option-menu")
        .is_some()
}

const QWEN: &str = "llama_cpp/recipe:qwen4";
const VARIANT: &str = "llama_cpp/recipe:qwen38#no-thinking";
const GEMMA: &str = "llama_cpp/recipe:gemma4";

mod recipes {
    use super::*;

    fn two() -> impl FnOnce(&mut AgentsStore) {
        with_recipes(vec![
            recipe_entry(
                "gemma4",
                "Gemma 4 31B · 24 GB",
                "missing",
                "yes",
                json!({"size_bytes": 15_408_000_000u64}),
            ),
            recipe_entry("qwen4", "Qwen4 35B · 24 GB", "ready", "yes", json!({})),
        ])
    }

    #[gpui_kit::test]
    fn ready_and_downloadable_recipes(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        // After the providers: what is on the disk, and last what must be downloaded.
        assert_eq!(
            headings(cx, &rig),
            [
                "Recent",
                "anthropic",
                "openai",
                "google",
                "This machine",
                "Download"
            ]
        );
        assert!(listed(cx, &rig).ends_with(&[QWEN.to_string(), GEMMA.to_string()]));
    }

    #[gpui_kit::test]
    fn recipe_that_does_not_fit_and_is_not_downloaded(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "big",
                "Big",
                "missing",
                "no",
                json!({"fit_reason": "needs two 24 GB GPUs"}),
            )]),
        );
        let shown =
            |cx: &mut TestAppContext| listed(cx, &rig).iter().any(|id| id.contains("recipe:big"));
        assert!(!shown(cx));
        // The last row says how many there are; Enter on it shows and hides them.
        assert_eq!(
            headings(cx, &rig).last().unwrap(),
            "1 recipe does not fit this machine"
        );
        keys(cx, &rig, "up enter");
        assert!(shown(cx));
        keys(cx, &rig, "enter");
        assert!(!shown(cx));
        // Found by search, with its reason.
        keys(cx, &rig, "b i g");
        assert!(shown(cx));
        assert_eq!(highlighted(cx, &rig), "llama_cpp/recipe:big");
    }

    #[gpui_kit::test]
    fn ready_recipe_that_does_not_fit(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "big",
                "Big",
                "ready",
                "no",
                json!({"fit_reason": "needs 24 GB"}),
            )]),
        );
        assert!(listed(cx, &rig).iter().any(|id| id.contains("recipe:big")));
    }

    #[gpui_kit::test]
    fn agent_without_recipes(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |_| {});
        assert!(!headings(cx, &rig).contains(&"Download".to_string()));
    }

    #[gpui_kit::test]
    fn covered_file(cx: &mut TestAppContext) {
        let cached = json!({"id": "llama_cpp/hf:o/r:m.gguf", "label": "m.gguf", "provider": "llama_cpp", "source": "cached", "default_recipe": QWEN});
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![
                recipe_entry("qwen4", "Qwen4 35B · 24 GB", "ready", "yes", json!({})),
                cached,
            ]),
        );
        let ids = listed(cx, &rig);
        assert!(ids.iter().any(|id| id == QWEN));
        assert!(!ids.iter().any(|id| id.contains("hf:o/r")));
    }

    /// A covered file picked before has no row in the Recent group either.
    #[gpui_kit::test]
    fn covered_file_is_not_a_recent_row(cx: &mut TestAppContext) {
        let cached = json!({"id": "llama_cpp/hf:o/r:m.gguf", "label": "m.gguf", "provider": "llama_cpp", "source": "cached", "default_recipe": QWEN});
        let rig = rig(cx, 0, Page::Start, |store| {
            with_recipes(vec![
                recipe_entry("qwen4", "Qwen4 35B · 24 GB", "ready", "yes", json!({})),
                cached,
            ])(store);
            store.prefs_mut().recent_models.insert(
                "test-agent".into(),
                vec!["llama_cpp/hf:o/r:m.gguf".into(), O3.into()],
            );
        });
        let ids = listed(cx, &rig);
        assert!(ids.iter().any(|id| id == O3));
        assert!(!ids.iter().any(|id| id.contains("hf:o/r")), "{ids:?}");
    }

    #[gpui_kit::test]
    fn search_by_model_file(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "qwen4",
                "Qwen4",
                "ready",
                "yes",
                json!({"model_file": "Qwen4-UD-IQ4_XS.gguf"}),
            )]),
        );
        search(cx, &rig, "UD-IQ4_XS");
        assert!(listed(cx, &rig).iter().any(|id| id == QWEN));
    }

    /// The repository of the model file is searched too (DEV-9).
    #[gpui_kit::test]
    fn search_by_repository(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "qwen4",
                "Qwen4",
                "ready",
                "yes",
                json!({"model_repo": "unsloth/Qwen4-35B-A3B-GGUF"}),
            )]),
        );
        search(cx, &rig, "unsloth");
        assert!(listed(cx, &rig).iter().any(|id| id == QWEN));
    }

    #[gpui_kit::test]
    fn row_of_a_recipe_that_is_not_downloaded(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "exp",
                "Exp 35B",
                "missing",
                "yes",
                json!({"status": "experimental", "size_bytes": 15_408_000_000u64,
                    "model_file": "Exp-Q4.gguf"}),
            )]),
        );
        let row = facts(cx, &rig, "llama_cpp/recipe:exp");
        assert_eq!(row.title, "Exp 35B");
        assert_eq!(row.line, "Fits this machine · experimental");
        assert_eq!(row.state.as_deref(), Some("14.4 GB"));
        assert_eq!(row.progress, None);
    }

    #[gpui_kit::test]
    fn row_of_a_recipe_of_unknown_size_says_not_downloaded(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry("x", "X", "missing", "yes", json!({}))]),
        );
        let row = facts(cx, &rig, "llama_cpp/recipe:x");
        assert_eq!(row.state.as_deref(), Some("Not downloaded"));
    }

    #[gpui_kit::test]
    fn row_of_a_production_recipe_that_is_ready(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "qwen4",
                "Qwen4 35B · 24 GB",
                "ready",
                "yes",
                json!({"size_bytes": 15_408_000_000u64}),
            )]),
        );
        let row = facts(cx, &rig, QWEN);
        assert_eq!(row.title, "Qwen4 35B · 24 GB");
        assert_eq!(row.line, "On disk");
        assert_eq!(row.state, None, "no size");
        assert!(!row.caveats && !row.pinned, "no mark");
        assert_eq!(row.progress, None);
    }

    #[gpui_kit::test]
    fn row_of_a_variant(cx: &mut TestAppContext) {
        let rig = rig_with(
            cx,
            0,
            Page::Session,
            with_recipes(vec![
                recipe_entry("qwen38", "Qwen3.8 27B · 24 GB", "ready", "yes", json!({})),
                variant_entry(
                    "qwen38",
                    "Qwen3.8 27B · 24 GB",
                    "no-thinking",
                    "No thinking",
                    "ready",
                ),
            ]),
            |view| view.model = Some(VARIANT.into()),
        );
        assert_eq!(
            facts(cx, &rig, VARIANT).title,
            "Qwen3.8 27B · 24 GB · No thinking"
        );
        // It is the session's model, and the current model's row is listed.
        let chosen = picker(cx, &rig).read_with(cx, |p, cx| p.selected_key_for_test(cx));
        assert_eq!(chosen.as_deref(), Some(VARIANT));
        assert!(listed(cx, &rig).iter().any(|id| id == VARIANT));
    }

    const PLAIN: &str = "llama_cpp/recipe:qwen38";

    /// A ready recipe with the variant "No thinking".
    fn with_variant() -> Vec<serde_json::Value> {
        vec![
            recipe_entry("qwen38", "Qwen3.8", "ready", "yes", json!({})),
            variant_entry("qwen38", "Qwen3.8", "no-thinking", "No thinking", "ready"),
        ]
    }

    /// The Recipes group has one row per recipe, and its buttons pick a variant.
    #[gpui_kit::test]
    fn a_variant_is_picked_on_the_recipes_row(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(with_variant()));
        let ids = listed(cx, &rig);
        assert!(ids.iter().any(|id| id == PLAIN));
        assert!(!ids.iter().any(|id| id == VARIANT));
        choose_option(cx, &rig, PLAIN, VARIANT);
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(VARIANT));
    }

    /// A recipe that is not on the disk, with two variants.
    fn to_download() -> Vec<serde_json::Value> {
        vec![
            recipe_entry("qwen38", "Qwen3.8", "missing", "yes", json!({})),
            variant_entry("qwen38", "Qwen3.8", "no-thinking", "No thinking", "missing"),
            variant_entry("qwen38", "Qwen3.8", "fast", "Fast", "missing"),
        ]
    }

    /// A click on a variant of a recipe that is not on the disk only changes the row; the
    /// row's button starts the download, and the variant marked last is chosen at its end.
    #[gpui_kit::test]
    fn a_variant_is_marked_without_a_download(cx: &mut TestAppContext) {
        const FAST: &str = "llama_cpp/recipe:qwen38#fast";
        let rig = rig(cx, 0, Page::Start, with_recipes(to_download()));
        choose_option(cx, &rig, PLAIN, VARIANT);
        assert_eq!(highlighted(cx, &rig), VARIANT, "the row stands for it");
        // Neither does a click on the row start it.
        click_id(cx, &rig, crate::ui::kit::keyed("model-row", VARIANT));
        assert!(sent(&rig, "recipes/download").is_none());
        assert_eq!(launch_choice(cx, &rig), None);

        click_id(cx, &rig, crate::ui::kit::keyed("recipe-download", VARIANT));
        let request = sent(&rig, "recipes/download").expect("the download starts");
        assert!(request.contains("\"qwen38\""), "{request}");

        // While it downloads another variant is only marked: no second download, no cancel.
        choose_option(cx, &rig, VARIANT, FAST);
        assert_eq!(highlighted(cx, &rig), FAST);
        let requests = all_sent(&rig);
        assert!(
            !requests.iter().any(|r| r.contains("recipes/")),
            "{requests:?}"
        );
        notify(cx, &rig, json!({"id": "qwen38", "state": "completed"}));
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(FAST));
    }

    /// Right at the end of the search text opens the options of the highlighted recipe; the
    /// arrows and Enter choose one, Escape and Left close only the menu.
    #[gpui_kit::test]
    fn the_keys_of_the_options(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(with_variant()));
        highlight(cx, &rig, PLAIN);
        for close in ["escape", "left"] {
            keys(cx, &rig, "right");
            assert!(menu_open(cx, &rig));
            keys(cx, &rig, close);
            assert!(!menu_open(cx, &rig), "{close}");
            assert!(is_open(cx, &rig), "{close} closes the menu alone");
        }
        keys(cx, &rig, "right down enter");
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(VARIANT));
        assert!(!is_open(cx, &rig), "another model was chosen");

        // Another option of the model in use: the picker stays open.
        open_again(cx, &rig);
        highlight(cx, &rig, VARIANT);
        keys(cx, &rig, "right up enter");
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(PLAIN));
        assert!(is_open(cx, &rig));
        assert!(!menu_open(cx, &rig));

        // Tab leaves the menu with its row: the keys do not act on a menu nobody sees.
        keys(cx, &rig, "right tab");
        assert!(!picker(cx, &rig).read_with(cx, |p, _| p.options_shown()));

        // In the text Right moves the caret, and a model without options has no menu.
        keys(cx, &rig, "q w e n left right x");
        let text = picker(cx, &rig).read_with(cx, |p, cx| p.query.read(cx).value().to_string());
        assert_eq!(text, "qwenx");
        search(cx, &rig, "gpt");
        keys(cx, &rig, "right");
        assert!(!menu_open(cx, &rig));
    }

    /// The button opens and closes the menu, and a click elsewhere closes it.
    #[gpui_kit::test]
    fn the_button_of_the_options(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(with_variant()));
        open_options(cx, &rig, PLAIN);
        assert!(menu_open(cx, &rig));
        click_id(cx, &rig, crate::ui::kit::keyed("recipe-options", PLAIN));
        assert!(
            !menu_open(cx, &rig),
            "the click that closed it does not reopen it"
        );
        assert!(is_open(cx, &rig));
    }

    /// The effort is inactive while the chosen variant does not think, and what was chosen
    /// comes back with a variant that does. The recipe's document is read once.
    #[gpui_kit::test]
    fn the_effort_is_inactive_without_thinking(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |s| {
            let mut entries = with_variant();
            for entry in &mut entries {
                entry["recipe"]["provider_type"] = json!("llama_cpp");
            }
            with_recipes(entries)(s);
            s.prefs_mut()
                .launch_models
                .insert("test-agent".into(), VARIANT.into());
        });
        let unused = |cx: &mut TestAppContext| {
            VisualTestContext::from_window(rig.handle, cx)
                .debug_bounds("model-effort-unused")
                .is_some()
        };
        let effort = |cx: &mut TestAppContext| {
            rig.app.read_with(cx, |app, cx| {
                app.store.read(cx).prefs().reasoning().to_string()
            })
        };
        let next = |cx: &mut TestAppContext| {
            cx.update_window(rig.handle, |_, window, cx| {
                window.dispatch_action(Box::new(crate::ui::keys::CycleReasoning), cx)
            })
            .unwrap();
            cx.run_until_parked();
        };
        // Not known yet: active, as the key shows.
        assert!(!unused(cx));
        next(cx);
        let chosen = effort(cx);
        assert_ne!(chosen, "auto");

        let requests = all_sent(&rig);
        let reads: Vec<_> = requests
            .iter()
            .filter(|r| r.contains("recipes/get"))
            .collect();
        assert_eq!(reads.len(), 1, "{requests:?}");
        reply(
            cx,
            &rig,
            reads[0],
            json!({ "recipe": { "sets": {}, "variants": [
                { "id": "no-thinking", "name": "x", "sets": { "enable_thinking": false } }] } }),
        );
        assert!(unused(cx));
        next(cx);
        assert_eq!(effort(cx), chosen, "the key does nothing either");

        picker(cx, &rig).update(cx, |p, cx| p.pick(PLAIN.into(), cx));
        open_again(cx, &rig);
        assert!(!unused(cx));
        assert_eq!(effort(cx), chosen, "kept");
        assert!(sent(&rig, "recipes/get").is_none());
    }

    /// A delegate without a route of its own runs with its profile's default model, and the
    /// effort is inactive when that one does not think.
    #[gpui_kit::test]
    fn the_effort_of_a_delegate_follows_its_default_model(cx: &mut TestAppContext) {
        for thinks in [true, false] {
            let rig = rig(cx, 0, Page::Session, |s| {
                let llama = json!({"provider_type": "llama_cpp"});
                let entry = recipe_entry("qwen38", "Qwen3.8", "ready", "yes", llama);
                with_recipes(vec![entry])(s);
                s.set_delegate_routes_for_test(
                    &crate::session::open::SessionKey::new("test-agent", "s"),
                    &json!({"session_id": "s", "profile_id": "dev", "revision": 2,
                        "durable": true, "editable": true, "reasoning_effort_supported": true,
                        "assignments": [{"agent_id": "coder", "name": "Coder", "description": "",
                            "model": null, "configured_default_model_id": PLAIN,
                            "reasoning_effort": null}],
                        "orphaned_overrides": []}),
                );
            });
            picker(cx, &rig).update(cx, |p, cx| p.close(cx));
            rig.app.update(cx, |app, cx| {
                app.delegates.open = true;
                app.delegates.picking = Some("coder".into());
                cx.notify();
            });
            cx.run_until_parked();
            let get = sent(&rig, "recipes/get").expect("the default model's recipe is read");
            let sets = json!({"enable_thinking": thinks});
            reply(cx, &rig, &get, json!({"recipe": {"sets": sets}}));
            click_id(cx, &rig, ("delegate-reasoning", 2usize).into());
            let set = sent(&rig, crate::store::delegates::SET);
            assert_eq!(set.is_some(), thinks);
        }
    }

    /// What was marked is forgotten when the picker closes.
    #[gpui_kit::test]
    fn a_marked_variant_is_not_kept(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(to_download()));
        choose_option(cx, &rig, PLAIN, VARIANT);
        open_again(cx, &rig);
        let ids = listed(cx, &rig);
        assert!(ids.iter().any(|id| id == PLAIN), "{ids:?}");
    }

    /// The row of a recipe whose variant is chosen stands for that variant, with and
    /// without a search that does not name one.
    #[gpui_kit::test]
    fn the_row_stands_for_the_chosen_variant(cx: &mut TestAppContext) {
        let rig = rig_with(cx, 0, Page::Session, with_recipes(with_variant()), |view| {
            view.model = Some(VARIANT.into())
        });
        let of_recipe = |cx: &mut TestAppContext| {
            let mut ids = listed(cx, &rig);
            ids.retain(|id| id.contains("recipe:qwen38"));
            ids
        };
        assert_eq!(of_recipe(cx), [VARIANT]);
        search(cx, &rig, "qwen3.8");
        assert_eq!(of_recipe(cx), [VARIANT]);
    }

    /// A variant picked before, but not chosen now, is a Recent row of the recipe as written.
    #[gpui_kit::test]
    fn a_recent_variant_does_not_stand_for_the_recipe(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |store| {
            with_recipes(with_variant())(store);
            store
                .prefs_mut()
                .recent_models
                .insert("test-agent".into(), vec![VARIANT.into()]);
        });
        let recent = picker(cx, &rig).read_with(cx, |p, cx| {
            let mut rows = p.pickable(cx);
            rows.retain(|r| r.recent && r.key.contains("recipe:"));
            rows.into_iter().map(|r| r.key).collect::<Vec<_>>()
        });
        assert_eq!(recent, [PLAIN]);
    }

    /// A button of a variant the provider does not support does nothing, and does not pick
    /// the row.
    #[gpui_kit::test]
    fn an_unsupported_variant_is_not_picked(cx: &mut TestAppContext) {
        let mut entries = with_variant();
        entries[1]["recipe"]["support"] = json!("unsupported");
        let rig = rig(cx, 0, Page::Start, with_recipes(entries));
        choose_option(cx, &rig, PLAIN, VARIANT);
        assert_eq!(launch_choice(cx, &rig), None);
    }

    #[gpui_kit::test]
    fn ready_recipe_that_does_not_fit_says_why(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "big",
                "Big",
                "ready",
                "no",
                json!({"fit_reason": "needs two 24 GB GPUs"}),
            )]),
        );
        assert_eq!(
            facts(cx, &rig, "llama_cpp/recipe:big").line,
            "On disk · does not fit: needs two 24 GB GPUs"
        );
    }

    #[gpui_kit::test]
    fn recipe_that_does_not_fit_found_by_search(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "big",
                "Big Model",
                "missing",
                "no",
                json!({"fit_reason": "needs two 24 GB GPUs"}),
            )]),
        );
        search(cx, &rig, "big model");
        assert!(listed(cx, &rig).iter().any(|id| id.contains("recipe:big")));
        assert_eq!(
            facts(cx, &rig, "llama_cpp/recipe:big").line,
            "Does not fit: needs two 24 GB GPUs"
        );
    }

    #[gpui_kit::test]
    fn search_by_model_file_lists_only_matching_recipes(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![
                recipe_entry(
                    "qwen4",
                    "Alpha",
                    "ready",
                    "yes",
                    json!({"model_file": "Qwen4-UD-IQ4_XS.gguf"}),
                ),
                recipe_entry(
                    "gemma4",
                    "Beta",
                    "ready",
                    "yes",
                    json!({"model_file": "Gemma4-Q8_0.gguf"}),
                ),
            ]),
        );
        search(cx, &rig, "UD-IQ4_XS");
        let ids = listed(cx, &rig);
        assert!(ids.iter().any(|id| id == QWEN));
        assert!(!ids.iter().any(|id| id == GEMMA), "{ids:?}");
    }

    #[gpui_kit::test]
    fn variant_found_by_search(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![
                recipe_entry("qwen38", "Qwen3.8 27B · 24 GB", "ready", "yes", json!({})),
                variant_entry(
                    "qwen38",
                    "Qwen3.8 27B · 24 GB",
                    "no-thinking",
                    "No thinking",
                    "ready",
                ),
            ]),
        );
        search(cx, &rig, "qwen3.8 no thinking");
        assert_eq!(listed(cx, &rig).first().map(String::as_str), Some(VARIANT));
        keys(cx, &rig, "enter");
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(VARIANT));
    }

    #[gpui_kit::test]
    fn file_without_a_recipe(cx: &mut TestAppContext) {
        let bare = cached_entry("bare.gguf", None);
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![
                recipe_entry("qwen4", "Qwen4", "ready", "yes", json!({})),
                bare.clone(),
                cached_entry("covered.gguf", Some(QWEN)),
            ]),
        );
        let untuned = |cx: &mut TestAppContext, id: &str| {
            picker(cx, &rig).read_with(cx, |p, cx| {
                let model = p
                    .store
                    .read(cx)
                    .models("test-agent")
                    .iter()
                    .find(|m| m.id == id)
                    .cloned()
                    .unwrap();
                p.untuned(&model, cx)
            })
        };
        let id = bare["id"].as_str().unwrap();
        assert!(listed(cx, &rig).iter().any(|listed| listed == id));
        assert!(untuned(cx, id), "the Untuned mark");
        assert!(!untuned(cx, "llama_cpp/hf:o/r:covered.gguf"));
    }

    #[gpui_kit::test]
    fn file_under_another_engine(cx: &mut TestAppContext) {
        let mut other = cached_entry("other.gguf", None);
        other["id"] = json!("mistralrs/hf:o/r:other.gguf");
        other["provider"] = json!("mistralrs");
        other["takes_recipes"] = json!(false);
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![other.clone()]));
        let id = other["id"].as_str().unwrap().to_string();
        assert!(listed(cx, &rig).contains(&id));
        let untuned = picker(cx, &rig).read_with(cx, |p, cx| {
            let model = p
                .store
                .read(cx)
                .models("test-agent")
                .iter()
                .find(|m| m.id == id)
                .cloned()
                .unwrap();
            p.untuned(&model, cx)
        });
        assert!(!untuned, "no mark under an engine recipes do not apply to");
    }

    #[gpui_kit::test]
    fn recipe_listed_under_two_providers(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![
                recipe_entry_on(
                    "llama_cpp",
                    "qwen4",
                    "Qwen4 35B · 24 GB",
                    "ready",
                    json!({}),
                ),
                recipe_entry_on("fubar", "qwen4", "Qwen4 35B · 24 GB", "ready", json!({})),
            ]),
        );
        let ids = listed(cx, &rig);
        assert_eq!(
            ids.iter().filter(|id| id.contains("recipe:qwen4")).count(),
            2,
            "{ids:?}"
        );
        assert_eq!(
            facts(cx, &rig, "llama_cpp/recipe:qwen4")
                .provider
                .as_deref(),
            Some("llama_cpp")
        );
        assert_eq!(
            facts(cx, &rig, "fubar/recipe:qwen4").provider.as_deref(),
            Some("fubar")
        );
        highlight(cx, &rig, "fubar/recipe:qwen4");
        keys(cx, &rig, "enter");
        assert_eq!(
            launch_choice(cx, &rig).as_deref(),
            Some("fubar/recipe:qwen4"),
            "the recipe on fubar is the chosen model"
        );
    }

    #[gpui_kit::test]
    fn recipe_listed_under_one_provider(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "qwen4",
                "Qwen4",
                "ready",
                "yes",
                json!({}),
            )]),
        );
        assert_eq!(facts(cx, &rig, QWEN).provider, None);
    }

    fn unsupported_rig(cx: &mut TestAppContext) -> Rig {
        rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![
                recipe_entry_on(
                    "fubar",
                    "aardvark",
                    "Aardvark",
                    "ready",
                    json!({"support": "unsupported",
                        "support_reason": "the provider does not accept `dspark_window`"}),
                ),
                recipe_entry("qwen4", "Qwen4 35B · 24 GB", "ready", "yes", json!({})),
                recipe_entry("gemma4", "Gemma 4 31B", "missing", "yes", json!({})),
            ]),
        )
    }

    #[gpui_kit::test]
    fn row_of_an_unsupported_recipe(cx: &mut TestAppContext) {
        let rig = unsupported_rig(cx);
        let mut recipes = listed(cx, &rig);
        recipes.retain(|id| id.contains("recipe:"));
        // Last of what is on the disk, whatever its title.
        assert_eq!(recipes, [QWEN, "fubar/recipe:aardvark", GEMMA]);
        let row = facts(cx, &rig, "fubar/recipe:aardvark");
        assert_eq!(row.state.as_deref(), Some("Not supported"));
        assert!(row.line.contains("dspark_window"), "{}", row.line);
        highlight(cx, &rig, "fubar/recipe:aardvark");
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert!(
            action.unwrap().contains("dspark_window"),
            "the action reads the reason"
        );
    }

    #[gpui_kit::test]
    fn enter_on_an_unsupported_recipe(cx: &mut TestAppContext) {
        let rig = unsupported_rig(cx);
        highlight(cx, &rig, "fubar/recipe:aardvark");
        keys(cx, &rig, "enter");
        assert!(launch_choice(cx, &rig).is_none(), "nothing is picked");
        assert!(sent(&rig, "recipes/download").is_none());
        assert!(is_open(cx, &rig), "the picker stays open");
    }

    #[gpui_kit::test]
    fn agent_without_recipe_support(cx: &mut TestAppContext) {
        let bare = cached_entry("bare.gguf", None);
        let rig = rig(cx, 0, Page::Start, add_models(vec![bare.clone()]));
        let id = bare["id"].as_str().unwrap().to_string();
        assert!(listed(cx, &rig).contains(&id), "listed as before");
        let untuned = picker(cx, &rig).read_with(cx, |p, cx| {
            let model = p
                .store
                .read(cx)
                .models("test-agent")
                .iter()
                .find(|m| m.id == id)
                .cloned()
                .unwrap();
            p.untuned(&model, cx)
        });
        assert!(!untuned, "no mark without recipe support");
        // A pasted URL is search text.
        search(cx, &rig, "https://example.com/qwen4.toml");
        assert!(!picker(cx, &rig).read_with(cx, |p, _| p.preview_shown()));
        assert!(sent(&rig, "recipes/preview").is_none());
    }
}

mod recipe_pins {
    use super::*;

    const ARTIFACT: &str = "oci://ghcr.io/querymt/llama-cpp@sha256:3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
    const BUILT: &str = "llama_cpp+club3090-3f2a9c1e77b0/recipe:dspark";

    fn pinned(trusted: bool, state: &str) -> impl FnOnce(&mut AgentsStore) {
        with_recipes(vec![recipe_entry_on(
            "llama_cpp+club3090-3f2a9c1e77b0",
            "dspark",
            "Dspark",
            state,
            json!({"provider_type": "llama_cpp+club3090",
                "pin": {"artifact": ARTIFACT, "signer": "querymt/club3090", "trusted": trusted}}),
        )])
    }

    fn trust_prompt(
        cx: &mut TestAppContext,
        rig: &Rig,
    ) -> Option<super::super::recipes::TrustPrompt> {
        picker(cx, rig).read_with(cx, |p, _| p.recipe_ui.trust.clone())
    }

    /// Enter on the highlighted pinned row, and the agent's answer to `trustProvider`.
    fn enter_and_answer(
        cx: &mut TestAppContext,
        rig: &Rig,
        answer: Result<serde_json::Value, serde_json::Value>,
    ) {
        highlight(cx, rig, BUILT);
        keys(cx, rig, "enter");
        let request = sent(rig, "recipes/trustProvider").expect("the agent is asked to trust");
        assert!(
            request.contains(ARTIFACT) && request.contains("\"confirm\":false"),
            "{request}"
        );
        assert!(
            sent(rig, "recipes/download").is_none(),
            "nothing is fetched yet"
        );
        match answer {
            Ok(v) => reply(cx, rig, &request, v),
            Err(data) => reply_error(cx, rig, &request, data),
        }
    }

    fn needs_confirmation() -> serde_json::Value {
        json!({"error": "provider_confirmation_required", "message": "confirm",
            "artifact": ARTIFACT, "digest": "sha256:3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa",
            "factory": "llama_cpp+club3090", "signature": "not_verified"})
    }

    #[gpui_kit::test]
    fn row_of_an_untrusted_pinned_recipe(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, pinned(false, "missing"));
        assert!(facts(cx, &rig, BUILT).pinned);
    }

    #[gpui_kit::test]
    fn a_trusted_pin_shows_no_badge(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, pinned(true, "missing"));
        assert!(!facts(cx, &rig, BUILT).pinned);
    }

    #[gpui_kit::test]
    fn pin_trusted_without_a_question(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, pinned(false, "missing"));
        enter_and_answer(
            cx,
            &rig,
            Ok(json!({"artifact": ARTIFACT, "trust": "digest"})),
        );
        assert!(trust_prompt(cx, &rig).is_none(), "no confirmation is shown");
        assert!(
            sent(&rig, "recipes/download").is_some(),
            "the download starts"
        );
    }

    /// Another option of the model in use is no way around the question.
    #[gpui_kit::test]
    fn an_option_of_an_untrusted_pinned_recipe(cx: &mut TestAppContext) {
        const OTHER: &str = "llama_cpp+club3090-3f2a9c1e77b0/recipe:dspark@fast";
        let rig = rig(cx, 0, Page::Start, |s| {
            pinned(false, "ready")(s);
            let models = &mut s.runtime_mut_for_test("test-agent").models_state.models;
            let entry = models.iter().find(|m| m.key() == BUILT).unwrap();
            let mut other = entry.raw.clone();
            other["id"] = json!(OTHER);
            other["recipe"]["variant"] = json!({"id": "fast", "name": "Fast"});
            crate::store::launch::add_models_for_test(s, json!([other]));
            s.prefs_mut()
                .launch_models
                .insert("test-agent".into(), BUILT.into());
        });
        choose_option(cx, &rig, BUILT, OTHER);
        assert!(sent(&rig, "recipes/trustProvider").is_some());
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(BUILT));
    }

    #[gpui_kit::test]
    fn pin_needs_confirmation(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, pinned(false, "missing"));
        enter_and_answer(cx, &rig, Err(needs_confirmation()));
        let prompt = trust_prompt(cx, &rig).expect("the question is shown");
        assert_eq!(prompt.artifact, ARTIFACT);
        assert!(
            prompt.digest.starts_with("sha256:3f2a"),
            "{}",
            prompt.digest
        );
        assert_eq!(prompt.signature_text(), "No signature verified");
        assert_eq!(prompt.signer.as_deref(), Some("querymt/club3090"));
        assert!(has_element(cx, &rig, "recipe-trust-confirm"));
        assert!(has_element(cx, &rig, "recipe-trust-cancel"));
        assert!(
            sent(&rig, "recipes/download").is_none(),
            "nothing is downloaded"
        );
        // Enter answers with the button the keyboard is on, "Cancel" until the user moves.
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(action.as_deref(), Some("Cancel"));
        keys(cx, &rig, "enter");
        assert!(trust_prompt(cx, &rig).is_none(), "the question is left");
        assert!(sent(&rig, "recipes/trustProvider").is_none());
        assert!(sent(&rig, "recipes/download").is_none());
    }

    /// The question is operable by keyboard: an arrow key moves to "Trust and continue",
    /// Enter activates it.
    #[gpui_kit::test]
    fn pin_confirmation_with_the_keyboard(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, pinned(false, "missing"));
        enter_and_answer(cx, &rig, Err(needs_confirmation()));
        keys(cx, &rig, "down");
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(action.as_deref(), Some("Trust and continue"));
        keys(cx, &rig, "enter");
        cx.run_until_parked();
        let request = sent(&rig, "recipes/trustProvider").expect("asked again");
        assert!(request.contains("\"confirm\":true"), "{request}");
        reply(
            cx,
            &rig,
            &request,
            json!({"artifact": ARTIFACT, "trust": "digest"}),
        );
        assert!(trust_prompt(cx, &rig).is_none());
        assert!(
            sent(&rig, "recipes/download").is_some(),
            "the download starts"
        );
    }

    /// The answer to a trust request the user walked away from does not act on the recipe.
    #[gpui_kit::test]
    fn late_trust_answer_after_the_picker_closed(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, pinned(false, "missing"));
        highlight(cx, &rig, BUILT);
        keys(cx, &rig, "enter");
        let request = sent(&rig, "recipes/trustProvider").expect("the agent is asked");
        picker(cx, &rig).update(cx, |p, cx| {
            assert!(p.close(cx));
        });
        reply(
            cx,
            &rig,
            &request,
            json!({"artifact": ARTIFACT, "trust": "host-signer"}),
        );
        assert!(
            sent(&rig, "recipes/download").is_none(),
            "nothing starts for the abandoned pick"
        );
        assert!(launch_choice(cx, &rig).is_none(), "nothing is picked");
    }

    #[gpui_kit::test]
    fn pin_confirmation_declined(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, pinned(false, "missing"));
        enter_and_answer(cx, &rig, Err(needs_confirmation()));
        picker(cx, &rig).update(cx, |p, cx| {
            assert!(p.close(cx), "Escape leaves the question first");
        });
        assert!(trust_prompt(cx, &rig).is_none());
        assert!(is_open(cx, &rig));
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(highlighted(cx, &rig), BUILT, "the list, on that recipe");
        assert!(
            sent(&rig, "recipes/trustProvider").is_none(),
            "nothing is trusted"
        );
        assert!(sent(&rig, "recipes/download").is_none());
        // "Cancel" does the same.
        enter_and_answer(cx, &rig, Err(needs_confirmation()));
        picker(cx, &rig).update(cx, |p, cx| {
            p.leave_trust(cx);
        });
        assert!(trust_prompt(cx, &rig).is_none());
    }

    #[gpui_kit::test]
    fn pin_confirmation_accepted(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, pinned(false, "missing"));
        enter_and_answer(cx, &rig, Err(needs_confirmation()));
        picker(cx, &rig).update(cx, |p, cx| p.confirm_trust(cx));
        cx.run_until_parked();
        let request = sent(&rig, "recipes/trustProvider").expect("asked again");
        assert!(request.contains("\"confirm\":true"), "{request}");
        reply(
            cx,
            &rig,
            &request,
            json!({"artifact": ARTIFACT, "trust": "confirmed"}),
        );
        assert!(trust_prompt(cx, &rig).is_none());
        assert!(
            sent(&rig, "recipes/download").is_some(),
            "the download starts"
        );
    }
}

mod recipe_downloads {
    use super::*;

    fn two() -> impl FnOnce(&mut AgentsStore) {
        with_recipes(vec![
            recipe_entry(
                "gemma4",
                "Gemma 4 31B · 24 GB",
                "missing",
                "yes",
                json!({"size_bytes": 15_408_000_000u64}),
            ),
            recipe_entry("qwen4", "Qwen4 35B · 24 GB", "ready", "yes", json!({})),
        ])
    }

    #[gpui_kit::test]
    fn pick_a_ready_recipe(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, QWEN);
        keys(cx, &rig, "enter");
        assert!(!is_open(cx, &rig));
        let chosen = rig.app.read_with(cx, |app, cx| {
            let s = app.store.read(cx);
            s.launch_model("test-agent", s.prefs().mode())
                .map(|m| m.id.clone())
        });
        assert_eq!(chosen.as_deref(), Some(QWEN));
    }

    #[gpui_kit::test]
    fn start_a_download(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/download").is_some());
        assert!(is_open(cx, &rig));
    }

    #[gpui_kit::test]
    fn enter_while_downloading(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        let _ = sent(&rig, "recipes/download");
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/download").is_none());
    }

    #[gpui_kit::test]
    fn cancel_with_the_keyboard(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        let _ = sent(&rig, "recipes/download");
        let direct = picker(cx, &rig).update(cx, |p, cx| p.highlighted_recipe(cx).map(|(k, _)| k));
        assert_eq!(direct.as_deref(), Some(GEMMA));
        secondary_key(cx, &rig, "backspace");
        assert!(sent(&rig, "recipes/cancelDownload").is_some());
        let state = rig.app.read_with(cx, |app, cx| {
            let s = app.store.read(cx);
            let info = s
                .models("test-agent")
                .iter()
                .find_map(StoreModel::recipe)
                .filter(|r| r.id == "gemma4")
                .unwrap();
            s.recipe_row_state("test-agent", &info)
        });
        assert_eq!(state, crate::store::recipes::RowState::Missing);
    }

    #[gpui_kit::test]
    fn download_completes_with_the_picker_open(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "completed", "bytes_done": 1}),
        );
        let chosen = rig.app.read_with(cx, |app, cx| {
            let s = app.store.read(cx);
            s.launch_model("test-agent", s.prefs().mode())
                .map(|m| m.id.clone())
        });
        assert_eq!(chosen.as_deref(), Some(GEMMA));
    }

    /// A download the old connection reported does not block a new one after a reconnect.
    #[gpui_kit::test]
    fn disconnect_forgets_the_running_download(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        let running = |cx: &mut TestAppContext| {
            rig.app.read_with(cx, |app, cx| {
                app.store.read(cx).recipe_downloading("test-agent")
            })
        };
        assert!(running(cx).is_some());
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| s.disconnect("test-agent", cx))
        });
        assert!(running(cx).is_none());
    }

    /// A download started for a delegate's route routes the delegate when it completes
    /// (DEV-8).
    #[gpui_kit::test]
    fn download_completes_for_a_delegate(cx: &mut TestAppContext) {
        let owner = crate::session::open::SessionKey::new("test-agent", "s");
        let routes_owner = owner.clone();
        let rig = rig(cx, 0, Page::Session, move |store| {
            two()(store);
            store.set_delegate_routes_for_test(
                &routes_owner,
                &json!({"session_id": "s", "profile_id": "dev", "revision": 2,
                    "durable": true, "editable": true, "reasoning_effort_supported": true,
                    "assignments": [{"agent_id": "coder", "name": "Coder", "description": "",
                        "model": {"model_id": O3}, "configured_default_model_id": null,
                        "reasoning_effort": null}],
                    "orphaned_overrides": []}),
            );
        });
        // The delegate dialog is choosing `coder`'s route.
        rig.app.update(cx, |app, cx| {
            app.delegates.open = true;
            app.delegates.picking = Some("coder".into());
            app.aim_model_picker(cx);
        });
        let target = picker(cx, &rig).read_with(cx, |p, _| match &p.target {
            Some(super::super::Target::Launch { delegate, .. }) => delegate.clone(),
            _ => None,
        });
        assert_eq!(target, Some((owner, "coder".to_string())));
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/download").is_some());
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "completed", "bytes_done": 1}),
        );
        let set = sent(&rig, crate::store::delegates::SET).expect("the delegate is routed");
        assert!(set.contains(GEMMA), "{set}");
        assert!(set.contains("coder"), "{set}");
    }

    #[gpui_kit::test]
    fn second_recipe_while_one_downloads(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![
                recipe_entry("gemma4", "Gemma 4 31B · 24 GB", "missing", "yes", json!({})),
                recipe_entry("qwen4", "Qwen4 35B · 24 GB", "missing", "yes", json!({})),
            ]),
        );
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        let _ = sent(&rig, "recipes/download");
        highlight(cx, &rig, QWEN);
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(
            action.as_deref(),
            Some("\"Gemma 4 31B · 24 GB\" is downloading")
        );
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/download").is_none());
    }

    #[gpui_kit::test]
    fn not_enough_disk_space(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        let request = sent(&rig, "recipes/download").unwrap();
        reply_error(
            cx,
            &rig,
            &request,
            json!({"error": "not_enough_disk_space", "needed_bytes": 15u64 << 30, "free_bytes": 4u64 << 30}),
        );
        let state = rig.app.read_with(cx, |app, cx| {
            let s = app.store.read(cx);
            let info = s
                .models("test-agent")
                .iter()
                .find_map(StoreModel::recipe)
                .filter(|r| r.id == "gemma4")
                .unwrap();
            s.recipe_row_state("test-agent", &info)
        });
        assert_eq!(
            state,
            crate::store::recipes::RowState::NoSpace {
                needed: 15 << 30,
                free: 4 << 30
            }
        );
        let row = facts(cx, &rig, GEMMA);
        assert_eq!(row.state.as_deref(), Some("No disk space"));
        assert_eq!(row.line, "Needs 15 GB free; 4 GB available");
    }

    #[gpui_kit::test]
    fn progress_is_shown_and_named(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        assert_eq!(facts(cx, &rig, GEMMA).progress.as_deref(), Some("0%"));
        assert!(is_open(cx, &rig), "the picker stays open");
        assert_eq!(highlighted(cx, &rig), GEMMA, "on the row");
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "downloading", "bytes_done": 6_700_000_000u64,
                "bytes_total": 15_408_000_000u64}),
        );
        assert_eq!(facts(cx, &rig, GEMMA).progress.as_deref(), Some("43%"));
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(action.as_deref(), Some("Downloading 43%"));
        let _ = all_sent(&rig);
        keys(cx, &rig, "enter");
        assert!(all_sent(&rig).is_empty(), "Enter changes nothing");
    }

    #[gpui_kit::test]
    fn the_action_names_what_enter_does(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        let action = |cx: &mut TestAppContext| {
            picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx))
        };
        highlight(cx, &rig, QWEN);
        assert_eq!(action(cx).as_deref(), Some("Use this model"));
        highlight(cx, &rig, GEMMA);
        assert_eq!(action(cx).as_deref(), Some("Download 14.4 GB"));
    }

    #[gpui_kit::test]
    fn cancel_with_the_button(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        let _ = all_sent(&rig);
        // The "Cancel" button's handler.
        picker(cx, &rig).update(cx, |p, cx| p.cancel_download("gemma4".into(), cx));
        cx.run_until_parked();
        assert!(sent(&rig, "recipes/cancelDownload").is_some());
        assert_eq!(
            row_state(cx, &rig, GEMMA),
            crate::store::recipes::RowState::Missing
        );
        // The agent's own report of the cancel, and a completion that raced it.
        notify(cx, &rig, json!({"id": "gemma4", "state": "cancelled"}));
        notify(cx, &rig, json!({"id": "gemma4", "state": "completed"}));
        assert_eq!(launch_choice(cx, &rig), None, "no model is chosen");
    }

    #[gpui_kit::test]
    fn download_completes_for_a_session(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Session, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        assert!(is_open(cx, &rig));
        let _ = all_sent(&rig);
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "completed", "bytes_done": 1}),
        );
        let set: Vec<serde_json::Value> = all_sent(&rig)
            .iter()
            .filter_map(|r| serde_json::from_str(r).ok())
            .filter(|r: &serde_json::Value| r["method"] == "session/set_config_option")
            .collect();
        assert_eq!(set.len(), 1, "{set:?}");
        assert_eq!(set[0]["params"]["configId"], "model");
        assert_eq!(set[0]["params"]["value"], GEMMA);
    }

    #[gpui_kit::test]
    fn picker_closed_during_the_download(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        picker(cx, &rig).update(cx, |p, cx| {
            assert!(p.close(cx));
        });
        assert!(!is_open(cx, &rig));
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "completed", "bytes_done": 1}),
        );
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(GEMMA));
    }

    #[gpui_kit::test]
    fn another_model_chosen_meanwhile(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Session, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        // The user picks another model for the session while it downloads.
        highlight(cx, &rig, O3);
        keys(cx, &rig, "enter");
        let picked = all_sent(&rig);
        assert!(
            picked
                .iter()
                .any(|r| r.contains("session/set_config_option") && r.contains(O3)),
            "{picked:?}"
        );
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "completed", "bytes_done": 1}),
        );
        let after = all_sent(&rig);
        assert!(
            !after
                .iter()
                .any(|r| r.contains("session/set_config_option") && r.contains(GEMMA)),
            "the session keeps the model the user picked: {after:?}"
        );
        // The row shows it is ready once the agent lists it so.
        set_state(cx, &rig, "gemma4", "ready");
        assert_eq!(
            row_state(cx, &rig, GEMMA),
            crate::store::recipes::RowState::Ready
        );
        assert_eq!(facts(cx, &rig, GEMMA).state, None);
    }

    #[gpui_kit::test]
    fn download_fails(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        let _ = all_sent(&rig);
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "failed", "error": "file no longer exists"}),
        );
        let row = facts(cx, &rig, GEMMA);
        assert_eq!(row.state.as_deref(), Some("Download failed"));
        assert_eq!(row.line, "file no longer exists");
        assert_eq!(launch_choice(cx, &rig), None);
        keys(cx, &rig, "enter");
        assert!(
            sent(&rig, "recipes/download").is_some(),
            "Enter starts it again"
        );
    }

    #[gpui_kit::test]
    fn completed_in_the_background(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        picker(cx, &rig).update(cx, |p, cx| {
            p.close(cx);
        });
        assert_eq!(notifications(cx, &rig), 0);
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "completed", "bytes_done": 1}),
        );
        assert_eq!(
            notifications(cx, &rig),
            1,
            "a notification says it is ready"
        );
    }

    #[gpui_kit::test]
    fn failed_in_the_background(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        picker(cx, &rig).update(cx, |p, cx| {
            p.close(cx);
        });
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "failed", "error": "disk full"}),
        );
        assert_eq!(notifications(cx, &rig), 1, "a notification names the cause");
    }

    /// With the picker open the row says it, and no notification is added.
    #[gpui_kit::test]
    fn no_notification_with_the_picker_open(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, two());
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        notify(
            cx,
            &rig,
            json!({"id": "gemma4", "state": "failed", "error": "disk full"}),
        );
        assert_eq!(notifications(cx, &rig), 0);
    }
}

mod recipe_preview {
    use super::*;

    const URL: &str = "https://example.com/qwen4.toml";

    fn preview_state(
        cx: &mut TestAppContext,
        rig: &Rig,
    ) -> Option<super::super::recipes::PreviewState> {
        picker(cx, rig).read_with(cx, |p, _| {
            p.recipe_ui.preview.as_ref().map(|p| p.state.clone())
        })
    }

    #[gpui_kit::test]
    fn paste_a_recipe_url(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        search(cx, &rig, URL);
        assert_eq!(
            preview_state(cx, &rig),
            Some(super::super::recipes::PreviewState::Reading)
        );
        assert!(
            sent(&rig, "recipes/preview").is_none(),
            "not before the rest"
        );
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        let request = sent(&rig, "recipes/preview").expect("the preview is requested");
        reply(
            cx,
            &rig,
            &request,
            json!({"digest": "d", "origin": "example.com", "fit": "yes", "state": "missing", "saved": false, "targets": [{"provider": "llama_cpp", "model_id": QWEN, "support": "supported"}], "recipe": {"id": "qwen4", "title": "Qwen4", "status": "production", "model": {"file": "q.gguf", "repo": "o/r"}}}),
        );
        let Some(super::super::recipes::PreviewState::Ready(data)) = preview_state(cx, &rig) else {
            panic!("expected a preview");
        };
        assert_eq!(data.origin, "example.com");
        assert_eq!(data.title, "Qwen4");
    }

    #[gpui_kit::test]
    fn an_older_answer_is_not_shown(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        search(cx, &rig, URL);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        let first = sent(&rig, "recipes/preview").unwrap();
        search(cx, &rig, "https://example.com/other.toml");
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        reply(
            cx,
            &rig,
            &first,
            json!({"digest": "old", "fit": "yes", "state": "missing", "recipe": {"id": "old", "title": "Old", "model": {}}}),
        );
        assert_eq!(
            preview_state(cx, &rig),
            Some(super::super::recipes::PreviewState::Reading)
        );
        let second = sent(&rig, "recipes/preview").expect("the newer query is requested next");
        reply(
            cx,
            &rig,
            &second,
            json!({"digest": "new", "fit": "yes", "state": "missing", "recipe": {"id": "new", "title": "New", "model": {}}}),
        );
        let Some(super::super::recipes::PreviewState::Ready(data)) = preview_state(cx, &rig) else {
            panic!("expected a preview");
        };
        assert_eq!(data.title, "New");
    }

    #[gpui_kit::test]
    fn url_is_search_text_without_recipe_support(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, |_| {});
        search(cx, &rig, URL);
        assert_eq!(preview_state(cx, &rig), None);
    }

    /// The agent's `preview` answer for a recipe `id`.
    fn answer(id: &str, state: &str, extra: serde_json::Value) -> serde_json::Value {
        let mut v = json!({
            "digest": "d", "origin": "example.com", "fit": "yes", "state": state,
            "saved": false, "saved_conflict": false,
            "targets": [{"provider": "llama_cpp", "model_id": format!("llama_cpp/recipe:{id}"), "support": "supported"}],
            "recipe": {"id": id, "title": id.to_uppercase(), "status": "production",
                "provider": {"factory": "llama_cpp"},
                "model": {"file": format!("{id}.gguf"), "repo": "o/r", "size_bytes": 15_408_000_000u64}},
        });
        v.as_object_mut()
            .unwrap()
            .extend(extra.as_object().cloned().unwrap_or_default());
        v
    }

    /// Type `text`, wait out the debounce and let the agent answer.
    fn read(
        cx: &mut TestAppContext,
        rig: &Rig,
        text: &str,
        result: Result<serde_json::Value, &str>,
    ) {
        search(cx, rig, text);
        cx.executor()
            .advance_clock(std::time::Duration::from_millis(350));
        cx.run_until_parked();
        let request = sent(rig, "recipes/preview").expect("the preview is requested");
        match result {
            Ok(v) => reply(cx, rig, &request, v),
            Err(message) => reply_error(
                cx,
                rig,
                &request,
                json!({"error": "invalid_recipe", "message": message}),
            ),
        }
    }

    fn ready_preview(
        cx: &mut TestAppContext,
        rig: &Rig,
    ) -> Box<super::super::recipes::PreviewData> {
        let Some(super::super::recipes::PreviewState::Ready(data)) = preview_state(cx, rig) else {
            panic!("expected a preview");
        };
        data
    }

    #[gpui_kit::test]
    fn paste_a_recipe_link(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(
            cx,
            &rig,
            "qmt://recipe/abc",
            Ok(answer("qwen4", "missing", json!({"origin": "link"}))),
        );
        let data = ready_preview(cx, &rig);
        let lines = super::super::recipes::preview_lines(&data);
        assert_eq!(lines[0], ("Source", "From a link".to_string()));
        assert!(lines.contains(&("Model file", "qwen4.gguf".to_string())));
        assert!(lines.contains(&("Repository", "o/r".to_string())));
        assert!(lines.contains(&("Download size", "14.4 GB".to_string())));
        assert!(lines.contains(&("Fit", "Fits this machine".to_string())));
        // Showing it saved and downloaded nothing.
        assert!(sent(&rig, "recipes/add").is_none());
        assert!(sent(&rig, "recipes/download").is_none());
    }

    #[gpui_kit::test]
    fn preview_shows_origin_status_and_caveats(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        let mut a = answer("qwen4", "missing", json!({}));
        a["recipe"]["status"] = json!("caveats");
        a["recipe"]["caveats"] = json!(["Slow on 8 GB cards"]);
        read(cx, &rig, URL, Ok(a));
        let lines = super::super::recipes::preview_lines(&ready_preview(cx, &rig));
        assert!(lines.contains(&("Source", "From example.com".to_string())));
        assert!(lines.contains(&("Status", "caveats".to_string())));
        assert!(lines.contains(&("Caveat", "Slow on 8 GB cards".to_string())));
    }

    #[gpui_kit::test]
    fn url_is_not_a_recipe(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(cx, &rig, URL, Err("The content is not a recipe."));
        assert_eq!(
            preview_state(cx, &rig),
            Some(super::super::recipes::PreviewState::Failed(
                "The content is not a recipe.".into()
            ))
        );
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/add").is_none(), "Enter does nothing");
        assert!(is_open(cx, &rig));
    }

    #[gpui_kit::test]
    fn recipe_sets_a_forbidden_option(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(
            cx,
            &rig,
            URL,
            Err("sets.config.system: a recipe cannot set `config.system`"),
        );
        let Some(super::super::recipes::PreviewState::Failed(cause)) = preview_state(cx, &rig)
        else {
            panic!("expected an error");
        };
        assert!(cause.contains("config.system"), "{cause}");
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/add").is_none(), "Enter does nothing");
    }

    #[gpui_kit::test]
    fn add_and_download(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(cx, &rig, URL, Ok(answer("qwen4", "missing", json!({}))));
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(action.as_deref(), Some("Add and download 14.4 GB"));
        keys(cx, &rig, "enter");
        let add = sent(&rig, "recipes/add").expect("the recipe is saved");
        assert!(
            add.contains("\"digest\":\"d\"") && add.contains(URL),
            "{add}"
        );
        assert!(add.contains("\"replace\":false"), "{add}");
        reply(cx, &rig, &add, json!({"id": "qwen4"}));
        assert!(
            sent(&rig, "recipes/download").is_some(),
            "its download starts"
        );
        picker(cx, &rig).read_with(cx, |p, cx| {
            assert_eq!(p.query.read(cx).value().as_ref(), "", "search is cleared");
            assert!(!p.preview_shown());
        });
        // A frame before the agent's list has the row does not move the highlight away
        // for good: it is on the recipe's row once the list has it.
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                add_models(vec![recipe_entry(
                    "qwen4",
                    "QWEN4",
                    "missing",
                    "yes",
                    json!({}),
                )])(s);
                cx.notify();
            })
        });
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(highlighted(cx, &rig), QWEN, "highlight on its row");
        assert!(is_open(cx, &rig));
    }

    /// The answer to an "Add" the user walked away from saves the recipe but does not act on
    /// it, whether the picker was closed or now chooses for something else.
    #[gpui_kit::test]
    fn late_add_answer_does_not_act(cx: &mut TestAppContext) {
        let left: [fn(
            &mut super::super::ModelPicker,
            &mut gpui_kit::Context<super::super::ModelPicker>,
        ); 2] = [
            |p, cx| {
                assert!(p.close(cx));
            },
            |p, _| {
                p.set_target(Some(super::super::Target::Launch {
                    agent: "test-agent".into(),
                    local: true,
                    mode: Some("another".into()),
                    delegate: None,
                }));
            },
        ];
        for leave in left {
            let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
            read(cx, &rig, URL, Ok(answer("qwen4", "missing", json!({}))));
            keys(cx, &rig, "enter");
            let add = sent(&rig, "recipes/add").expect("the recipe is saved");
            picker(cx, &rig).update(cx, leave);
            // Answered before a frame aims the picker at the page's target again.
            reply(cx, &rig, &add, json!({"id": "qwen4"}));
            let requests = all_sent(&rig);
            let asked = |method: &str| requests.iter().any(|r| r.contains(method));
            assert!(asked("querymt/models"), "the list is read");
            assert!(!asked("recipes/download"), "nothing starts");
            assert!(launch_choice(cx, &rig).is_none(), "nothing is picked");
            if is_open(cx, &rig) {
                assert!(!ready_preview(cx, &rig).adding, "Enter works again");
            }
        }
    }

    /// A recipe replaced by an "Add" the user walked away from is read again when needed.
    #[gpui_kit::test]
    fn late_replace_forgets_the_old_settings(cx: &mut TestAppContext) {
        let entry = recipe_entry("qwen4", "QWEN4", "ready", "yes", json!({}));
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![entry]));
        let store = rig.app.read_with(cx, |app, _| app.store.clone());
        let model = store.read_with(cx, |s, _| {
            let mut models = s.models("test-agent").iter();
            models.find(|m| m.key() == QWEN).unwrap().clone()
        });
        store.update(cx, |s, cx| s.load_recipe_settings("test-agent", &model, cx));
        cx.run_until_parked();
        let get = sent(&rig, "recipes/get").expect("the settings are read");
        reply(cx, &rig, &get, json!({"recipe": {"sets": {}}}));

        let conflict = json!({"saved_conflict": true});
        read(cx, &rig, URL, Ok(answer("qwen4", "ready", conflict)));
        keys(cx, &rig, "enter");
        let add = sent(&rig, "recipes/add").expect("the recipe is replaced");
        picker(cx, &rig).update(cx, |p, cx| p.close(cx));
        let wanted = |cx: &mut TestAppContext| {
            store.read_with(cx, |s, _| s.wants_recipe_settings("test-agent", &model))
        };
        assert!(!wanted(cx));
        reply(cx, &rig, &add, json!({"id": "qwen4"}));
        assert!(wanted(cx));
    }

    /// An "Add" that fails after the picker went on to choose for something else says so in the
    /// preview, which is still shown.
    #[gpui_kit::test]
    fn late_add_failure_is_shown(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(cx, &rig, URL, Ok(answer("qwen4", "missing", json!({}))));
        keys(cx, &rig, "enter");
        let add = sent(&rig, "recipes/add").expect("the recipe is sent");
        picker(cx, &rig).update(cx, |p, _| {
            p.set_target(Some(super::super::Target::Launch {
                agent: "test-agent".into(),
                local: true,
                mode: Some("another".into()),
                delegate: None,
            }));
        });
        reply_error(
            cx,
            &rig,
            &add,
            json!({"error": "recipe_changed", "message": "changed"}),
        );
        assert!(matches!(
            preview_state(cx, &rig),
            Some(super::super::recipes::PreviewState::Failed(_))
        ));
    }

    /// The highlight the user moves with the mouse before the new row is listed stays
    /// where the user put it.
    #[gpui_kit::test]
    fn mouse_highlight_wins_over_the_added_recipe(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(cx, &rig, URL, Ok(answer("qwen4", "missing", json!({}))));
        keys(cx, &rig, "enter");
        let add = sent(&rig, "recipes/add").expect("the recipe is saved");
        reply(cx, &rig, &add, json!({"id": "qwen4"}));
        let hovered = picker(cx, &rig).read_with(cx, |p, cx| p.pickable(cx)[1].key.clone());
        let at = super::row_centre(cx, &rig, 1);
        super::move_mouse(cx, &rig, at);
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                add_models(vec![recipe_entry(
                    "qwen4",
                    "QWEN4",
                    "missing",
                    "yes",
                    json!({}),
                )])(s);
                cx.notify();
            })
        });
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(highlighted(cx, &rig), hovered);
    }

    #[gpui_kit::test]
    fn add_and_use(cx: &mut TestAppContext) {
        // The list already has the row the agent reloads after the save.
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "qwen4",
                "QWEN4",
                "ready",
                "yes",
                json!({}),
            )]),
        );
        read(cx, &rig, URL, Ok(answer("qwen4", "ready", json!({}))));
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(action.as_deref(), Some("Add and use"));
        keys(cx, &rig, "enter");
        let add = sent(&rig, "recipes/add").expect("the recipe is saved");
        reply(cx, &rig, &add, json!({"id": "qwen4"}));
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(QWEN));
        assert!(!is_open(cx, &rig), "the picker closes");
        assert!(sent(&rig, "recipes/download").is_none());
    }

    #[gpui_kit::test]
    fn different_recipe_saved_under_the_id(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(
            cx,
            &rig,
            URL,
            Ok(answer("qwen4", "ready", json!({"saved_conflict": true}))),
        );
        let data = ready_preview(cx, &rig);
        assert!(data.conflict);
        assert_eq!(
            super::super::recipes::CONFLICT_NOTE,
            "A different recipe with this id is saved."
        );
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(action.as_deref(), Some("Replace and use"));
        keys(cx, &rig, "enter");
        let add = sent(&rig, "recipes/add").unwrap();
        assert!(add.contains("\"replace\":true"), "{add}");
    }

    #[gpui_kit::test]
    fn replace_and_download_names_the_size(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(
            cx,
            &rig,
            URL,
            Ok(answer("qwen4", "missing", json!({"saved_conflict": true}))),
        );
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(action.as_deref(), Some("Replace and download 14.4 GB"));
    }

    #[gpui_kit::test]
    fn preview_names_the_provider_type(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        let artifact = "oci://ghcr.io/querymt/llama-cpp@sha256:3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let mut a = answer(
            "dspark",
            "missing",
            json!({"targets": [{"provider": "llama_cpp+club3090-3f2a9c1e77b0",
                "model_id": "llama_cpp+club3090-3f2a9c1e77b0/recipe:dspark", "support": "supported",
                "pin": {"artifact": artifact, "trusted": false}}]}),
        );
        a["recipe"]["provider"] = json!({"factory": "llama_cpp+club3090",
            "pin": {"artifact": artifact, "kind": "native", "features": []}});
        read(cx, &rig, "qmt://recipe/abc", Ok(a));
        let lines = super::super::recipes::preview_lines(&ready_preview(cx, &rig));
        assert!(lines.contains(&("Provider type", "llama_cpp+club3090".to_string())));
        assert!(
            lines.contains(&("Pinned artifact", artifact.to_string())),
            "{lines:?}"
        );
    }

    fn two_targets() -> serde_json::Value {
        json!({"targets": [
            {"provider": "llama_cpp", "model_id": "llama_cpp/recipe:qwen4", "support": "supported"},
            {"provider": "fubar", "model_id": "fubar/recipe:qwen4", "support": "supported"},
        ]})
    }

    #[gpui_kit::test]
    fn preview_of_a_recipe_two_providers_run(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        read(cx, &rig, URL, Ok(answer("qwen4", "ready", two_targets())));
        let action = picker(cx, &rig).read_with(cx, |p, cx| p.recipe_action_text(cx));
        assert_eq!(action.as_deref(), Some("Add"));
        keys(cx, &rig, "enter");
        let add = sent(&rig, "recipes/add").expect("the recipe is saved");
        reply(cx, &rig, &add, json!({"id": "qwen4"}));
        assert!(
            sent(&rig, "recipes/download").is_none(),
            "nothing is downloaded"
        );
        assert!(launch_choice(cx, &rig).is_none(), "no model is chosen");
        picker(cx, &rig).read_with(cx, |p, cx| {
            assert_eq!(p.query.read(cx).value().as_ref(), "", "search is cleared");
            assert!(!p.preview_shown());
        });
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                add_models(vec![
                    recipe_entry_on("llama_cpp", "qwen4", "QWEN4", "ready", json!({})),
                    recipe_entry_on("fubar", "qwen4", "QWEN4", "ready", json!({})),
                ])(s);
                cx.notify();
            })
        });
        cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
            .unwrap();
        assert_eq!(highlighted(cx, &rig), "fubar/recipe:qwen4", "its first row");
        assert!(is_open(cx, &rig));
    }

    #[gpui_kit::test]
    fn preview_of_a_recipe_no_provider_runs(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, with_recipes(vec![]));
        let problem = "no provider of type `llama_cpp+club3090` is set up; add a provider whose plugin reports it";
        read(
            cx,
            &rig,
            URL,
            Ok(answer(
                "dspark",
                "missing",
                json!({"targets": [], "problem": problem}),
            )),
        );
        let data = ready_preview(cx, &rig);
        assert_eq!(data.problem.as_deref(), Some(problem));
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/add").is_none(), "nothing is saved");
        assert!(is_open(cx, &rig));
    }

    #[gpui_kit::test]
    fn recipe_already_saved(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "qwen4",
                "QWEN4",
                "ready",
                "yes",
                json!({}),
            )]),
        );
        read(
            cx,
            &rig,
            "qmt://recipe/abc",
            Ok(answer("qwen4", "ready", json!({"saved": true}))),
        );
        // The list is not replaced: the recipe's own row is shown, and Enter acts on it.
        assert!(!picker(cx, &rig).read_with(cx, |p, _| p.preview_shown()));
        assert_eq!(listed(cx, &rig), [QWEN]);
        keys(cx, &rig, "enter");
        assert!(
            sent(&rig, "recipes/add").is_none(),
            "nothing is saved again"
        );
        assert_eq!(launch_choice(cx, &rig).as_deref(), Some(QWEN));
    }
}

mod recipe_details {
    use super::*;

    #[gpui_kit::test]
    fn open_and_leave_details(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "qwen4",
                "Qwen4",
                "ready",
                "yes",
                json!({}),
            )]),
        );
        highlight(cx, &rig, QWEN);
        secondary_key(cx, &rig, "i");
        assert!(picker(cx, &rig).read_with(cx, |p, _| p.details_shown()));
        let request = sent(&rig, "recipes/get").expect("the recipe is read");
        reply(
            cx,
            &rig,
            &request,
            json!({"origin": "saved", "state": "ready", "fit": "yes", "link": "qmt://recipe/x", "toml": "id = \"qwen4\"", "recipe": {"id": "qwen4", "title": "Qwen4", "status": "production", "model": {"ref": "hf:o/r:q.gguf"}, "sets": {"n_ctx": 262144, "kv_cache_type_k": "q4_0"}, "variants": []}}),
        );
        picker(cx, &rig).update(cx, |p, cx| {
            assert!(p.close(cx), "Escape leaves the details first");
        });
        assert!(is_open(cx, &rig));
        assert_eq!(highlighted(cx, &rig), QWEN);
    }

    #[gpui_kit::test]
    fn copy_the_link(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry(
                "qwen4",
                "Qwen4",
                "ready",
                "yes",
                json!({}),
            )]),
        );
        highlight(cx, &rig, QWEN);
        secondary_key(cx, &rig, "i");
        let request = sent(&rig, "recipes/get").unwrap();
        reply(
            cx,
            &rig,
            &request,
            json!({"origin": "saved", "state": "ready", "fit": "yes", "link": "qmt://recipe/abc", "toml": "t", "recipe": {"id": "qwen4", "title": "Qwen4", "status": "production", "model": {}, "variants": []}}),
        );
        picker(cx, &rig).update(cx, |p, cx| p.copy_link(cx));
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some("qmt://recipe/abc")
        );
    }

    const DOCUMENT: &str = "id = \"qwen4\"";

    /// Open the details of the recipe row `key`; `get` is the agent's answer.
    fn open(cx: &mut TestAppContext, rig: &Rig, key: &str, get: serde_json::Value) {
        highlight(cx, rig, key);
        secondary_key(cx, rig, "i");
        let request = sent(rig, "recipes/get").expect("the recipe is read");
        reply(cx, rig, &request, get);
    }

    fn get(origin: &str, recipe: serde_json::Value) -> serde_json::Value {
        json!({"origin": origin, "state": "ready", "fit": "yes", "link": "qmt://recipe/abc",
            "toml": DOCUMENT, "recipe": recipe})
    }

    fn lines(cx: &mut TestAppContext, rig: &Rig) -> Vec<(&'static str, String)> {
        picker(cx, rig).read_with(cx, |p, _| {
            match &p.recipe_ui.details.as_ref().unwrap().state {
                super::super::details::DetailsState::Ready(v) => {
                    super::super::details::details_lines(v)
                }
                other => panic!("details not read: {other:?}"),
            }
        })
    }

    fn one_recipe() -> impl FnOnce(&mut AgentsStore) {
        with_recipes(vec![recipe_entry(
            "qwen4",
            "Qwen4",
            "ready",
            "yes",
            json!({}),
        )])
    }

    #[gpui_kit::test]
    fn details_list_the_options(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, one_recipe());
        open(
            cx,
            &rig,
            QWEN,
            get(
                "saved",
                json!({"id": "qwen4", "title": "Qwen4", "status": "production",
                    "model": {"ref": "hf:o/r:q.gguf"},
                    "sets": {"n_ctx": 262144, "kv_cache_type_k": "q4_0"}, "variants": []}),
            ),
        );
        let lines = lines(cx, &rig);
        assert!(
            lines.contains(&("Sets", "n_ctx = 262144".to_string())),
            "{lines:?}"
        );
        assert!(lines.contains(&("Sets", "kv_cache_type_k = \"q4_0\"".to_string())));
        assert!(lines.contains(&("Origin", "Saved on this machine".to_string())));
        assert!(lines.contains(&("Size", "Not stated · Ready".to_string())));
    }

    #[gpui_kit::test]
    fn details_of_a_pinned_recipe(cx: &mut TestAppContext) {
        let artifact = "oci://ghcr.io/querymt/llama-cpp@sha256:3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_recipes(vec![recipe_entry_on(
                "llama_cpp+club3090-3f2a9c1e77b0",
                "dspark",
                "Dspark",
                "ready",
                json!({"provider_type": "llama_cpp+club3090",
                    "pin": {"artifact": artifact, "trusted": true}}),
            )]),
        );
        let mut answer = get(
            "saved",
            json!({"id": "dspark", "title": "Dspark", "status": "production",
                "provider": {"factory": "llama_cpp+club3090",
                    "pin": {"artifact": artifact, "kind": "native", "features": [], "signer": "querymt/club3090"}},
                "model": {"ref": "hf:o/r:q.gguf"}, "variants": []}),
        );
        answer["targets"] = json!([{"provider": "llama_cpp+club3090-3f2a9c1e77b0",
            "model_id": "llama_cpp+club3090-3f2a9c1e77b0/recipe:dspark", "support": "supported",
            "pin": {"artifact": artifact, "trusted": true}}]);
        open(
            cx,
            &rig,
            "llama_cpp+club3090-3f2a9c1e77b0/recipe:dspark",
            answer,
        );
        let lines = picker(cx, &rig).read_with(cx, |p, cx| {
            let details = p.recipe_ui.details.as_ref().unwrap();
            let super::super::details::DetailsState::Ready(v) = &details.state else {
                panic!("details not read");
            };
            let (model, info) = p.recipe_of_key(&details.key, cx).unwrap();
            super::super::details::provider_lines(v, Some(&model.provider), info.pin.as_ref())
        });
        assert!(
            lines.contains(&("Provider type", "llama_cpp+club3090".to_string())),
            "{lines:?}"
        );
        assert!(lines.contains(&("Provider", "llama_cpp+club3090-3f2a9c1e77b0".to_string())));
        assert!(lines.contains(&("Pinned artifact", artifact.to_string())));
        assert!(lines.contains(&(
            "Digest",
            "sha256:3f2a9c1e77b0aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".to_string()
        )));
        assert!(lines.contains(&("Signer", "querymt/club3090".to_string())));
        assert!(lines.contains(&("Trust", "Trusted".to_string())));
    }

    /// An answer for details that were left does not change those opened since, also of the
    /// same recipe; a removal still reads the models again.
    #[gpui_kit::test]
    fn late_answers_leave_newer_details_alone(cx: &mut TestAppContext) {
        let document = || {
            get(
                "saved",
                json!({"id": "qwen4", "title": "Qwen4", "model": {}, "variants": []}),
            )
        };
        let rig = rig(cx, 0, Page::Start, one_recipe());
        let state = |cx: &mut TestAppContext| {
            picker(cx, &rig).read_with(cx, |p, _| {
                p.recipe_ui.details.as_ref().map(|d| d.state.clone())
            })
        };
        let reopen = |cx: &mut TestAppContext| {
            picker(cx, &rig).update(cx, |p, cx| {
                p.leave_details(cx);
                p.open_details(cx);
            });
            cx.run_until_parked();
            sent(&rig, "recipes/get").expect("the recipe is read")
        };
        let loading = Some(super::super::details::DetailsState::Loading);
        highlight(cx, &rig, QWEN);
        secondary_key(cx, &rig, "i");
        let first = sent(&rig, "recipes/get").expect("the recipe is read");
        let second = reopen(cx);
        reply(cx, &rig, &first, document());
        assert_eq!(state(cx), loading, "the answer is for the first opening");
        reply(cx, &rig, &second, document());
        assert_ne!(state(cx), loading);

        for ok in [false, true] {
            picker(cx, &rig).update(cx, |p, cx| p.confirm_remove(cx));
            cx.run_until_parked();
            let remove = sent(&rig, "recipes/remove").expect("the recipe is removed");
            let read = reopen(cx);
            if ok {
                reply(cx, &rig, &remove, json!({"removed": true}));
                assert!(sent(&rig, "querymt/models").is_some(), "the list is read");
            } else {
                reply_error(cx, &rig, &remove, json!({"error": "x", "message": "no"}));
            }
            assert_eq!(state(cx), loading, "removed: {ok}");
            reply(cx, &rig, &read, document());
        }
    }

    #[gpui_kit::test]
    fn copy_as_toml(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, one_recipe());
        open(
            cx,
            &rig,
            QWEN,
            get(
                "saved",
                json!({"id": "qwen4", "title": "Qwen4", "model": {}, "variants": []}),
            ),
        );
        picker(cx, &rig).update(cx, |p, cx| p.copy_toml(cx));
        assert_eq!(
            cx.read_from_clipboard().and_then(|c| c.text()).as_deref(),
            Some(DOCUMENT)
        );
        let copied =
            picker(cx, &rig).read_with(cx, |p, _| p.recipe_ui.details.as_ref().unwrap().copied);
        assert_eq!(copied, Some("toml"), "the button shows it was copied");
    }

    #[gpui_kit::test]
    fn remove_a_saved_recipe(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, one_recipe());
        open(
            cx,
            &rig,
            QWEN,
            get(
                "saved",
                json!({"id": "qwen4", "title": "Qwen4", "model": {}, "variants": []}),
            ),
        );
        assert!(has_element(cx, &rig, "recipe-remove"));
        // "Remove" asks in place.
        picker(cx, &rig).update(cx, |p, cx| p.ask_remove(cx));
        assert!(has_element(cx, &rig, "recipe-remove-confirm"));
        assert!(has_element(cx, &rig, "recipe-remove-cancel"));
        assert!(!has_element(cx, &rig, "recipe-remove"));
        assert!(
            sent(&rig, "recipes/remove").is_none(),
            "nothing is removed yet"
        );
        picker(cx, &rig).update(cx, |p, cx| p.confirm_remove(cx));
        cx.run_until_parked();
        let request = sent(&rig, "recipes/remove").expect("the recipe is removed");
        assert!(request.contains("qwen4"), "{request}");
        reply(cx, &rig, &request, json!({"removed": true}));
        assert!(
            !picker(cx, &rig).read_with(cx, |p, _| p.details_shown()),
            "the list is shown"
        );
        // The agent's list after the reload: the file is a cached file without a recipe.
        let file = cached_entry("qwen4.gguf", None);
        let file_id = file["id"].as_str().unwrap().to_string();
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| {
                s.runtime_mut_for_test("test-agent")
                    .models_state
                    .models
                    .clear();
                add_models(vec![file.clone()])(s);
                cx.notify();
            })
        });
        assert!(listed(cx, &rig).contains(&file_id));
        assert!(!listed(cx, &rig).iter().any(|id| id == QWEN));
        let untuned = picker(cx, &rig).read_with(cx, |p, cx| {
            let m = p
                .store
                .read(cx)
                .models("test-agent")
                .iter()
                .find(|m| m.id == file_id)
                .cloned()
                .unwrap();
            p.untuned(&m, cx)
        });
        assert!(untuned, "marked Untuned");
    }

    #[gpui_kit::test]
    fn cancel_the_removal(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, one_recipe());
        open(
            cx,
            &rig,
            QWEN,
            get(
                "saved",
                json!({"id": "qwen4", "title": "Qwen4", "model": {}, "variants": []}),
            ),
        );
        picker(cx, &rig).update(cx, |p, cx| p.ask_remove(cx));
        picker(cx, &rig).update(cx, |p, cx| p.cancel_remove(cx));
        assert!(has_element(cx, &rig, "recipe-remove"));
        assert!(sent(&rig, "recipes/remove").is_none());
    }

    #[gpui_kit::test]
    fn catalog_recipe(cx: &mut TestAppContext) {
        let rig = rig(cx, 0, Page::Start, one_recipe());
        open(
            cx,
            &rig,
            QWEN,
            get(
                "catalog:querymt",
                json!({"id": "qwen4", "title": "Qwen4", "model": {}, "variants": []}),
            ),
        );
        assert!(has_element(cx, &rig, "recipe-copy-link"));
        assert!(
            !has_element(cx, &rig, "recipe-remove"),
            "no Remove for a catalog recipe"
        );
        let lines = lines(cx, &rig);
        assert!(
            lines.contains(&("Origin", "Catalog querymt".to_string())),
            "{lines:?}"
        );
    }
}

// ---- a peer's recipes (add-peer-side-recipes, group 4) ---------------------------------

mod peer_recipes {
    use super::*;

    const PEER: &str = "12D3KooWWorkstation";

    /// The entry a peer's catalog gives for its recipe `id`: the peer's own state and fit, no
    /// file, repository or size (`origin = "peer"`).
    fn peer_entry(id: &str, title: &str, state: &str, fit: &str) -> serde_json::Value {
        json!({
            "id": format!("llama_cpp/recipe:{id}"), "label": title, "provider": "llama_cpp",
            "model": format!("recipe:{id}"), "source": "recipe", "origin": "peer",
            "node_id": PEER, "node_label": "workstation",
            "recipe": {
                "id": id, "title": title, "status": "production", "origin": "peer",
                "fit": fit, "fit_reason": (fit == "no").then_some("needs 48 GB, the node has 16"),
                "state": state, "caveat_count": 0, "model_file": "", "model_repo": "",
                "provider_type": "llama_cpp", "support": "supported",
            },
        })
    }

    /// The agent lists `local` as its own models and `peer` as a node's.
    fn with_peer(
        local: Vec<serde_json::Value>,
        peer: Vec<serde_json::Value>,
    ) -> impl FnOnce(&mut AgentsStore) {
        move |store| {
            with_recipes(local)(store);
            let rt = store.runtime_mut_for_test("test-agent");
            rt.models_state
                .models
                .extend(peer.into_iter().map(|raw| StoreModel {
                    id: raw["id"].as_str().unwrap().to_string(),
                    label: raw["label"].as_str().unwrap().to_string(),
                    provider: raw["provider"].as_str().unwrap().to_string(),
                    model: raw["model"].as_str().unwrap().to_string(),
                    node_id: raw["node_id"].as_str().map(str::to_string),
                    node: None,
                    context: None,
                    modalities: Vec::new(),
                    raw,
                }));
        }
    }

    fn peer_key() -> String {
        crate::store::types::model::model_key(QWEN, Some(PEER))
    }

    fn listed_keys(cx: &mut TestAppContext, rig: &Rig) -> Vec<String> {
        picker(cx, rig).read_with(cx, |picker, cx| {
            picker
                .groups(cx)
                .into_iter()
                .flat_map(|g| g.shown.into_iter().map(|m| m.key()))
                .collect()
        })
    }

    /// Show the recipes that are not on the peer's disk.
    fn show_absent(cx: &mut TestAppContext, rig: &Rig) {
        let source = super::super::Source::Node(PEER.into());
        picker(cx, rig).update(cx, |picker, cx| picker.toggle_apart(source, cx));
    }

    /// What the row of the peer's recipe says, and its action line.
    fn peer_row(cx: &mut TestAppContext, rig: &Rig) -> (super::super::recipes::RowFacts, String) {
        let key = peer_key();
        rig.app.read_with(cx, |app, cx| {
            let store = app.store.read(cx);
            let model =
                crate::store::types::model::find_model_exact(store.models("test-agent"), &key)
                    .expect("the peer's row");
            let info = model.recipe().expect("a recipe row");
            let state = store.recipe_row_state("test-agent", &info);
            let node = store.model_node_name("test-agent", model);
            let facts = super::super::recipes::row_facts(&info, &state, None, node.as_deref());
            let action = app
                .model_picker
                .read(cx)
                .recipe_action(&info, node.as_deref(), cx);
            (facts, action)
        })
    }

    #[gpui_kit::test]
    fn a_ready_peer_recipe_names_the_node_and_can_be_picked(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_peer(vec![], vec![peer_entry("qwen4", "Qwen4", "ready", "yes")]),
        );
        let (facts, action) = peer_row(cx, &rig);
        assert_eq!(facts.line, "On workstation");
        assert_eq!(facts.state, None, "a ready recipe has no state to say");
        assert_eq!(facts.title, "Qwen4");
        assert_eq!(action, "Use this model");
        highlight(cx, &rig, &peer_key());
        keys(cx, &rig, "enter");
        assert_eq!(launch_choice(cx, &rig), Some(peer_key()));
        assert!(!is_open(cx, &rig));
    }

    #[gpui_kit::test]
    fn the_same_id_here_and_on_a_peer_is_two_rows_and_each_picks_its_own(cx: &mut TestAppContext) {
        let setup = || {
            with_peer(
                vec![recipe_entry("qwen4", "Qwen4", "ready", "yes", json!({}))],
                vec![peer_entry("qwen4", "Qwen4", "ready", "yes")],
            )
        };
        let rig = rig(cx, 0, Page::Start, setup());
        let keys_listed = listed_keys(cx, &rig);
        assert!(keys_listed.contains(&QWEN.to_string()), "{keys_listed:?}");
        assert!(keys_listed.contains(&peer_key()), "{keys_listed:?}");
        // The peer's row does not call the local one another provider of the recipe.
        let count = rig.app.read_with(cx, |app, cx| {
            app.store
                .read(cx)
                .recipe_provider_count("test-agent", "qwen4", None)
        });
        assert_eq!(count, 1);
        highlight(cx, &rig, &peer_key());
        keys(cx, &rig, "enter");
        assert_eq!(
            launch_choice(cx, &rig),
            Some(peer_key()),
            "the peer's, not ours"
        );

        let rig = self::rig(cx, 0, Page::Start, setup());
        highlight(cx, &rig, QWEN);
        keys(cx, &rig, "enter");
        assert_eq!(
            launch_choice(cx, &rig).as_deref(),
            Some(QWEN),
            "ours, not the peer's"
        );
    }

    fn on_peer(id: &str) -> String {
        crate::store::types::model::model_key(id, Some(PEER))
    }

    /// The peer's entry of the variant `fast` of its recipe `id`.
    fn peer_variant(id: &str, title: &str, state: &str) -> serde_json::Value {
        let mut entry = peer_entry(id, title, state, "yes");
        entry["id"] = json!(format!("llama_cpp/recipe:{id}@fast"));
        entry["model"] = json!(format!("recipe:{id}@fast"));
        entry["recipe"]["variant"] = json!({"id": "fast", "name": "Fast"});
        entry
    }

    /// A peer's recipe and its variants are one row, as ours are: its buttons pick a variant,
    /// and do nothing when it is not ready there.
    #[gpui_kit::test]
    fn a_variant_of_a_peer_recipe_is_picked_on_its_row(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_peer(
                vec![
                    recipe_entry("qwen4", "Qwen4", "ready", "yes", json!({})),
                    variant_entry("qwen4", "Qwen4", "fast", "Fast", "ready"),
                ],
                vec![
                    peer_entry("qwen4", "Qwen4", "ready", "yes"),
                    peer_variant("qwen4", "Qwen4", "ready"),
                    peer_entry("big", "Big", "missing", "yes"),
                    peer_variant("big", "Big", "missing"),
                ],
            ),
        );
        let big = on_peer("llama_cpp/recipe:big");
        show_absent(cx, &rig);
        let mut recipes = listed_keys(cx, &rig);
        recipes.retain(|key| key.contains("recipe:"));
        assert_eq!(recipes, [QWEN.to_string(), peer_key(), big.clone()]);
        // What is not on its machine's disk cannot be used, so there is nothing to choose.
        highlight(cx, &rig, &big);
        keys(cx, &rig, "right");
        assert!(!menu_open(cx, &rig));
        let fast = on_peer("llama_cpp/recipe:qwen4@fast");
        choose_option(cx, &rig, &peer_key(), &fast);
        assert_eq!(launch_choice(cx, &rig), Some(fast));
    }

    /// The details of our recipe have only our rows: a variant that only the peer's recipe of
    /// the same id has is not one of them.
    #[gpui_kit::test]
    fn the_options_of_our_recipe_leave_out_the_peers(cx: &mut TestAppContext) {
        let mut variant = peer_entry("qwen4", "Qwen4 (Fast)", "ready", "yes");
        variant["id"] = json!("llama_cpp/recipe:qwen4@fast");
        variant["model"] = json!("recipe:qwen4@fast");
        variant["recipe"]["variant"] = json!({"id": "fast", "name": "Fast"});
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_peer(
                vec![recipe_entry("qwen4", "Qwen4", "ready", "yes", json!({}))],
                vec![peer_entry("qwen4", "Qwen4", "ready", "yes"), variant],
            ),
        );
        highlight(cx, &rig, QWEN);
        keys(cx, &rig, "right");
        assert!(!menu_open(cx, &rig), "ours has no variant");
    }

    #[gpui_kit::test]
    fn a_peer_recipe_that_is_not_ready_says_where_and_does_nothing(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_peer(
                // The same id is downloading here: it says nothing about the peer's.
                vec![recipe_entry(
                    "qwen4",
                    "Qwen4",
                    "downloading",
                    "yes",
                    json!({}),
                )],
                vec![peer_entry("qwen4", "Qwen4", "missing", "yes")],
            ),
        );
        let (facts, action) = peer_row(cx, &rig);
        assert_eq!(
            facts.state.as_deref(),
            Some("Not downloaded on workstation")
        );
        assert_eq!(action, "Not downloaded on workstation");
        assert_eq!(facts.progress, None, "no download of ours is shown on it");
        let _ = all_sent(&rig);
        show_absent(cx, &rig);
        // Enter, a click's path (`pick`) and the cancel and details keys change nothing.
        highlight(cx, &rig, &peer_key());
        picker(cx, &rig).update(cx, |p, _| p.is_dialog.set(true));
        keys(cx, &rig, "enter");
        picker(cx, &rig).update(cx, |p, cx| p.pick(peer_key(), cx));
        secondary_key(cx, &rig, "backspace");
        secondary_key(cx, &rig, "i");
        assert_eq!(launch_choice(cx, &rig), None, "not selectable");
        assert!(is_open(cx, &rig), "the picker stays open");
        assert!(
            !picker(cx, &rig).read_with(cx, |p, _| p.details_shown()),
            "no details"
        );
        let requests = all_sent(&rig);
        assert!(
            requests.iter().all(|r| {
                ![
                    "recipes/download",
                    "recipes/cancelDownload",
                    "trustProvider",
                    "recipes/get",
                ]
                .iter()
                .any(|m| r.contains(m))
            }),
            "nothing is asked of the agent: {requests:?}"
        );
    }

    #[gpui_kit::test]
    fn a_peer_recipe_that_does_not_fit_says_so_with_the_peers_reason(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_peer(vec![], vec![peer_entry("qwen4", "Qwen4", "missing", "no")]),
        );
        assert_eq!(
            headings(cx, &rig).last().unwrap(),
            "1 recipe not on the disk of workstation"
        );
        show_absent(cx, &rig);
        assert!(listed_keys(cx, &rig).contains(&peer_key()));
        let (facts, _) = peer_row(cx, &rig);
        assert_eq!(facts.line, "Does not fit: needs 48 GB, the node has 16");
        assert_eq!(
            facts.state.as_deref(),
            Some("Not downloaded on workstation")
        );
    }

    #[gpui_kit::test]
    fn an_unsupported_peer_recipe_is_not_picked(cx: &mut TestAppContext) {
        let mut entry = peer_entry("qwen4", "Qwen4", "ready", "yes");
        entry["recipe"]["support"] = json!("unsupported");
        entry["recipe"]["support_reason"] = json!("the provider does not accept `dspark_window`");
        let rig = rig(cx, 0, Page::Start, with_peer(vec![], vec![entry]));
        highlight(cx, &rig, &peer_key());
        keys(cx, &rig, "enter");
        assert_eq!(launch_choice(cx, &rig), None);
    }

    /// 4.3: the rows in the light and the dark theme at the window's minimum size (900 x 560).
    #[gpui_kit::test]
    fn peer_rows_render_in_both_themes_at_the_minimum_window_size(cx: &mut TestAppContext) {
        let rig = rig(
            cx,
            0,
            Page::Start,
            with_peer(
                vec![],
                vec![
                    peer_entry("qwen4", "Qwen4", "ready", "yes"),
                    peer_entry("gemma4", "Gemma4", "missing", "no"),
                ],
            ),
        );
        // Without its machine's heading a row names the machine.
        search(cx, &rig, "llama_cpp recipe");
        for dark in [true, false] {
            cx.update(|cx| {
                crate::theme::apply(crate::theme::Appearance::builtin(dark), cx);
            });
            cx.update_window(rig.handle, |_, window, cx| {
                window.resize(gpui::size(gpui::px(900.), gpui::px(560.)));
                window.render_frame(cx);
            })
            .unwrap();
            assert!(is_open(cx, &rig));
            let selector: &'static str =
                Box::leak(format!("model-node:{}", peer_key()).into_boxed_str());
            let drawn = VisualTestContext::from_window(rig.handle, cx)
                .debug_bounds(selector)
                .is_some_and(|b| b.size.width > gpui::px(0.));
            assert!(drawn, "the ready recipe names its node (dark: {dark})");
            // The row over the others says where they are missing.
            assert_eq!(
                headings(cx, &rig),
                ["Ready to use", "1 recipe not on the disk of workstation"]
            );
        }
    }
}

/// The main window's dialog: the column of sources beside the list.
mod column {
    use super::*;
    use crate::store::model_sources::Source;

    fn dialog(cx: &mut TestAppContext, bulk: usize, setup: impl FnOnce(&mut AgentsStore)) -> Rig {
        let rig = rig(cx, bulk, Page::Start, setup);
        picker(cx, &rig).update(cx, |p, cx| {
            p.one_list_for_test = false;
            cx.notify();
        });
        cx.run_until_parked();
        rig
    }

    /// The column: each line's name and count, and the name of the one shown.
    fn lines(cx: &mut TestAppContext, rig: &Rig) -> (Vec<(String, usize)>, String) {
        picker(cx, rig).read_with(cx, |p, cx| {
            let lines = p.source_lines(cx);
            let shown = p.shown_source(&lines, cx);
            let on = lines.iter().find(|l| l.source == shown).unwrap();
            let on = on.name.clone();
            (lines.into_iter().map(|l| (l.name, l.count)).collect(), on)
        })
    }

    fn click(cx: &mut TestAppContext, rig: &Rig, source: Option<Source>) {
        let id = crate::ui::kit::keyed("model-source", format!("{source:?}"));
        cx.update_window(rig.handle, |_, window, cx| {
            window.render_frame(cx);
            window.click(id, cx);
        })
        .unwrap();
        cx.run_until_parked();
    }

    fn provider(name: &str) -> Option<Source> {
        Some(Source::Provider(name.into()))
    }

    #[gpui_kit::test]
    fn one_source_is_shown_with_the_current_model_in_it(cx: &mut TestAppContext) {
        let rig = dialog(cx, 0, |s| {
            s.prefs_mut()
                .launch_models
                .insert("test-agent".into(), MINI.into());
            recent(s, &[SONNET, MINI, GPT5, O3, "google/gemini-2.5-pro"]);
        });
        let (names, shown) = lines(cx, &rig);
        let names: Vec<(&str, usize)> = names.iter().map(|(n, c)| (n.as_str(), *c)).collect();
        assert_eq!(
            names,
            [
                ("Recent", 5),
                ("anthropic", 2),
                ("openai", 3),
                ("google", 1)
            ]
        );
        assert_eq!(shown, "Recent");
        assert_eq!(listed(cx, &rig)[0], MINI, "the current model leads");

        // Its own source has it too, and the highlight starts on it.
        click(cx, &rig, provider("openai"));
        assert_eq!(listed(cx, &rig), [GPT5, MINI, O3]);
        assert_eq!(highlighted(cx, &rig), MINI);

        // Tab and Shift+Tab go through the column, around its ends.
        keys(cx, &rig, "tab");
        assert_eq!(lines(cx, &rig).1, "google");
        keys(cx, &rig, "tab");
        assert_eq!(lines(cx, &rig).1, "Recent");
        keys(cx, &rig, "shift-tab shift-tab");
        assert_eq!(lines(cx, &rig).1, "openai");
        // Typing still goes to the search.
        keys(cx, &rig, "o 3");
        assert_eq!(listed(cx, &rig)[0], O3);
    }

    /// While searching the column filters: it counts the matches, a source narrows them, and
    /// clearing the search shows the source chosen before.
    #[gpui_kit::test]
    fn searching_makes_the_column_a_filter(cx: &mut TestAppContext) {
        let rig = dialog(cx, 0, |_| {});
        click(cx, &rig, provider("google"));
        keys(cx, &rig, "g p t");
        let (names, shown) = lines(cx, &rig);
        assert_eq!(names[0], ("All matches".to_string(), 2));
        assert_eq!(names[2], ("openai".to_string(), 2));
        assert_eq!(names[3], ("google".to_string(), 0));
        assert_eq!(shown, "All matches", "whichever source was shown");
        // A source without a match cannot be chosen, by click or Tab.
        click(cx, &rig, provider("google"));
        assert_eq!(lines(cx, &rig).1, "All matches");
        keys(cx, &rig, "tab");
        assert_eq!(lines(cx, &rig).1, "openai");
        assert_eq!(listed(cx, &rig), [GPT5, MINI]);
        // Once more shows all matches again.
        click(cx, &rig, provider("openai"));
        assert_eq!(lines(cx, &rig).1, "All matches");
        search(cx, &rig, "");
        assert_eq!(lines(cx, &rig).1, "google");
    }

    /// A few recent models are followed by others that can be used now, one source after the
    /// other; what must be downloaded is not among them.
    #[gpui_kit::test]
    fn a_few_recent_models_are_filled_up(cx: &mut TestAppContext) {
        let rig = dialog(
            cx,
            0,
            with_recipes(vec![
                recipe_entry("qwen4", "Qwen4", "ready", "yes", json!({})),
                recipe_entry("gemma4", "Gemma 4", "missing", "yes", json!({})),
            ]),
        );
        assert_eq!(headings(cx, &rig), ["Recent", "Also ready to use"]);
        assert_eq!(
            listed(cx, &rig),
            [
                SONNET,
                "anthropic/claude-haiku-4-5",
                GPT5,
                "google/gemini-2.5-pro",
                QWEN,
                MINI,
                O3
            ]
        );
    }

    /// A recipe its provider does not support is no filler: choosing it does nothing. It stays
    /// in its source.
    #[gpui_kit::test]
    fn an_unsupported_recipe_is_not_ready_to_use(cx: &mut TestAppContext) {
        let unsupported = json!({"support": "unsupported"});
        let entry = recipe_entry("qwen4", "Qwen4", "ready", "yes", unsupported);
        let rig = dialog(cx, 0, with_recipes(vec![entry]));
        assert_eq!(headings(cx, &rig), ["Recent", "Also ready to use"]);
        assert!(!listed(cx, &rig).iter().any(|id| id == QWEN));
        click(cx, &rig, Some(Source::Here));
        assert_eq!(listed(cx, &rig), [QWEN]);
    }

    /// A long source is cut, but never the current model.
    #[gpui_kit::test]
    fn the_current_model_is_never_cut(cx: &mut TestAppContext) {
        const LAST: &str = "bulk/m249";
        let rig = dialog(cx, 250, |s| {
            s.prefs_mut()
                .launch_models
                .insert("test-agent".into(), LAST.into());
        });
        click(cx, &rig, provider("bulk"));
        let rows = listed(cx, &rig);
        assert_eq!(rows.len(), super::super::SOURCE_ROW_LIMIT);
        assert!(rows.iter().any(|id| id == LAST));
        assert_eq!(highlighted(cx, &rig), LAST);
        assert!(row_in_view(cx, &rig));
    }

    #[gpui_kit::test]
    fn a_provider_that_could_not_be_listed_keeps_its_line(cx: &mut TestAppContext) {
        let rig = dialog(cx, 0, |s| {
            s.runtime_mut_for_test("test-agent")
                .models_state
                .model_errors
                .insert("mistral".into(), "401 Unauthorized".into());
        });
        assert!(lines(cx, &rig).0.contains(&("mistral".to_string(), 0)));
        click(cx, &rig, provider("mistral"));
        assert!(listed(cx, &rig).is_empty());
    }

    /// A recipe that was just added is shown where it is.
    #[gpui_kit::test]
    fn an_added_recipe_shows_its_source(cx: &mut TestAppContext) {
        let rig = dialog(
            cx,
            0,
            with_recipes(vec![recipe_entry("big", "Big", "missing", "no", json!({}))]),
        );
        picker(cx, &rig).update(cx, |p, cx| {
            *p.recipe_ui.wanted.get_mut() = Some("llama_cpp/recipe:big".into());
            cx.notify();
        });
        cx.run_until_parked();
        assert_eq!(lines(cx, &rig).1, "Download");
        assert_eq!(highlighted(cx, &rig), "llama_cpp/recipe:big");
    }
    /// A highlighted recipe whose download ends is shown in its new place, so that Enter does
    /// not start the download of the one after it.
    #[gpui_kit::test]
    fn a_finished_download_is_followed_to_its_source(cx: &mut TestAppContext) {
        let recipes = |state| {
            vec![
                recipe_entry("gemma4", "Gemma 4", state, "yes", json!({})),
                recipe_entry("qwen4", "Qwen4", "missing", "yes", json!({})),
            ]
        };
        let rig = dialog(cx, 0, with_recipes(recipes("missing")));
        click(cx, &rig, Some(Source::Download));
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/download").is_some());
        notify(cx, &rig, json!({"id": "gemma4", "state": "completed"}));
        set_state(cx, &rig, "gemma4", "ready");
        assert_eq!(lines(cx, &rig).1, "This machine");
        assert_eq!(highlighted(cx, &rig), GEMMA);
    }

    /// So is one in a search narrowed to "Download"; the search stays.
    #[gpui_kit::test]
    fn a_finished_download_is_followed_in_a_narrowed_search(cx: &mut TestAppContext) {
        let rig = dialog(
            cx,
            0,
            with_recipes(vec![
                recipe_entry("gemma4", "Gemma 4", "missing", "yes", json!({})),
                recipe_entry("gemma5", "Gemma 5", "missing", "yes", json!({})),
            ]),
        );
        search(cx, &rig, "gemma");
        click(cx, &rig, Some(Source::Download));
        highlight(cx, &rig, GEMMA);
        keys(cx, &rig, "enter");
        assert!(sent(&rig, "recipes/download").is_some());
        notify(cx, &rig, json!({"id": "gemma4", "state": "completed"}));
        set_state(cx, &rig, "gemma4", "ready");
        assert_eq!(highlighted(cx, &rig), GEMMA);
        assert_eq!(lines(cx, &rig).1, "This machine");
        let query = picker(cx, &rig).read_with(cx, |p, cx| p.query.read(cx).value());
        assert_eq!(query.as_ref(), "gemma");
    }

    /// The list no longer has the row of the open menu: its keys are the list's again.
    #[gpui_kit::test]
    fn an_open_menu_goes_with_its_row(cx: &mut TestAppContext) {
        let recipes = || {
            vec![
                recipe_entry("qwen38", "Qwen3.8", "missing", "yes", json!({})),
                variant_entry("qwen38", "Qwen3.8", "no-thinking", "No thinking", "missing"),
                recipe_entry("qwen4", "Qwen4", "missing", "yes", json!({})),
            ]
        };
        let rig = dialog(cx, 0, with_recipes(recipes()));
        click(cx, &rig, Some(Source::Download));
        let shown =
            |cx: &mut TestAppContext| picker(cx, &rig).read_with(cx, |p, _| p.options_shown());
        keys(cx, &rig, "right");
        assert!(shown(cx));
        keys(cx, &rig, "tab");
        assert!(!shown(cx), "another source");

        click(cx, &rig, Some(Source::Download));
        keys(cx, &rig, "enter right");
        assert!(shown(cx), "while it downloads");
        picker(cx, &rig).update(cx, |p, cx| p.point_at(QWEN, cx));
        notify(cx, &rig, json!({"id": "qwen38", "state": "completed"}));
        set_state(cx, &rig, "qwen38", "ready");
        assert_eq!(lines(cx, &rig).1, "Download");
        assert!(!shown(cx), "the recipe moved to this machine");
    }
}
