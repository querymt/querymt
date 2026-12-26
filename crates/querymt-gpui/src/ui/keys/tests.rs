// Not `super::*`: the gpui glob brings a `test` macro that shadows `#[test]`.
use super::{PaletteEntry, PaletteGroup, PaletteTarget, PaletteUi, filter_palette};
use crate::session::SessionView;
use crate::store::AgentsStore;
use crate::ui::session_pane::Blocked;
use crate::ui::{Page, QmtApp};
use gpui_kit::assets::IconName;
use gpui_kit::test::TestWindowExt as _;
use gpui_kit::{AnyWindowHandle, AppContext as _, Entity, TestAppContext};
use querymt_agent_session_core::view::CommandInput;
use serde_json::{Value, json};

/// A palette needs its list state, which needs a window.
#[gpui_kit::test]
fn palette_ui_reports_an_open_palette_as_an_overlay(cx: &mut TestAppContext) {
    use gpui_kit::component::command::CommandState;
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let (state, _) = cx.add_window_view(CommandState::new);
    let mut palette = PaletteUi::with_state(state);
    assert!(!palette.has_overlay());
    palette.open = true;
    assert!(palette.has_overlay());
}

const COMPACT: &str = "Summarize the conversation now to free up context";

struct Rig {
    handle: AnyWindowHandle,
    app: Entity<QmtApp>,
    requests: async_channel::Receiver<String>,
}

/// A session view of "test-agent" that advertises `commands`.
fn session_with(commands: Value) -> SessionView {
    let mut view = SessionView::new("test-agent", "s1", "/w", "t");
    view.session_update(&json!({ "sessionId": "s1", "update": {
        "sessionUpdate": "available_commands_update", "availableCommands": commands } }));
    view
}

/// `/compact` takes optional input (its descriptor says so), `/worktree`
/// has no input and no descriptor.
fn two_commands() -> Value {
    json!([
        { "name": "compact", "description": COMPACT,
          "input": { "hint": "[optional instructions]" },
          "_meta": { "querymt": { "source": "builtin", "effect": "action",
              "input": "optional", "accepts": ["prompt", "queue"] } } },
        { "name": "worktree", "description": "Work in a git worktree" },
    ])
}

/// `compact` (optional input, accepts queueing), `explain` (a project
/// prompt command with required input) and `worktree` (required input,
/// accepts only the prompt submission).
fn described_commands() -> Value {
    json!([
        { "name": "compact", "description": COMPACT,
          "input": { "hint": "[optional instructions]" },
          "_meta": { "querymt": { "source": "builtin", "effect": "action",
              "input": "optional", "accepts": ["prompt", "queue"] } } },
        { "name": "explain", "description": "Explain a topic",
          "input": { "hint": "[topic]" },
          "_meta": { "querymt": { "source": "project", "effect": "prompt",
              "input": "required", "accepts": ["prompt", "queue"] } } },
        { "name": "worktree", "description": "Work in a git worktree",
          "input": { "hint": "[subcommand]" },
          "_meta": { "querymt": { "source": "builtin", "effect": "action",
              "input": "required", "accepts": ["prompt"] } } },
    ])
}

/// A running turn the agent lets the app queue into.
fn running_session(commands: Value) -> SessionView {
    let mut view = session_with(commands);
    view.phase = "model".into();
    view
}

fn with_turn_control(store: &mut AgentsStore) {
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(json!({
        "features": { "steering": true },
        "methods": ["querymt/session/steer", "querymt/session/queue",
                    "querymt/session/runtimeState"],
    }));
}

fn slash_rows(groups: &[PaletteGroup]) -> Vec<&PaletteEntry> {
    groups
        .iter()
        .filter(|g| g.label == "Slash commands")
        .flat_map(|g| &g.entries)
        .collect()
}

fn rig(
    cx: &mut TestAppContext,
    page: Page,
    view: Option<SessionView>,
    setup: impl FnOnce(&mut AgentsStore),
) -> Rig {
    cx.update(|cx| {
        gpui_kit::init(cx);
        crate::theme::apply(crate::theme::Appearance::builtin(true), cx);
    });
    let mut store = crate::store::launch::peer_fixture();
    let (_rpc, requests) = store.rpc_for_test("test-agent");
    // Before the view: its session is bound to the agent as set up here.
    setup(&mut store);
    let store = cx.update(|cx| {
        cx.new(|cx| {
            let mut store = store;
            if let Some(view) = view {
                store.install_main_for_test(view, cx);
            }
            store
        })
    });
    let (handle, app) = crate::ui::test_window::open(cx, None, |window, cx| {
        cx.new(|cx| QmtApp::new(store, window, cx))
    });
    cx.update_window(handle, |_, window, cx| {
        app.update(cx, |app, cx| app.go(page, cx));
        window.render_frame(cx);
    })
    .unwrap();
    Rig {
        handle,
        app,
        requests,
    }
}

fn groups(cx: &mut TestAppContext, rig: &Rig) -> Vec<PaletteGroup> {
    rig.app.read_with(cx, |app, cx| app.palette_groups(cx))
}

fn group_labels(groups: &[PaletteGroup]) -> Vec<&'static str> {
    groups.iter().map(|g| g.label).collect()
}

fn entry_labels(groups: &[PaletteGroup], group: &str) -> Vec<String> {
    groups
        .iter()
        .find(|g| g.label == group)
        .map(|g| g.entries.iter().map(|e| e.label.to_string()).collect())
        .unwrap_or_default()
}

/// The target of the entry labelled `label`.
fn target_of(groups: &[PaletteGroup], label: &str) -> PaletteTarget {
    groups
        .iter()
        .flat_map(|g| &g.entries)
        .find(|e| e.label.as_ref() == label)
        .unwrap_or_else(|| panic!("no entry {label}"))
        .target
        .clone()
}

fn pick(cx: &mut TestAppContext, rig: &Rig, target: PaletteTarget) {
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.palette_ui.open = true;
            app.run_palette(target, window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
    // A request goes out when its future is first polled.
    cx.run_until_parked();
}

/// The JSON requests sent to the agent so far.
fn sent(rig: &Rig) -> Vec<Value> {
    std::iter::from_fn(|| rig.requests.try_recv().ok())
        .map(|line| serde_json::from_str(&line).expect("a JSON-RPC line"))
        .collect()
}

/// Text of the `session/prompt` requests in `requests`.
fn prompts(requests: &[Value]) -> Vec<String> {
    requests
        .iter()
        .filter(|r| r["method"] == "session/prompt")
        .map(|r| {
            r["params"]["prompt"][0]["text"]
                .as_str()
                .unwrap()
                .to_owned()
        })
        .collect()
}

#[gpui_kit::test]
fn palette_lists_session_commands(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    let all = groups(cx, &rig);
    // After Actions, before Go to.
    let labels = group_labels(&all);
    let at = labels.iter().position(|l| *l == "Slash commands").unwrap();
    assert_eq!(labels[at - 1], "Actions");
    assert_eq!(labels[at + 1], "Go to");
    assert_eq!(
        entry_labels(&all, "Slash commands"),
        ["compact", "worktree"]
    );
    // The row shows the agent's help under the name.
    let descriptions: Vec<Option<&str>> = all
        .iter()
        .find(|g| g.label == "Slash commands")
        .unwrap()
        .entries
        .iter()
        .map(|e| e.description.as_deref())
        .collect();
    assert_eq!(descriptions[0], Some(COMPACT));
    assert!(descriptions[1].is_some(), "every command shows its help");
    assert!(matches!(
        target_of(&all, "compact"),
        PaletteTarget::SlashCommand {
            ref name,
            input: CommandInput::Optional,
            blocked: None
        } if name == "compact"
    ));
    assert!(matches!(
        target_of(&all, "worktree"),
        PaletteTarget::SlashCommand {
            ref name,
            input: CommandInput::None,
            blocked: None
        } if name == "worktree"
    ));
    // The search matches the description: `free context` finds /compact
    // (words in order or not), and the other command drops out.
    for query in ["free context", "context free", "instructions"] {
        let found = filter_palette(groups(cx, &rig), query);
        assert_eq!(group_labels(&found), ["Slash commands"], "{query}");
        assert_eq!(
            entry_labels(&found, "Slash commands"),
            ["compact"],
            "{query}"
        );
    }
    // The name matches too and ranks first. (Typo tolerance lets the long
    // description of /compact match `worktree` loosely, below it; the
    // composer list, which matches names only, does not have this.)
    let found = filter_palette(groups(cx, &rig), "worktree");
    assert_eq!(entry_labels(&found, "Slash commands")[0], "worktree");
    // Other groups still filter by label.
    let found = filter_palette(groups(cx, &rig), "sidebar");
    assert_eq!(entry_labels(&found, "Actions"), ["Toggle sidebar"]);
    assert!(entry_labels(&found, "Slash commands").is_empty());
}

fn with_tools_method(store: &mut AgentsStore) {
    store
        .runtime_mut_for_test("test-agent")
        .connection
        .capabilities = Some(json!({
        "methods": ["querymt/session/tools"],
    }));
}

/// Spec "Open the tools view" / "Agent without inventory": the palette
/// offers "Show tools" for the open session when its agent lists
/// `querymt/session/tools`, only on the session page, and picking it
/// reads the inventory.
#[gpui_kit::test]
fn palette_offers_show_tools(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        with_tools_method,
    );
    let all = groups(cx, &rig);
    assert!(
        entry_labels(&all, "Actions").contains(&"Show tools".to_string()),
        "{:?}",
        entry_labels(&all, "Actions")
    );
    let target = target_of(&all, "Show tools");
    assert!(matches!(&target, PaletteTarget::ShowTools(key) if key.session.as_str() == "s1"));
    pick(cx, &rig, target);
    let read: Vec<Value> = sent(&rig)
        .into_iter()
        .filter(|r| r["method"] == "_querymt/session/tools")
        .collect();
    assert_eq!(read.len(), 1, "the inventory of the session is read");
    assert_eq!(read[0]["params"]["sessionId"], "s1");

    // Not on the start page.
    let start = self::rig(cx, Page::Start, None, with_tools_method);
    assert!(!entry_labels(&groups(cx, &start), "Actions").contains(&"Show tools".to_string()));
    // Not for an agent that does not list the method.
    let plain = self::rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    assert!(!entry_labels(&groups(cx, &plain), "Actions").contains(&"Show tools".to_string()));
}

/// Regression: with the groups in their built order, `comp` listed the
/// action `Schedule a prompt…` (its letters are scattered over the label)
/// above the command `compact`, and Enter ran the weaker match.
#[gpui_kit::test]
fn groups_are_ordered_by_their_best_match(_cx: &mut TestAppContext) {
    let actions = PaletteGroup {
        label: "Actions",
        entries: vec![
            PaletteEntry::new("New session", IconName::Plus, PaletteTarget::NewSession),
            PaletteEntry::new(
                "Schedule a prompt…",
                IconName::CalendarClock,
                PaletteTarget::SchedulePrompt,
            )
            .keywords(["automation"]),
        ],
    };
    let slash = PaletteGroup {
        label: "Slash commands",
        entries: vec![
            PaletteEntry::new(
                "compact",
                IconName::SquareSlash,
                PaletteTarget::SlashCommand {
                    name: "compact".into(),
                    input: CommandInput::Optional,
                    blocked: None,
                },
            )
            .description(COMPACT)
            .keywords([COMPACT]),
        ],
    };
    let found = filter_palette(vec![actions, slash], "comp");
    // Both still match: the action stays listed, below the command.
    assert_eq!(group_labels(&found), ["Slash commands", "Actions"]);
    assert_eq!(entry_labels(&found, "Actions"), ["Schedule a prompt…"]);
    assert!(matches!(
        found[0].entries[0].target,
        PaletteTarget::SlashCommand { ref name, .. } if name == "compact"
    ));
    // A query only the action matches puts it first again, and the
    // built order is the tie-breaker.
    let actions = PaletteGroup {
        label: "Actions",
        entries: vec![PaletteEntry::new(
            "Toggle sidebar",
            IconName::PanelLeftClose,
            PaletteTarget::ToggleSidebar,
        )],
    };
    let other = PaletteGroup {
        label: "Go to",
        entries: vec![PaletteEntry::new(
            "Toggle sidebar",
            IconName::LayoutDashboard,
            PaletteTarget::Page(Page::Start),
        )],
    };
    let found = filter_palette(vec![actions, other], "toggle");
    assert_eq!(
        group_labels(&found),
        ["Actions", "Go to"],
        "ties keep order"
    );
    // An empty query keeps the built order untouched.
    let slash_last = vec![
        PaletteGroup {
            label: "Actions",
            entries: vec![PaletteEntry::new(
                "New session",
                IconName::Plus,
                PaletteTarget::NewSession,
            )],
        },
        PaletteGroup {
            label: "Slash commands",
            entries: vec![PaletteEntry::new(
                "compact",
                IconName::SquareSlash,
                PaletteTarget::NewSession,
            )],
        },
    ];
    assert_eq!(
        group_labels(&filter_palette(slash_last, "")),
        ["Actions", "Slash commands"]
    );
}

/// The first row of the filtered palette is what Enter runs.
#[gpui_kit::test]
fn the_best_match_is_the_first_row(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    let found = filter_palette(groups(cx, &rig), "comp");
    assert_eq!(group_labels(&found)[0], "Slash commands");
    assert!(matches!(
        found[0].entries[0].target,
        PaletteTarget::SlashCommand { ref name, .. } if name == "compact"
    ));
    // `work` is the other command's name; its group leads too.
    let found = filter_palette(groups(cx, &rig), "worktree");
    assert!(matches!(
        found[0].entries[0].target,
        PaletteTarget::SlashCommand { ref name, .. } if name == "worktree"
    ));
}

#[gpui_kit::test]
fn no_slash_group_without_a_session(cx: &mut TestAppContext) {
    // The Start page: no session, no group.
    let rig_start = rig(cx, Page::Start, None, |_| {});
    assert!(!group_labels(&groups(cx, &rig_start)).contains(&"Slash commands"));
    // An open session that advertises nothing.
    let rig_empty = rig(cx, Page::Session, Some(session_with(json!([]))), |_| {});
    assert!(!group_labels(&groups(cx, &rig_empty)).contains(&"Slash commands"));
    // A session that is open but not on screen: the commands belong to
    // the session page.
    let rig_away = rig(cx, Page::Start, Some(session_with(two_commands())), |_| {});
    assert!(!group_labels(&groups(cx, &rig_away)).contains(&"Slash commands"));
}

// appearance / Text: found by what a user would call it, and it opens the
// Text card's page.
#[gpui_kit::test]
fn font_and_zoom_words_find_the_text_settings(cx: &mut TestAppContext) {
    let rig = rig(cx, Page::Sessions, None, |_| {});
    for word in ["font", "text size", "zoom", "typeface", "monospace"] {
        let found = filter_palette(groups(cx, &rig), word);
        assert!(
            entry_labels(&found, "Actions").contains(&"Text and fonts…".to_string()),
            "{word}"
        );
    }
    pick(cx, &rig, PaletteTarget::TextSettings);
    rig.app.read_with(cx, |app, _| {
        assert_eq!(app.page_for_test().0, Page::Settings);
        assert!(app.settings.tab == crate::ui::settings::SettingsTab::Appearance);
    });
}

#[gpui_kit::test]
fn palette_targets_stay_aligned_without_sessions(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    let all = groups(cx, &rig);
    // The Sessions group is absent, and the Slash group sits between two
    // others: every row must still carry its own target.
    assert!(!group_labels(&all).contains(&"Sessions"));
    for group in &all {
        for entry in &group.entries {
            match (&entry.target, group.label) {
                (PaletteTarget::SlashCommand { name, .. }, "Slash commands") => {
                    assert_eq!(entry.label.as_ref(), name.as_str());
                }
                (PaletteTarget::Page(page), "Go to") => {
                    let label = super::PAGES.iter().find(|(p, ..)| p == page).unwrap().2;
                    assert_eq!(entry.label.as_ref(), label);
                }
                (
                    PaletteTarget::NewSession
                    | PaletteTarget::ToggleSidebar
                    | PaletteTarget::SchedulePrompt
                    | PaletteTarget::ScheduleCurrentSession
                    | PaletteTarget::ShowTools(_)
                    | PaletteTarget::RunSetup
                    | PaletteTarget::JoinMesh
                    | PaletteTarget::InviteMachine,
                    "Actions",
                ) => {}
                (PaletteTarget::SelectTheme, "Actions") => {
                    assert_eq!(entry.label.as_ref(), "Select theme…");
                }
                (PaletteTarget::TextSettings, "Actions") => {
                    assert_eq!(entry.label.as_ref(), "Text and fonts…");
                }
                _ => panic!(
                    "{} carries the wrong target in {}",
                    entry.label, group.label
                ),
            }
        }
    }
    // As `on_confirm` sees it: an index path counts into the filtered
    // groups. Filtering down to one command makes (0, 0) that command.
    let found = filter_palette(all, "worktree");
    assert_eq!(group_labels(&found), ["Slash commands"]);
    let targets: Vec<Vec<PaletteTarget>> = found
        .iter()
        .map(|g| g.entries.iter().map(|e| e.target.clone()).collect())
        .collect();
    assert!(matches!(
        targets[0][0],
        PaletteTarget::SlashCommand { ref name, .. } if name == "worktree"
    ));
    // Picking it runs the command rather than another target.
    pick(cx, &rig, targets[0][0].clone());
    assert_eq!(prompts(&sent(&rig)), ["/worktree"]);
}

#[gpui_kit::test]
fn palette_sends_a_command_without_input(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    let target = target_of(&groups(cx, &rig), "worktree");
    pick(cx, &rig, target);
    assert_eq!(prompts(&sent(&rig)), ["/worktree"]);
    rig.app.read_with(cx, |app, _| {
        assert!(!app.palette_ui.open, "the palette closes")
    });
    // The composer was not touched.
    rig.app.read_with(cx, |app, cx| {
        assert_eq!(
            app.pane.read(cx).composer.prompt.read(cx).value().as_ref(),
            ""
        );
    });
}

#[gpui_kit::test]
fn typing_in_the_palette_filters_the_rendered_rows(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    let total: usize = groups(cx, &rig).iter().map(|g| g.entries.len()).sum();
    let matched = |cx: &mut TestAppContext| {
        rig.app
            .read_with(cx, |app, cx| app.palette_ui.state.read(cx).matched_count())
    };
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.toggle_palette(super::Scope::Commands, window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
    assert_eq!(matched(cx), total, "an empty query lists everything");
    // As typed: the kit reports the query, the app rebuilds its groups.
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.palette_ui
                .state
                .update(cx, |s, cx| s.set_query(">free context", window, cx))
        });
    })
    .unwrap();
    cx.run_until_parked();
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(matched(cx), 1, "only /compact matches `free context`");
    // Picking the shown row runs the filtered entry, not an unfiltered one.
    let query = rig.app.read_with(cx, |app, cx| {
        app.palette_ui.state.read(cx).query(cx).to_string()
    });
    let shown = filter_palette(groups(cx, &rig), super::scope_of(&query).1);
    assert!(matches!(
        shown[0].entries[0].target,
        PaletteTarget::SlashCommand { ref name, .. } if name == "compact"
    ));
}

#[gpui_kit::test]
fn palette_does_not_send_while_the_session_is_not_ready(cx: &mut TestAppContext) {
    let mut view = session_with(two_commands());
    view.loading = true;
    let rig = rig(cx, Page::Session, Some(view), |_| {});
    let all = groups(cx, &rig);
    let target = target_of(&all, "worktree");
    assert!(matches!(
        target,
        PaletteTarget::SlashCommand {
            blocked: Some(Blocked::Loading),
            ..
        }
    ));
    let row = slash_rows(&all)[1];
    assert_eq!(row.description.as_deref(), Some("Session is loading"));
    assert!(row.dim);
    pick(cx, &rig, target);
    assert!(
        sent(&rig).is_empty(),
        "same readiness rule as a typed prompt"
    );
    // Picking it did nothing: the palette stays open.
    rig.app.read_with(cx, |app, _| assert!(app.palette_ui.open));
}

#[gpui_kit::test]
fn palette_disables_commands_while_disconnected(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |store| {
            store.runtime_mut_for_test("test-agent").connection.state =
                crate::store::ConnState::Failed("gone".into())
        },
    );
    let all = groups(cx, &rig);
    let rows = slash_rows(&all);
    assert_eq!(rows.len(), 2);
    for row in rows {
        assert!(row.dim);
        assert_eq!(row.description.as_deref(), Some("Agent not connected"));
    }
}

#[gpui_kit::test]
fn palette_runs_an_optional_input_command(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    let target = target_of(&groups(cx, &rig), "compact");
    pick(cx, &rig, target);
    assert_eq!(prompts(&sent(&rig)), ["/compact"]);
    rig.app.read_with(cx, |app, cx| {
        assert!(!app.palette_ui.open, "the palette closes");
        assert_eq!(
            app.pane.read(cx).composer.prompt.read(cx).value().as_ref(),
            ""
        );
    });
}

#[gpui_kit::test]
fn prompt_only_command_is_unavailable_during_a_turn(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(running_session(described_commands())),
        with_turn_control,
    );
    let all = groups(cx, &rig);
    let worktree = slash_rows(&all)
        .into_iter()
        .find(|e| e.label.as_ref() == "worktree…")
        .expect("worktree…");
    assert!(worktree.dim);
    assert_eq!(
        worktree.description.as_deref(),
        Some("Available when the turn ends")
    );
    let compact = slash_rows(&all)
        .into_iter()
        .find(|e| e.label.as_ref() == "compact")
        .expect("compact");
    assert!(!compact.dim);
    assert_eq!(compact.description.as_deref(), Some(COMPACT));
}

#[gpui_kit::test]
fn picking_an_unavailable_command_keeps_the_palette_open(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(running_session(described_commands())),
        with_turn_control,
    );
    open_palette(cx, &rig);
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.palette_ui
                .state
                .update(cx, |s, cx| s.set_query(">worktree", window, cx))
        });
    })
    .unwrap();
    cx.run_until_parked();
    render(cx, &rig);
    // The row the command scope shows for the search.
    let shown = shown_groups(cx, &rig);
    assert_eq!(shown[0].entries[0].label.as_ref(), "worktree…");
    let target = shown[0].entries[0].target.clone();
    pick(cx, &rig, target);
    assert!(sent(&rig).is_empty(), "nothing is sent");
    rig.app.read_with(cx, |app, cx| {
        assert!(app.palette_ui.open, "the palette stays open");
        assert_eq!(
            app.pane.read(cx).composer.prompt.read(cx).value().as_ref(),
            ""
        );
    });
}

#[gpui_kit::test]
fn required_input_rows_end_with_an_ellipsis(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(described_commands())),
        |_| {},
    );
    assert_eq!(
        entry_labels(&groups(cx, &rig), "Slash commands"),
        ["compact", "explain…", "worktree…"]
    );
}

#[gpui_kit::test]
fn prompt_commands_are_marked(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(described_commands())),
        |_| {},
    );
    let all = groups(cx, &rig);
    let marks: Vec<Option<&str>> = slash_rows(&all).iter().map(|e| e.mark.as_deref()).collect();
    assert_eq!(marks, [None, Some("Prompt"), None]);
    // A command without a descriptor shows no mark and no source word.
    let rig = rig_plain(cx);
    let all = groups(cx, &rig);
    assert!(slash_rows(&all).iter().all(|e| e.mark.is_none()));
}

fn rig_plain(cx: &mut TestAppContext) -> Rig {
    rig(
        cx,
        Page::Session,
        Some(session_with(json!([
            { "name": "review", "description": "Review", "input": { "hint": "[scope]" } },
        ]))),
        |_| {},
    )
}

#[gpui_kit::test]
fn palette_searches_the_source(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(described_commands())),
        |_| {},
    );
    let found = filter_palette(groups(cx, &rig), "project");
    assert_eq!(entry_labels(&found, "Slash commands"), ["explain…"]);
    let found = filter_palette(groups(cx, &rig), "prompt");
    assert!(entry_labels(&found, "Slash commands").contains(&"explain…".to_string()));
    assert!(!entry_labels(&found, "Slash commands").contains(&"compact".to_string()));
}

#[gpui_kit::test]
fn composer_draft_becomes_the_arguments(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(described_commands())),
        |_| {},
    );
    cx.update_window(rig.handle, |_, window, cx| {
        let prompt = rig.app.read(cx).pane.read(cx).composer.prompt.clone();
        prompt.update(cx, |s, cx| s.set_value("closures in Rust", window, cx));
    })
    .unwrap();
    let target = target_of(&groups(cx, &rig), "explain…");
    pick(cx, &rig, target);
    assert!(sent(&rig).is_empty());
    cx.update_window(rig.handle, |_, _, cx| {
        let state = rig.app.read(cx).pane.read(cx).composer.prompt.clone();
        let state = state.read(cx);
        assert_eq!(state.value().as_ref(), "/explain closures in Rust");
        let c = state.cursor_position();
        assert_eq!((c.line, c.character), (0, 25), "cursor at the end");
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_path_draft_becomes_the_arguments(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(described_commands())),
        |_| {},
    );
    cx.update_window(rig.handle, |_, window, cx| {
        let prompt = rig.app.read(cx).pane.read(cx).composer.prompt.clone();
        prompt.update(cx, |s, cx| {
            s.set_value("/tmp/build.log is empty", window, cx)
        });
    })
    .unwrap();
    let target = target_of(&groups(cx, &rig), "explain…");
    pick(cx, &rig, target);
    assert!(sent(&rig).is_empty());
    cx.update_window(rig.handle, |_, _, cx| {
        let state = rig.app.read(cx).pane.read(cx).composer.prompt.clone();
        let state = state.read(cx);
        // The path is part of the message, not a command name to replace.
        assert_eq!(state.value().as_ref(), "/explain /tmp/build.log is empty");
        let c = state.cursor_position();
        assert_eq!((c.line, c.character), (0, 32), "cursor at the end");
    })
    .unwrap();
}

fn press_tab(cx: &mut TestAppContext, rig: &Rig) {
    cx.update_window(rig.handle, |_, window, cx| window.press("tab", cx))
        .unwrap();
    cx.run_until_parked();
    render(cx, rig);
}

/// Open the palette and highlight the row labelled `label`.
fn highlight_row(cx: &mut TestAppContext, rig: &Rig, label: &str) {
    if !rig.app.read_with(cx, |app, _| app.palette_ui.open) {
        open_palette(cx, rig);
    }
    let shown = filter_palette(groups(cx, rig), "");
    let (section, row) = shown
        .iter()
        .enumerate()
        .find_map(|(s, g)| {
            g.entries
                .iter()
                .position(|e| e.label.as_ref() == label)
                .map(|r| (s, r))
        })
        .unwrap_or_else(|| panic!("no row {label}"));
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.palette_ui.state.update(cx, |s, cx| {
                s.set_selected_index(
                    Some(IndexPath::default().section(section).row(row)),
                    window,
                    cx,
                )
            })
        });
    })
    .unwrap();
    cx.run_until_parked();
    render(cx, rig);
}

fn key_hint_shown(cx: &mut TestAppContext, rig: &Rig) -> bool {
    gpui_kit::VisualTestContext::from_window(rig.handle, cx)
        .debug_bounds("palette-key-hint")
        .is_some()
}

#[gpui_kit::test]
fn tab_adds_arguments_to_an_optional_command(cx: &mut TestAppContext) {
    cx.update(super::bind_keys);
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    highlight_row(cx, &rig, "compact");
    press_tab(cx, &rig);
    assert!(sent(&rig).is_empty(), "nothing is sent");
    rig.app.read_with(cx, |app, cx| {
        assert!(!app.palette_ui.open, "the palette closes");
        assert_eq!(
            app.pane.read(cx).composer.prompt.read(cx).value().as_ref(),
            "/compact "
        );
    });
    assert!(prompt_focused(cx, &rig));
}

#[gpui_kit::test]
fn tab_on_a_command_without_input_does_nothing(cx: &mut TestAppContext) {
    cx.update(super::bind_keys);
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    highlight_row(cx, &rig, "worktree");
    press_tab(cx, &rig);
    assert!(sent(&rig).is_empty());
    rig.app.read_with(cx, |app, cx| {
        assert!(app.palette_ui.open, "the palette stays open");
        assert_eq!(
            app.pane.read(cx).composer.prompt.read(cx).value().as_ref(),
            ""
        );
    });
    // An Actions row: Tab changes nothing either.
    highlight_row(cx, &rig, "New session");
    press_tab(cx, &rig);
    assert!(sent(&rig).is_empty());
    rig.app.read_with(cx, |app, cx| {
        assert!(app.palette_ui.open);
        assert_eq!(
            app.pane.read(cx).composer.prompt.read(cx).value().as_ref(),
            ""
        );
    });
}

#[gpui_kit::test]
fn key_hint_shows_for_an_optional_input_command(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    highlight_row(cx, &rig, "compact");
    assert!(key_hint_shown(cx, &rig));
    highlight_row(cx, &rig, "New session");
    assert!(!key_hint_shown(cx, &rig), "not for a row of another group");
    highlight_row(cx, &rig, "worktree");
    assert!(!key_hint_shown(cx, &rig), "not for a command without input");
}

const WORKTREE_SUBS: [(&str, &str); 11] = [
    ("create", "Start an isolated session in a new worktree"),
    (
        "handoff",
        "Hand this session's work to a new isolated session",
    ),
    ("list", "List the worktrees of this checkout"),
    ("status", "Show a worktree's state"),
    ("result", "Show a worktree's result"),
    (
        "publish",
        "Pin a worktree's working state under a result ref",
    ),
    ("merge", "Merge a worktree into its source checkout"),
    ("archive", "Archive a worktree session"),
    ("remove", "Remove a worktree; refuses to drop unsaved work"),
    ("recover", "Finish an interrupted create or remove"),
    (
        "gc",
        "Remove integrated worktrees and expire old refs; --dry-run only reports",
    ),
];

/// `compact`, and `worktree` advertising its eleven subcommands.
fn worktree_commands() -> Value {
    let subcommands: Vec<Value> = WORKTREE_SUBS
        .iter()
        .map(|(name, description)| json!({ "name": name, "description": description }))
        .collect();
    json!([
        { "name": "compact", "description": COMPACT,
          "input": { "hint": "[optional instructions]" },
          "_meta": { "querymt": { "source": "builtin", "effect": "action",
              "input": "optional", "accepts": ["prompt", "queue"] } } },
        { "name": "worktree", "description": "Work in a git worktree",
          "input": { "hint": "[subcommand]" },
          "_meta": { "querymt": { "source": "builtin", "effect": "action",
              "input": "required", "accepts": ["prompt"],
              "subcommands": subcommands } } },
    ])
}

fn prompt_value(cx: &mut TestAppContext, rig: &Rig) -> (String, (u32, u32)) {
    rig.app.read_with(cx, |app, cx| {
        let state = app.pane.read(cx).composer.prompt.clone();
        let state = state.read(cx);
        let cursor = state.cursor_position();
        (state.value().to_string(), (cursor.line, cursor.character))
    })
}

#[gpui_kit::test]
fn palette_lists_worktree_subcommands(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        |_| {},
    );
    let all = groups(cx, &rig);
    let mut expected = vec!["compact".to_owned(), "worktree…".to_owned()];
    expected.extend(
        WORKTREE_SUBS
            .iter()
            .map(|(name, _)| format!("worktree {name}…")),
    );
    assert_eq!(entry_labels(&all, "Slash commands"), expected);
    // Each subcommand shows its description under it, not dimmed.
    let rows = slash_rows(&all);
    for (row, (_, description)) in rows[2..].iter().zip(WORKTREE_SUBS) {
        assert_eq!(row.description.as_deref(), Some(description));
        assert!(!row.dim);
    }
}

#[gpui_kit::test]
fn searching_for_a_subcommand(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        |_| {},
    );
    let found = filter_palette(groups(cx, &rig), "worktree status");
    assert_eq!(found[0].label, "Slash commands");
    assert_eq!(found[0].entries[0].label.as_ref(), "worktree status…");
}

#[gpui_kit::test]
fn searching_a_subcommands_description(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        |_| {},
    );
    let found = filter_palette(groups(cx, &rig), "interrupted create");
    assert!(
        entry_labels(&found, "Slash commands").contains(&"worktree recover…".to_owned()),
        "{:?}",
        entry_labels(&found, "Slash commands")
    );
}

#[gpui_kit::test]
fn agent_without_subcommands(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(described_commands())),
        |_| {},
    );
    // `worktree` advertises none: only its own row.
    assert_eq!(
        entry_labels(&groups(cx, &rig), "Slash commands"),
        ["compact", "explain…", "worktree…"]
    );
}

#[gpui_kit::test]
fn picking_a_subcommand_prefills_it(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        |_| {},
    );
    let target = target_of(&groups(cx, &rig), "worktree list…");
    pick(cx, &rig, target);
    assert!(sent(&rig).is_empty(), "nothing is sent");
    rig.app.read_with(cx, |app, _| {
        assert!(!app.palette_ui.open, "the palette closes")
    });
    assert_eq!(prompt_value(cx, &rig), ("/worktree list ".into(), (0, 15)));
    assert!(prompt_focused(cx, &rig));
}

#[gpui_kit::test]
fn tab_on_a_subcommand_prefills_it(cx: &mut TestAppContext) {
    cx.update(super::bind_keys);
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        |_| {},
    );
    highlight_row(cx, &rig, "worktree status…");
    press_tab(cx, &rig);
    assert!(sent(&rig).is_empty(), "nothing is sent");
    rig.app.read_with(cx, |app, _| {
        assert!(!app.palette_ui.open, "the palette closes")
    });
    assert_eq!(prompt_value(cx, &rig).0, "/worktree status ");
    assert!(prompt_focused(cx, &rig));
}

#[gpui_kit::test]
fn subcommand_keeps_the_composer_draft(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        |_| {},
    );
    cx.update_window(rig.handle, |_, window, cx| {
        let prompt = rig.app.read(cx).pane.read(cx).composer.prompt.clone();
        prompt.update(cx, |s, cx| s.set_value("feature-x", window, cx));
    })
    .unwrap();
    let target = target_of(&groups(cx, &rig), "worktree create…");
    pick(cx, &rig, target);
    assert!(sent(&rig).is_empty());
    assert_eq!(
        prompt_value(cx, &rig),
        ("/worktree create feature-x".into(), (0, 26))
    );
}

/// A subcommand already typed is replaced, not stacked.
#[gpui_kit::test]
fn subcommand_replaces_a_typed_subcommand(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        |_| {},
    );
    cx.update_window(rig.handle, |_, window, cx| {
        let prompt = rig.app.read(cx).pane.read(cx).composer.prompt.clone();
        prompt.update(cx, |s, cx| s.set_value("/worktree status ws-1", window, cx));
    })
    .unwrap();
    let target = target_of(&groups(cx, &rig), "worktree list…");
    pick(cx, &rig, target);
    assert!(sent(&rig).is_empty());
    assert_eq!(
        prompt_value(cx, &rig),
        ("/worktree list ws-1".into(), (0, 15))
    );
}

#[gpui_kit::test]
fn subcommand_during_a_turn(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(running_session(worktree_commands())),
        with_turn_control,
    );
    let all = groups(cx, &rig);
    let rows: Vec<&PaletteEntry> = slash_rows(&all)
        .into_iter()
        .filter(|e| e.label.starts_with("worktree "))
        .collect();
    assert_eq!(rows.len(), WORKTREE_SUBS.len());
    for row in &rows {
        assert!(row.dim, "{}", row.label);
        assert_eq!(
            row.description.as_deref(),
            Some("Available when the turn ends")
        );
    }
    let target = target_of(&all, "worktree list…");
    pick(cx, &rig, target);
    assert!(sent(&rig).is_empty(), "nothing is sent");
    rig.app.read_with(cx, |app, _| {
        assert!(app.palette_ui.open, "the palette stays open")
    });
    assert_eq!(prompt_value(cx, &rig).0, "", "the composer is unchanged");
}

/// A read-only session (archived, handed off) has no composer: it lists
/// no commands and sends nothing, whatever reaches `run_slash_command`.
#[gpui_kit::test]
fn a_read_only_session_offers_and_sends_no_commands(cx: &mut TestAppContext) {
    let mut view = session_with(two_commands());
    view.access = Some(crate::session::SessionAccess {
        reason: None,
        owner_session_id: None,
    });
    let rig = rig(cx, Page::Session, Some(view), |_| {});
    assert!(!group_labels(&groups(cx, &rig)).contains(&"Slash commands"));
    pick(
        cx,
        &rig,
        PaletteTarget::SlashCommand {
            name: "worktree".into(),
            input: CommandInput::None,
            blocked: None,
        },
    );
    assert!(sent(&rig).is_empty(), "no prompt for a read-only session");
}

#[gpui_kit::test]
fn palette_fills_the_composer_for_a_command_with_input(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(described_commands())),
        |_| {},
    );
    let target = target_of(&groups(cx, &rig), "explain…");
    pick(cx, &rig, target);
    assert!(sent(&rig).is_empty(), "nothing is sent");
    cx.update_window(rig.handle, |_, window, cx| {
        let entity = rig.app.read(cx).pane.read(cx).composer.prompt.clone();
        let state = entity.read(cx);
        assert_eq!(state.value().as_ref(), "/explain ");
        let cursor = state.cursor_position();
        assert_eq!((cursor.line, cursor.character), (0, 9), "cursor at the end");
        let focus = gpui_kit::Focusable::focus_handle(&entity, cx);
        assert!(focus.is_focused(window), "the composer has focus");
    })
    .unwrap();
}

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

/// Open (or close) the palette in the command scope, where the
/// palette tests' rows are.
fn open_palette(cx: &mut TestAppContext, rig: &Rig) {
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.toggle_palette(super::Scope::Commands, window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
}

/// A shortcut's hint is read from the keymap in the platform's notation.
#[gpui_kit::test]
fn shortcut_label_shows_the_bound_key_in_the_platforms_notation(cx: &mut TestAppContext) {
    cx.update(super::bind_keys);
    let rig = rig(cx, Page::Start, None, |_| {});
    let mac = cx.update(|cx| cx.platform_info().is_mac());
    let (model, list) = cx
        .update_window(rig.handle, |_, window, _| {
            (
                crate::ui::kit::shortcut_label(&super::OpenModelPicker, window),
                crate::ui::kit::shortcut_label(&super::ToggleSessionSwitcher, window),
            )
        })
        .unwrap();
    // The notation follows the OS the app is built for, the key the
    // platform it believes it runs on.
    let main = match (cfg!(target_os = "macos"), mac) {
        (true, true) => "⌘",
        (true, false) => "⌃",
        (false, true) => "Win+",
        (false, false) => "Ctrl+",
    };
    assert_eq!(model.as_deref(), Some(format!("{main}M").as_str()));
    assert_eq!(list.as_deref(), Some(format!("{main}P").as_str()));
}

#[gpui_kit::test]
fn escape_closes_the_palette_and_focuses_the_prompt(cx: &mut TestAppContext) {
    for page in [Page::Start, Page::Session] {
        let rig = rig(cx, page, Some(session_with(two_commands())), |_| {});
        open_palette(cx, &rig);
        assert!(!prompt_focused(cx, &rig), "the palette's search has focus");
        gpui_kit::VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes("escape");
        rig.app
            .read_with(cx, |app, _| assert!(!app.palette_ui.open));
        assert!(prompt_focused(cx, &rig), "{page:?}: prompt after Esc");
    }
}

#[gpui_kit::test]
fn toggling_the_palette_off_focuses_the_prompt(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    open_palette(cx, &rig);
    open_palette(cx, &rig);
    assert!(prompt_focused(cx, &rig));
}

#[gpui_kit::test]
fn picking_a_palette_page_entry_focuses_the_prompt(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    pick(cx, &rig, PaletteTarget::Page(Page::Start));
    assert!(prompt_focused(cx, &rig), "Start's prompt");
    pick(cx, &rig, PaletteTarget::ToggleSidebar);
    assert!(prompt_focused(cx, &rig), "still the prompt");
}

#[gpui_kit::test]
fn palette_command_is_queued_while_running(cx: &mut TestAppContext) {
    let mut view = session_with(two_commands());
    view.phase = "model".into();
    let rig = rig(cx, Page::Session, Some(view), |store| {
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(json!({
            "features": { "steering": true },
            "methods": ["querymt/session/steer", "querymt/session/queue",
                        "querymt/session/runtimeState"],
        }));
    });
    let target = target_of(&groups(cx, &rig), "worktree");
    pick(cx, &rig, target);
    let requests = sent(&rig);
    assert!(prompts(&requests).is_empty(), "not a new prompt");
    let queued: Vec<&Value> = requests
        .iter()
        .filter(|r| r["method"] == "_querymt/session/queue")
        .collect();
    assert_eq!(queued.len(), 1, "{requests:?}");
    assert_eq!(queued[0]["params"]["prompt"][0]["text"], "/worktree");
    assert!(
        requests
            .iter()
            .all(|r| r["method"] != "_querymt/session/steer")
    );
    rig.app.read_with(cx, |app, cx| {
        let view = app.main_view(cx).unwrap();
        assert_eq!(view.pending_inputs.len(), 1);
        assert_eq!(view.pending_inputs[0].delivery, "queue");
        assert_eq!(view.pending_inputs[0].text, "/worktree");
    });
}

#[gpui_kit::test]
fn spec_and_prefixed_names_are_sent_with_one_slash(cx: &mut TestAppContext) {
    // The agent advertises `web` (the spec's form) and `/compact`
    // (QueryMT's old form, and other agents').
    let commands = json!([
        { "name": "web", "description": "Search the web" },
        { "name": "/compact", "description": COMPACT },
    ]);
    let first = rig(
        cx,
        Page::Session,
        Some(session_with(commands.clone())),
        |_| {},
    );
    assert_eq!(
        entry_labels(&groups(cx, &first), "Slash commands"),
        ["web", "compact"]
    );
    // One session per send: a sent prompt starts a turn, and the next
    // pick would (rightly) wait for it.
    for (label, expected) in [("web", "/web"), ("compact", "/compact")] {
        let rig = rig(
            cx,
            Page::Session,
            Some(session_with(commands.clone())),
            |_| {},
        );
        let target = target_of(&groups(cx, &rig), label);
        pick(cx, &rig, target);
        assert_eq!(prompts(&sent(&rig)), [expected]);
    }
    // A target built with a prefixed name is not doubled either.
    let rig = rig(cx, Page::Session, Some(session_with(commands)), |_| {});
    pick(
        cx,
        &rig,
        PaletteTarget::SlashCommand {
            name: "/web".into(),
            input: CommandInput::None,
            blocked: None,
        },
    );
    assert_eq!(prompts(&sent(&rig)), ["/web"]);
}

// ---- the theme list (design D12)

use super::palette::PaletteMode;
use crate::theme::{ThemeId, palette};
use gpui_kit::{Modifiers, Rgba, VisualTestContext, point, px};

/// A theme of the catalogue by key.
fn id(key: &str) -> ThemeId {
    [true, false]
        .into_iter()
        .map(|dark| ThemeId::resolve(key, dark))
        .find(|id| *id.key() == *key)
        .unwrap_or_else(|| panic!("no theme {key}"))
}

/// Where the theme list shows `theme`: the dark group first.
fn row_of(theme: ThemeId) -> (usize, usize) {
    let dark = theme.dark();
    let row = ThemeId::of_appearance(dark)
        .iter()
        .position(|t| *t == theme)
        .expect("listed");
    (usize::from(!dark), row)
}

fn render(cx: &mut TestAppContext, rig: &Rig) {
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    cx.run_until_parked();
}

/// Change preferences and apply them, as the settings page does.
fn set_prefs(cx: &mut TestAppContext, rig: &Rig, change: impl FnOnce(&mut crate::store::Prefs)) {
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.store.update(cx, |s, cx| s.update_prefs(change, cx));
            app.apply_theme(window, cx);
        });
        window.render_frame(cx);
    })
    .unwrap();
}

/// Open the palette and pick "Select theme…".
fn open_themes(cx: &mut TestAppContext, rig: &Rig) {
    open_palette(cx, rig);
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.run_palette(PaletteTarget::SelectTheme, window, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    // The highlight is set after the list's first frame.
    render(cx, rig);
    render(cx, rig);
}

/// Move the highlight to `theme`, as the arrow keys do.
fn highlight(cx: &mut TestAppContext, rig: &Rig, theme: ThemeId) {
    let (section, row) = row_of(theme);
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.palette_ui.state.update(cx, |s, cx| {
                s.set_selected_index(
                    Some(IndexPath::default().section(section).row(row)),
                    window,
                    cx,
                )
            });
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    render(cx, rig);
}

fn shown(cx: &mut TestAppContext) -> ThemeId {
    cx.update(|cx| palette(cx).theme)
}

fn pref(cx: &mut TestAppContext, rig: &Rig) -> (Option<bool>, String, String, String) {
    rig.app.read_with(cx, |app, cx| {
        let p = &app.store.read(cx).prefs();
        (
            p.dark,
            p.theme_dark.clone(),
            p.theme_light.clone(),
            p.accent.clone(),
        )
    })
}

fn confirm(cx: &mut TestAppContext, rig: &Rig) {
    VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes("enter");
    cx.run_until_parked();
    render(cx, rig);
}

use gpui_kit::component::IndexPath;

#[gpui_kit::test]
fn select_theme_lists_both_appearances_and_marks_the_shown_one(cx: &mut TestAppContext) {
    let rig = rig(cx, Page::Start, None, |_| {});
    assert!(
        entry_labels(&groups(cx, &rig), "Actions")
            .iter()
            .any(|l| l == "Select theme…")
    );
    set_prefs(cx, &rig, |p| {
        p.dark = Some(true);
        p.theme_dark = "tokyo-night".into();
    });
    open_themes(cx, &rig);
    let all = groups(cx, &rig);
    assert_eq!(group_labels(&all), ["Dark themes", "Light themes"]);
    assert_eq!(entry_labels(&all, "Dark themes").len(), 33);
    assert_eq!(entry_labels(&all, "Light themes").len(), 17);
    let checked: Vec<String> = all
        .iter()
        .flat_map(|g| &g.entries)
        .filter(|e| e.checked)
        .map(|e| e.label.to_string())
        .collect();
    assert_eq!(checked, ["Tokyo Night"]);
    let selected = rig
        .app
        .read_with(cx, |app, cx| app.palette_ui.state.read(cx).selected_index())
        .expect("a row is highlighted");
    assert_eq!(
        (selected.section, selected.row),
        row_of(id("tokyo-night")),
        "Tokyo Night is highlighted"
    );
}

#[gpui_kit::test]
fn moving_the_highlight_previews_without_saving(cx: &mut TestAppContext) {
    let rig = rig(cx, Page::Start, None, |_| {});
    set_prefs(cx, &rig, |p| {
        p.dark = Some(true);
        p.theme_dark = "tokyo-night".into();
    });
    let before = pref(cx, &rig);
    open_themes(cx, &rig);
    assert_eq!(shown(cx), id("tokyo-night"));
    highlight(cx, &rig, id("catppuccin-mocha"));
    assert_eq!(shown(cx), id("catppuccin-mocha"), "previewed");
    assert_eq!(pref(cx, &rig), before, "nothing saved");
}

#[gpui_kit::test]
fn confirming_a_theme_of_the_shown_appearance_keeps_the_mode(cx: &mut TestAppContext) {
    // Dark mode, a dark theme.
    let rig_dark = rig(cx, Page::Start, None, |_| {});
    set_prefs(cx, &rig_dark, |p| p.dark = Some(true));
    open_themes(cx, &rig_dark);
    highlight(cx, &rig_dark, id("one-dark"));
    confirm(cx, &rig_dark);
    let (mode, dark, light, _) = pref(cx, &rig_dark);
    assert_eq!(
        (mode, dark.as_str(), light.as_str()),
        (Some(true), "one-dark", "")
    );
    assert_eq!(shown(cx), id("one-dark"));
    rig_dark.app.read_with(cx, |app, _| {
        assert!(!app.palette_ui.open);
        assert_eq!(app.palette_ui.mode, PaletteMode::Search);
    });

    // System mode: the theme of the desktop's appearance. The test
    // platform's desktop appearance is whatever the window reports.
    let rig_system = rig(cx, Page::Start, None, |_| {});
    set_prefs(cx, &rig_system, |p| p.dark = None);
    let desktop_dark = cx
        .update_window(rig_system.handle, |_, window, _| {
            matches!(
                window.appearance(),
                gpui_kit::WindowAppearance::Dark | gpui_kit::WindowAppearance::VibrantDark
            )
        })
        .unwrap();
    let key = if desktop_dark {
        "one-dark"
    } else {
        "one-light"
    };
    open_themes(cx, &rig_system);
    highlight(cx, &rig_system, id(key));
    confirm(cx, &rig_system);
    let (mode, dark, light, _) = pref(cx, &rig_system);
    assert_eq!(mode, None, "System stays System");
    // Saved as the theme of its appearance, and only that one.
    let (saved, other) = if desktop_dark {
        (dark, light)
    } else {
        (light, dark)
    };
    assert_eq!((saved.as_str(), other.as_str()), (key, ""));
    assert_eq!(shown(cx), id(key));
}

#[gpui_kit::test]
fn confirming_a_theme_of_the_other_appearance_switches_the_mode(cx: &mut TestAppContext) {
    let rig = rig(cx, Page::Start, None, |_| {});
    set_prefs(cx, &rig, |p| {
        p.dark = Some(true);
        p.theme_dark = "tokyo-night".into();
    });
    open_themes(cx, &rig);
    highlight(cx, &rig, id("solarized-light"));
    confirm(cx, &rig);
    let (mode, dark, light, _) = pref(cx, &rig);
    assert_eq!(mode, Some(false), "the mode follows the theme");
    assert_eq!(light, "solarized-light");
    assert_eq!(dark, "tokyo-night", "the dark theme is untouched");
    assert_eq!(shown(cx), id("solarized-light"));
}

#[gpui_kit::test]
fn closing_without_confirming_restores_the_theme(cx: &mut TestAppContext) {
    for closer in ["escape", "toggle", "scrim"] {
        let rig = rig(cx, Page::Start, None, |_| {});
        set_prefs(cx, &rig, |p| {
            p.dark = Some(true);
            p.theme_dark = "tokyo-night".into();
        });
        let before = pref(cx, &rig);
        open_themes(cx, &rig);
        highlight(cx, &rig, id("ayu-mirage"));
        assert_eq!(shown(cx), id("ayu-mirage"), "{closer}: previewed");
        match closer {
            "escape" => {
                VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes("escape")
            }
            "toggle" => cx
                .update_window(rig.handle, |_, window, cx| {
                    rig.app.update(cx, |app, cx| {
                        app.toggle_palette(super::Scope::Commands, window, cx)
                    })
                })
                .unwrap(),
            _ => VisualTestContext::from_window(rig.handle, cx)
                .simulate_click(point(px(8.), px(300.)), Modifiers::none()),
        }
        cx.run_until_parked();
        render(cx, &rig);
        assert_eq!(shown(cx), id("tokyo-night"), "{closer}: restored");
        assert_eq!(pref(cx, &rig), before, "{closer}: nothing saved");
        rig.app.read_with(cx, |app, _| {
            assert!(!app.palette_ui.open, "{closer}: closed");
            assert_eq!(app.palette_ui.mode, PaletteMode::Search, "{closer}");
        });
    }
}

#[gpui_kit::test]
fn typing_filters_the_theme_list(cx: &mut TestAppContext) {
    let rig = rig(cx, Page::Start, None, |_| {});
    set_prefs(cx, &rig, |p| {
        p.dark = Some(true);
        p.theme_dark = "tokyo-night".into();
    });
    open_themes(cx, &rig);
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.palette_ui
                .state
                .update(cx, |s, cx| s.set_query("gruv", window, cx))
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    render(cx, &rig);
    let found = rig.app.read_with(cx, |app, cx| {
        let query = app.palette_ui.state.read(cx).query(cx).to_string();
        filter_palette(app.palette_groups(cx), &query)
    });
    let labels: Vec<String> = found
        .iter()
        .flat_map(|g| &g.entries)
        .map(|e| e.label.to_string())
        .collect();
    assert_eq!(labels.len(), 5, "{labels:?}");
    assert!(
        labels.iter().all(|l| l.starts_with("Gruvbox")),
        "{labels:?}"
    );
    // The highlight moved to a Gruvbox row, and that theme is shown.
    assert!(
        shown(cx).label().starts_with("Gruvbox"),
        "{}",
        shown(cx).label()
    );
}

#[gpui_kit::test]
fn the_accent_choice_is_kept(cx: &mut TestAppContext) {
    let rig = rig(cx, Page::Start, None, |_| {});
    set_prefs(cx, &rig, |p| {
        p.dark = Some(true);
        p.accent = "blue".into();
    });
    let blue: gpui_kit::Hsla = gpui_kit::rgb(0x60a5fa).into();
    let is_blue = |cx: &mut TestAppContext| {
        let (a, b) = (
            Rgba::from(cx.update(|cx| palette(cx).accent)),
            Rgba::from(blue),
        );
        (a.r - b.r).abs() < 2e-3 && (a.g - b.g).abs() < 2e-3 && (a.b - b.b).abs() < 2e-3
    };
    assert!(is_blue(cx), "blue before");
    open_themes(cx, &rig);
    highlight(cx, &rig, id("gruvbox-dark"));
    assert_eq!(shown(cx), id("gruvbox-dark"));
    assert!(is_blue(cx), "blue while previewing");
    confirm(cx, &rig);
    assert!(is_blue(cx), "blue after confirming");
    assert_eq!(pref(cx, &rig).3, "blue");
}

// ---- scopes: `command-palette` and the `slash-commands` delta ----

use super::{Scope, scope_of};
use crate::session::open::SessionKey;
use crate::store::SessionSummary;

#[test]
fn scope_of_cases() {
    let cases = [
        ("", Scope::Sessions, ""),
        ("foo", Scope::Sessions, "foo"),
        (">", Scope::Commands, ""),
        (">foo", Scope::Commands, "foo"),
        (" > foo", Scope::Commands, "foo"),
        ("/", Scope::Slash, ""),
        ("/foo", Scope::Slash, "foo"),
        ("> /foo", Scope::Slash, "foo"),
        (">/", Scope::Slash, ""),
        ("a>b", Scope::Sessions, "a>b"),
        ("a/b", Scope::Sessions, "a/b"),
    ];
    for (query, scope, text) in cases {
        assert_eq!(scope_of(query), (scope, text), "{query:?}");
    }
}

/// A top-level, open session of "test-agent" in `/work/<ws>`.
fn summary(id: &str, title: &str, ws: &str, updated: &str) -> SessionSummary {
    SessionSummary {
        agent_id: "test-agent".into(),
        id: id.into(),
        cwd: format!("/work/{ws}"),
        title: title.into(),
        updated_at: updated.into(),
        phase: "idle".into(),
        root: true,
        open: true,
        lifecycle_known: true,
        ..Default::default()
    }
}

/// A rig with the key bindings and `sessions` listed by "test-agent".
fn rig_with(
    cx: &mut TestAppContext,
    page: Page,
    view: Option<SessionView>,
    sessions: Vec<SessionSummary>,
) -> Rig {
    cx.update(super::bind_keys);
    rig(cx, page, view, |store| {
        store.runtime_mut_for_test("test-agent").catalog.sessions = sessions;
    })
}

/// Press the palette shortcut of the platform: Cmd/Ctrl+P, with Shift
/// for the command scope.
fn press_shortcut(cx: &mut TestAppContext, rig: &Rig, commands: bool) {
    let main = if cx.update(|cx| cx.platform_info().is_mac()) {
        "cmd"
    } else {
        "ctrl"
    };
    let keys = if commands {
        format!("{main}-shift-p")
    } else {
        format!("{main}-p")
    };
    VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(&keys);
    cx.run_until_parked();
    render(cx, rig);
}

fn type_text(cx: &mut TestAppContext, rig: &Rig, text: &str) {
    VisualTestContext::from_window(rig.handle, cx).simulate_input(text);
    cx.run_until_parked();
    render(cx, rig);
}

fn keys(cx: &mut TestAppContext, rig: &Rig, keys: &str) {
    VisualTestContext::from_window(rig.handle, cx).simulate_keystrokes(keys);
    cx.run_until_parked();
    render(cx, rig);
}

#[gpui_kit::test]
fn paging_sessions_keeps_search_and_respects_the_palette(cx: &mut TestAppContext) {
    let sessions = (0..40)
        .map(|i| summary(&i.to_string(), "Survey", &format!("site{i}"), ""))
        .collect();
    let rig = rig_with(cx, Page::Sessions, None, sessions);
    let (list, query) = rig.app.read_with(cx, |app, _| {
        (app.sessions.list.state.clone(), app.sessions.query.clone())
    });
    cx.update_window(rig.handle, |_, window, cx| {
        query.update(cx, |input, cx| input.focus(window, cx));
    })
    .unwrap();
    type_text(cx, &rig, "Survey");
    let top = list.logical_scroll_top();
    keys(cx, &rig, "shift-pagedown pageup");
    assert_eq!(list.logical_scroll_top(), top);
    keys(cx, &rig, "pagedown");
    let page = list.logical_scroll_top();
    assert!(page.item_ix > top.item_ix);
    press_shortcut(cx, &rig, false);
    keys(cx, &rig, "pagedown");
    assert!(is_open(cx, &rig));
    assert_eq!(list.logical_scroll_top(), page);
    keys(cx, &rig, "escape pageup");
    assert_eq!(list.logical_scroll_top(), top);
    assert_eq!(query.read_with(cx, |input, _| input.value()), "Survey");
}

#[gpui_kit::test]
fn paging_a_short_list_stays_at_the_top(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![summary("one", "Survey", "site", "")],
    );
    let list = rig
        .app
        .read_with(cx, |app, _| app.sessions.list.state.clone());
    let top = list.logical_scroll_top();
    keys(cx, &rig, "pagedown");
    assert_eq!(list.logical_scroll_top(), top);
    focus_shell(cx, &rig);
    keys(cx, &rig, "end");
    assert_eq!(list.logical_scroll_top(), top);
    keys(cx, &rig, "home");
    assert_eq!(list.logical_scroll_top(), top);
    assert!(main_session(cx, &rig).is_none());
}

fn focus_shell(cx: &mut TestAppContext, rig: &Rig) {
    let focus = rig.app.read_with(cx, |app, _| app.app_focus.clone());
    cx.update_window(rig.handle, |_, window, cx| focus.focus(window, cx))
        .unwrap();
    render(cx, rig);
}

#[gpui_kit::test]
fn home_end_sessions_leave_search_and_palette_alone(cx: &mut TestAppContext) {
    let sessions = (0..40)
        .map(|i| summary(&i.to_string(), "Survey", &format!("site{i}"), ""))
        .collect();
    let rig = rig_with(cx, Page::Sessions, None, sessions);
    let (list, query) = rig.app.read_with(cx, |app, _| {
        (app.sessions.list.state.clone(), app.sessions.query.clone())
    });
    cx.update_window(rig.handle, |_, window, cx| {
        query.update(cx, |input, cx| input.focus(window, cx));
    })
    .unwrap();
    type_text(cx, &rig, "Survey");
    let top = list.logical_scroll_top();
    keys(cx, &rig, "home");
    assert_eq!(query.read_with(cx, |s, _| s.cursor_position().character), 0);
    keys(cx, &rig, "end");
    assert_eq!(query.read_with(cx, |s, _| s.cursor_position().character), 6);
    assert_eq!(list.logical_scroll_top(), top);
    focus_shell(cx, &rig);
    keys(cx, &rig, "shift-end ctrl-end alt-end cmd-end");
    assert_eq!(list.logical_scroll_top(), top);
    keys(cx, &rig, "end");
    let bottom = list.logical_scroll_top();
    assert!(bottom.item_ix > top.item_ix);
    press_shortcut(cx, &rig, false);
    keys(cx, &rig, "home");
    assert!(is_open(cx, &rig));
    assert_eq!(list.logical_scroll_top(), bottom);
    keys(cx, &rig, "escape");
    focus_shell(cx, &rig);
    keys(cx, &rig, "home");
    assert_eq!(list.logical_scroll_top(), top);
    assert_eq!(query.read_with(cx, |s, _| s.value()), "Survey");
    assert!(main_session(cx, &rig).is_none());
}

#[gpui_kit::test]
fn home_end_transcript_leave_editor_and_control_following(cx: &mut TestAppContext) {
    let mut view = running_session(json!([]));
    let chunk = |text: &str| {
        json!({"sessionUpdate":"agent_message_chunk", "messageId":"last",
        "content":{"type":"text", "text":text}})
    };
    view.apply(&chunk(&"A paragraph.\n\n".repeat(100)));
    let rig = rig_with(cx, Page::Session, Some(view), vec![]);
    let pane = rig.app.read_with(cx, |app, _| app.pane.clone());
    cx.update_window(rig.handle, |_, window, cx| {
        pane.update(cx, |pane, cx| pane.focus_composer(window, cx));
    })
    .unwrap();
    let (list, session, prompt) = pane.read_with(cx, |p, _| {
        (
            p.transcript.list.clone(),
            p.session().cloned().unwrap(),
            p.composer.prompt.clone(),
        )
    });
    for (text, line, selected) in [
        ("", 0, ""),
        ("draft", 0, "draft"),
        ("\nsecond", 1, "second"),
    ] {
        if !text.is_empty() {
            type_text(cx, &rig, text);
        }
        keys(cx, &rig, "home");
        assert_eq!(prompt_value(cx, &rig).1, (line, 0));
        assert!(list.is_following_tail());
        keys(cx, &rig, "shift-end");
        assert_eq!(prompt.read_with(cx, |p, _| p.selected_value()), selected);
        keys(cx, &rig, "end");
        assert_eq!(prompt_value(cx, &rig).1, (line, selected.len() as u32));
        assert!(prompt_focused(cx, &rig));
    }
    let draft = prompt_value(cx, &rig);
    focus_shell(cx, &rig);
    keys(cx, &rig, "shift-home ctrl-home alt-home cmd-home");
    assert!(list.is_following_tail());
    keys(cx, &rig, "home");
    assert!(!list.is_following_tail());
    assert_eq!(list.logical_scroll_top(), gpui_kit::ListOffset::default());
    session.update(cx, |open, cx| {
        open.view.apply(&chunk("More text.\n\n"));
        cx.notify();
    });
    render(cx, &rig);
    assert_eq!(list.logical_scroll_top(), gpui_kit::ListOffset::default());
    keys(cx, &rig, "end");
    assert!(list.is_following_tail());
    assert_eq!(prompt_value(cx, &rig), draft);
    assert!(!prompt_focused(cx, &rig));
}

#[gpui_kit::test]
fn paging_a_streaming_reply_keeps_the_draft_and_resumes_at_the_end(cx: &mut TestAppContext) {
    let mut view = running_session(json!([]));
    let chunk = |text: &str| {
        json!({"sessionUpdate":"agent_message_chunk", "messageId":"last",
        "content":{"type":"text", "text":text}})
    };
    view.apply(&chunk(&"A paragraph.\n\n".repeat(100)));
    let rig = rig_with(cx, Page::Session, Some(view), vec![]);
    let pane = rig.app.read_with(cx, |app, _| app.pane.clone());
    cx.update_window(rig.handle, |_, window, cx| {
        pane.update(cx, |pane, cx| pane.focus_composer(window, cx));
    })
    .unwrap();
    type_text(cx, &rig, "my draft");
    keys(cx, &rig, "left");
    let draft = prompt_value(cx, &rig);
    let (list, session) = pane.read_with(cx, |pane, _| {
        (
            pane.transcript.list.clone(),
            pane.session().cloned().unwrap(),
        )
    });
    assert!(list.is_following_tail());
    keys(cx, &rig, "pageup");
    assert!(!list.is_following_tail());
    let reading = list.logical_scroll_top();
    session.update(cx, |open, cx| {
        open.view.apply(&chunk("More text.\n\n"));
        cx.notify();
    });
    render(cx, &rig);
    assert_eq!(list.logical_scroll_top(), reading);
    keys(cx, &rig, "pageup");
    assert!(list.logical_scroll_top().offset_in_item < reading.offset_in_item);
    for _ in 0..3 {
        keys(cx, &rig, "pagedown");
    }
    assert!(list.is_following_tail());
    assert!(prompt_focused(cx, &rig));
    assert_eq!(prompt_value(cx, &rig), draft);
    type_text(cx, &rig, "\nsecond line");
    keys(cx, &rig, "pageup");
    assert!(list.is_following_tail());
}

fn query_of(cx: &mut TestAppContext, rig: &Rig) -> String {
    rig.app.read_with(cx, |app, cx| {
        app.palette_ui.state.read(cx).query(cx).to_string()
    })
}

fn is_open(cx: &mut TestAppContext, rig: &Rig) -> bool {
    rig.app.read_with(cx, |app, _| app.palette_ui.open)
}

/// The groups the open palette shows for its search.
fn shown_groups(cx: &mut TestAppContext, rig: &Rig) -> Vec<PaletteGroup> {
    rig.app.read_with(cx, |app, cx| {
        let query = app.palette_ui.state.read(cx).query(cx).to_string();
        app.scoped_groups(&query, cx)
    })
}

/// Every shown row's label, group by group.
fn shown_labels(cx: &mut TestAppContext, rig: &Rig) -> Vec<String> {
    shown_groups(cx, rig)
        .iter()
        .flat_map(|g| g.entries.iter().map(|e| e.label.to_string()))
        .collect()
}

/// Label of the highlighted row.
fn highlighted_label(cx: &mut TestAppContext, rig: &Rig) -> Option<String> {
    let ix = rig
        .app
        .read_with(cx, |app, cx| app.palette_ui.state.read(cx).selected_index())?;
    shown_groups(cx, rig)
        .get(ix.section)?
        .entries
        .get(ix.row)
        .map(|e| e.label.to_string())
}

fn drawn_rows(cx: &mut TestAppContext, rig: &Rig) -> usize {
    rig.app
        .read_with(cx, |app, cx| app.palette_ui.state.read(cx).matched_count())
}

fn selector_shown(cx: &mut TestAppContext, rig: &Rig, selector: &'static str) -> bool {
    VisualTestContext::from_window(rig.handle, cx)
        .debug_bounds(selector)
        .is_some()
}

/// The empty-state line the footer shows (`palette-empty`).
fn empty_text(cx: &mut TestAppContext, rig: &Rig) -> Option<&'static str> {
    rig.app.read_with(cx, |app, cx| {
        let query = app.palette_ui.state.read(cx).query(cx).to_string();
        let (scope, text) = scope_of(&query);
        let has_rows = !app.scoped_groups(&query, cx).is_empty();
        app.empty_line(scope, text, has_rows, cx)
    })
}

fn main_session(cx: &mut TestAppContext, rig: &Rig) -> Option<SessionKey> {
    rig.app.read_with(cx, |app, cx| app.main_key(cx))
}

/// Show `id` in the main window, as the sidebar or the palette does.
fn show(cx: &mut TestAppContext, rig: &Rig, id: &str) {
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.open_session("test-agent", id, "/work/w", id, cx)
        });
        window.render_frame(cx);
    })
    .unwrap();
    cx.run_until_parked();
    render(cx, rig);
}

fn go_to(cx: &mut TestAppContext, rig: &Rig, page: Page) {
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| app.go(page, cx));
        window.render_frame(cx);
    })
    .unwrap();
    render(cx, rig);
}

fn is_session_group(groups: &[PaletteGroup]) -> bool {
    groups.iter().all(|g| g.label == "Sessions")
        && groups
            .iter()
            .flat_map(|g| &g.entries)
            .all(|e| matches!(e.target, PaletteTarget::Session(_)))
}

#[gpui_kit::test]
fn open_the_session_scope(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Start,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    assert!(is_open(cx, &rig));
    assert_eq!(query_of(cx, &rig), "");
    let groups = shown_groups(cx, &rig);
    assert_eq!(group_labels(&groups), ["Sessions"]);
    assert!(is_session_group(&groups));
    assert_eq!(drawn_rows(cx, &rig), 1);
}

#[gpui_kit::test]
fn open_the_command_scope(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Start,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, true);
    assert!(is_open(cx, &rig));
    assert_eq!(query_of(cx, &rig), ">");
    assert_eq!(group_labels(&shown_groups(cx, &rig)), ["Actions", "Go to"]);
    // The cursor is after the `>` with nothing selected: typing goes
    // after it (task 1.3).
    type_text(cx, &rig, "side");
    assert_eq!(query_of(cx, &rig), ">side");
}

#[gpui_kit::test]
fn same_shortcut_closes_the_palette(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        Vec::new(),
    );
    press_shortcut(cx, &rig, true);
    assert!(is_open(cx, &rig));
    assert!(!prompt_focused(cx, &rig));
    press_shortcut(cx, &rig, true);
    assert!(!is_open(cx, &rig));
    assert!(prompt_focused(cx, &rig), "the composer has the keyboard");
    // The session shortcut closes its own scope too.
    press_shortcut(cx, &rig, false);
    assert!(is_open(cx, &rig));
    press_shortcut(cx, &rig, false);
    assert!(!is_open(cx, &rig));
    assert!(prompt_focused(cx, &rig));
}

#[gpui_kit::test]
fn other_shortcut_switches_the_scope(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Start,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, true);
    type_text(cx, &rig, "side");
    assert_eq!(query_of(cx, &rig), ">side");
    press_shortcut(cx, &rig, false);
    assert!(is_open(cx, &rig), "the palette stays open");
    assert_eq!(query_of(cx, &rig), "");
    assert!(is_session_group(&shown_groups(cx, &rig)));
    // And back: the command scope with only its prefix.
    press_shortcut(cx, &rig, true);
    assert!(is_open(cx, &rig));
    assert_eq!(query_of(cx, &rig), ">");
}

#[gpui_kit::test]
fn shortcut_closes_the_theme_list(cx: &mut TestAppContext) {
    for commands in [false, true] {
        let rig = rig_with(cx, Page::Start, None, Vec::new());
        set_prefs(cx, &rig, |p| {
            p.dark = Some(true);
            p.theme_dark = "tokyo-night".into();
        });
        open_themes(cx, &rig);
        highlight(cx, &rig, id("ayu-mirage"));
        assert_eq!(shown(cx), id("ayu-mirage"), "previewed");
        press_shortcut(cx, &rig, commands);
        assert!(!is_open(cx, &rig), "commands={commands}: closed");
        assert_eq!(shown(cx), id("tokyo-night"), "commands={commands}");
    }
}

#[gpui_kit::test]
fn typing_the_command_prefix(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Start,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    assert!(is_session_group(&shown_groups(cx, &rig)));
    type_text(cx, &rig, ">");
    let groups = shown_groups(cx, &rig);
    assert_eq!(group_labels(&groups), ["Actions", "Go to"]);
    assert!(!entry_labels(&groups, "Actions").is_empty());
}

#[gpui_kit::test]
fn deleting_the_prefix_returns_to_sessions(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Start,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, true);
    assert_eq!(group_labels(&shown_groups(cx, &rig)), ["Actions", "Go to"]);
    keys(cx, &rig, "backspace");
    assert_eq!(query_of(cx, &rig), "");
    assert!(is_session_group(&shown_groups(cx, &rig)));
    assert_eq!(shown_labels(cx, &rig), ["Alpha"]);
}

#[gpui_kit::test]
fn slash_after_the_command_prefix(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        vec![summary("a", "compact notes", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, true);
    type_text(cx, &rig, " /comp");
    assert_eq!(query_of(cx, &rig), "> /comp");
    let groups = shown_groups(cx, &rig);
    assert_eq!(group_labels(&groups), ["Slash commands"]);
    assert_eq!(entry_labels(&groups, "Slash commands")[0], "compact");
}

#[gpui_kit::test]
fn the_prefix_is_not_matched(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Start,
        None,
        vec![summary("a", "A > B comparison", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, ">sidebar");
    let groups = shown_groups(cx, &rig);
    assert_eq!(group_labels(&groups)[0], "Actions");
    assert_eq!(groups[0].entries[0].label.as_ref(), "Toggle sidebar");
    assert!(!group_labels(&groups).contains(&"Sessions"));
}

#[gpui_kit::test]
fn a_session_title_does_not_hide_a_command(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        vec![summary(
            "a",
            "create worktree for the parser",
            "w",
            "2026-01-01",
        )],
    );
    press_shortcut(cx, &rig, true);
    type_text(cx, &rig, "worktree create");
    let groups = shown_groups(cx, &rig);
    assert_eq!(groups[0].entries[0].label.as_ref(), "worktree create…");
    assert!(!group_labels(&groups).contains(&"Sessions"));
}

#[gpui_kit::test]
fn a_session_never_outranks_a_command(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        vec![summary("a", "compact the journal", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, true);
    type_text(cx, &rig, "compact");
    let groups = shown_groups(cx, &rig);
    assert_eq!(group_labels(&groups)[0], "Slash commands");
    assert_eq!(groups[0].entries[0].label.as_ref(), "compact");
    assert!(!group_labels(&groups).contains(&"Sessions"));
}

#[gpui_kit::test]
fn command_scope_with_no_search(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, true);
    assert_eq!(
        group_labels(&shown_groups(cx, &rig)),
        ["Actions", "Slash commands", "Go to"]
    );
}

#[gpui_kit::test]
fn slash_scope_lists_commands_only(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "/");
    let groups = shown_groups(cx, &rig);
    assert_eq!(group_labels(&groups), ["Slash commands"]);
    let labels = shown_labels(cx, &rig);
    assert!(labels.contains(&"compact".to_string()));
    assert!(!labels.contains(&"New session".to_string()));
    assert!(!labels.contains(&"Agents".to_string()));
    assert!(!labels.contains(&"Alpha".to_string()));
}

#[gpui_kit::test]
fn subcommand_found_by_its_words(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Session,
        Some(session_with(worktree_commands())),
        vec![summary("a", "create worktree", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "/worktree cre");
    assert_eq!(
        highlighted_label(cx, &rig).as_deref(),
        Some("worktree create…")
    );
    keys(cx, &rig, "enter");
    assert!(!is_open(cx, &rig), "the palette closes");
    assert_eq!(prompt_value(cx, &rig).0, "/worktree create ");
    assert!(prompt_focused(cx, &rig));
}

#[gpui_kit::test]
fn palette_rows_are_built_once_per_frame(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    open_palette(cx, &rig);
    render(cx, &rig);
    let builds = || super::PALETTE_BUILDS.with(|n| n.get());
    // One frame builds the rows once.
    let before = builds();
    cx.update_window(rig.handle, |_, window, cx| window.render_frame(cx))
        .unwrap();
    assert_eq!(builds(), before + 1, "one build per frame");
    // One keystroke, then Tab: Tab and the theme preview read the rows
    // of the last frame and build nothing.
    type_text(cx, &rig, "c");
    let typed = builds();
    assert!(typed > before);
    rig.app.update(cx, |app, cx| {
        let _ = app.highlighted_target(cx);
        app.sync_theme_preview(cx);
    });
    assert_eq!(builds(), typed, "no build outside a frame");
    press_tab(cx, &rig);
    assert!(builds() <= typed + 2, "Tab costs at most its frames");
}

#[gpui_kit::test]
fn slash_scope_without_a_session(cx: &mut TestAppContext) {
    let rig = rig_with(cx, Page::Start, None, Vec::new());
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "/");
    assert_eq!(
        empty_text(cx, &rig),
        Some("Slash commands need an open session.")
    );
    assert!(selector_shown(cx, &rig, "palette-empty"));
    assert_eq!(drawn_rows(cx, &rig), 0);
}

#[gpui_kit::test]
fn slash_scope_with_a_session_without_commands(cx: &mut TestAppContext) {
    let rig = rig_with(cx, Page::Session, Some(session_with(json!([]))), Vec::new());
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "/");
    assert_eq!(empty_text(cx, &rig), Some("This session has no commands."));
    assert!(selector_shown(cx, &rig, "palette-empty"));
    assert_eq!(drawn_rows(cx, &rig), 0);
}

/// The session page before its session is open (a launch in progress):
/// there is no session to have commands.
#[gpui_kit::test]
fn slash_scope_while_a_session_launches(cx: &mut TestAppContext) {
    let rig = rig_with(cx, Page::Session, None, Vec::new());
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "/");
    assert_eq!(
        empty_text(cx, &rig),
        Some("Slash commands need an open session.")
    );
}

// ---- the session scope ----

#[gpui_kit::test]
fn sessions_only(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        vec![
            summary("a", "Alpha", "w", "2026-01-01"),
            summary("b", "Beta", "w", "2026-01-02"),
        ],
    );
    press_shortcut(cx, &rig, false);
    assert!(is_session_group(&shown_groups(cx, &rig)));
    let labels = shown_labels(cx, &rig);
    assert!(!labels.contains(&"New session".to_string()));
    assert!(!labels.contains(&"compact".to_string()));
    assert_eq!(drawn_rows(cx, &rig), labels.len());
}

#[gpui_kit::test]
fn session_outside_the_sidebar_is_listed(cx: &mut TestAppContext) {
    // The sidebar lists pinned and open sessions; a resolved one is not
    // among them.
    let mut resolved = summary("a", "Quarterly roadmap", "w", "2026-01-01");
    resolved.open = false;
    resolved.resolved = true;
    let rig = rig_with(cx, Page::Start, None, vec![resolved]);
    let in_sidebar = rig
        .app
        .read_with(cx, |app, cx| app.sidebar_sessions(cx).len());
    assert_eq!(in_sidebar, 0, "the sidebar does not show it");
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "roadm");
    assert_eq!(shown_labels(cx, &rig), ["Quarterly roadmap"]);
}

#[gpui_kit::test]
fn archived_session_is_marked(cx: &mut TestAppContext) {
    let mut old = summary("a", "Old spike", "w", "2026-01-01");
    old.open = false;
    old.archived = true;
    let mut done = summary("b", "Done spike", "w", "2026-01-02");
    done.open = false;
    done.resolved = true;
    let rig = rig_with(cx, Page::Start, None, vec![old, done]);
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "spike");
    let groups = shown_groups(cx, &rig);
    let mark = |title: &str| {
        groups[0]
            .entries
            .iter()
            .find(|e| e.label.as_ref() == title)
            .and_then(|e| e.mark.clone())
            .map(|m| m.to_string())
    };
    assert_eq!(mark("Old spike").as_deref(), Some("Archived"));
    assert_eq!(mark("Done spike").as_deref(), Some("Resolved"));
    assert!(groups[0].entries.iter().all(|e| !e.dim), "rows open");
}

#[gpui_kit::test]
fn a_running_session_shows_the_sidebars_spinner(cx: &mut TestAppContext) {
    let mut busy = summary("a", "Busy spike", "w", "2026-01-02");
    busy.phase = "running".into();
    let idle = summary("b", "Idle spike", "w", "2026-01-01");
    let rig = rig_with(cx, Page::Start, None, vec![busy, idle]);
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "spike");
    let groups = shown_groups(cx, &rig);
    let busy_of = |title: &str| {
        groups[0]
            .entries
            .iter()
            .find(|e| e.label.as_ref() == title)
            .map(|e| e.busy.is_some())
    };
    assert_eq!(busy_of("Busy spike"), Some(true));
    assert_eq!(busy_of("Idle spike"), Some(false));
}

#[gpui_kit::test]
fn agent_named_with_two_agents(cx: &mut TestAppContext) {
    cx.update(super::bind_keys);
    let rig = rig(cx, Page::Start, None, |store| {
        store.runtime_mut_for_test("test-agent").catalog.sessions =
            vec![summary("a", "First", "querymt", "2026-01-01")];
        store.configs_mut().push(crate::store::AgentConfig {
            id: "second".into(),
            name: "Second agent".into(),
            endpoint: crate::store::Endpoint::Process {
                command: String::new(),
            },
            auto_start: false,
            host_managed: false,
        });
        let rt = store.runtime_mut_for_test("second");
        rt.connection.state = crate::store::ConnState::Connected;
        let mut other = summary("b", "Second", "querymt", "2026-01-02");
        other.agent_id = "second".into();
        rt.catalog.sessions = vec![other];
    });
    press_shortcut(cx, &rig, false);
    let groups = shown_groups(cx, &rig);
    let described: Vec<String> = groups[0]
        .entries
        .iter()
        .map(|e| e.description.clone().unwrap().to_string())
        .collect();
    assert_eq!(described.len(), 2);
    assert!(described.contains(&"querymt · Test agent".to_string()));
    assert!(described.contains(&"querymt · Second agent".to_string()));
}

/// With one agent the description is the workspace alone.
#[gpui_kit::test]
fn one_agent_is_not_named(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Start,
        None,
        vec![summary("a", "First", "querymt", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    let entry = &shown_groups(cx, &rig)[0].entries[0];
    assert_eq!(entry.description.as_deref(), Some("querymt"));
}

#[gpui_kit::test]
fn most_recently_shown_first(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![
            summary("a", "Alpha", "w", "2026-01-01"),
            summary("b", "Beta", "w", "2026-01-02"),
            summary("c", "Gamma", "w", "2026-01-03"),
        ],
    );
    show(cx, &rig, "a");
    show(cx, &rig, "b");
    show(cx, &rig, "a");
    go_to(cx, &rig, Page::Sessions);
    press_shortcut(cx, &rig, false);
    let labels = shown_labels(cx, &rig);
    assert_eq!(&labels[..2], ["Alpha", "Beta"], "{labels:?}");
    assert_eq!(labels[2], "Gamma");
}

#[gpui_kit::test]
fn order_after_a_restart(cx: &mut TestAppContext) {
    cx.update(super::bind_keys);
    let rig = rig(cx, Page::Sessions, None, |store| {
        store.runtime_mut_for_test("test-agent").catalog.sessions = vec![
            summary("a", "Alpha", "w", "2026-01-04"),
            summary("b", "Beta", "w", "2026-01-03"),
            summary("c", "Gamma", "w", "2026-01-02"),
            summary("d", "Delta", "w", "2026-01-01"),
        ];
        store.prefs_mut().recent_sessions = vec![
            ("test-agent".into(), "c".into()),
            ("test-agent".into(), "d".into()),
        ];
    });
    press_shortcut(cx, &rig, false);
    assert_eq!(
        shown_labels(cx, &rig),
        ["Gamma", "Delta", "Alpha", "Beta"],
        "recent list first, then the last update"
    );
}

#[gpui_kit::test]
fn open_sessions_precede_archived_ones(cx: &mut TestAppContext) {
    let mut archived = summary("a", "Alpha", "w", "2026-01-09");
    archived.open = false;
    archived.archived = true;
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![archived, summary("b", "Beta", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    assert_eq!(shown_labels(cx, &rig), ["Beta", "Alpha"]);
}

#[gpui_kit::test]
fn more_sessions_than_rows(cx: &mut TestAppContext) {
    let sessions = (0..80)
        .map(|i| {
            summary(
                &format!("s{i:02}"),
                &format!("Task number{i:02}"),
                "w",
                &format!("2026-02-{:02}", 80 - i),
            )
        })
        .collect();
    let rig = rig_with(cx, Page::Sessions, None, sessions);
    press_shortcut(cx, &rig, false);
    assert_eq!(shown_labels(cx, &rig).len(), 50);
    // The oldest session is not among them, and a search finds it.
    assert!(!shown_labels(cx, &rig).contains(&"Task number79".to_string()));
    type_text(cx, &rig, "number79");
    assert_eq!(shown_labels(cx, &rig)[0], "Task number79");
}

#[gpui_kit::test]
fn title_before_workspace(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![
            summary("a", "Landing page", "mesh", "2026-01-09"),
            summary("b", "Fix the mesh relay", "website", "2026-01-01"),
        ],
    );
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "mesh");
    assert_eq!(
        shown_labels(cx, &rig),
        ["Fix the mesh relay", "Landing page"]
    );
}

#[gpui_kit::test]
fn equal_matches_keep_the_recent_order(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![
            summary("a", "Review A", "w", "2026-01-09"),
            summary("b", "Review B", "w", "2026-01-01"),
        ],
    );
    show(cx, &rig, "b");
    go_to(cx, &rig, Page::Sessions);
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "review");
    assert_eq!(shown_labels(cx, &rig), ["Review B", "Review A"]);
}

#[gpui_kit::test]
fn no_session_matches(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "zzzqqq");
    assert_eq!(drawn_rows(cx, &rig), 0);
    let line = empty_text(cx, &rig).expect("an empty-state line");
    assert!(line.contains("No session matches") && line.contains('>'));
    assert!(selector_shown(cx, &rig, "palette-empty"));
}

#[gpui_kit::test]
fn return_to_the_previous_session(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![
            summary("a", "Alpha", "w", "2026-01-01"),
            summary("b", "Beta", "w", "2026-01-02"),
        ],
    );
    show(cx, &rig, "a");
    show(cx, &rig, "b");
    assert_eq!(
        main_session(cx, &rig),
        Some(SessionKey::new("test-agent", "b"))
    );
    press_shortcut(cx, &rig, false);
    assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Alpha"));
    keys(cx, &rig, "enter");
    assert!(!is_open(cx, &rig));
    assert_eq!(
        main_session(cx, &rig),
        Some(SessionKey::new("test-agent", "a"))
    );
}

#[gpui_kit::test]
fn no_session_shown(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![
            summary("a", "Alpha", "w", "2026-01-01"),
            summary("b", "Beta", "w", "2026-01-02"),
        ],
    );
    show(cx, &rig, "b");
    go_to(cx, &rig, Page::Start);
    press_shortcut(cx, &rig, false);
    assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Beta"));
}

#[gpui_kit::test]
fn only_the_shown_session(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    show(cx, &rig, "a");
    press_shortcut(cx, &rig, false);
    assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Alpha"));
}

/// A session-row highlight not drawn yet does not carry over when the
/// search leaves the empty session scope before the next frame.
#[gpui_kit::test]
fn a_pending_session_highlight_does_not_carry_over(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    cx.update_window(rig.handle, |_, window, cx| {
        rig.app.update(cx, |app, cx| {
            app.set_palette_query("", window, cx);
            assert!(
                app.palette_ui.highlight.is_some(),
                "set for the empty scope"
            );
            app.set_palette_query(">", window, cx);
            assert_eq!(app.palette_ui.highlight, None, "dropped on leaving it");
        });
    })
    .unwrap();
}

#[gpui_kit::test]
fn a_search_highlights_the_first_row(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![
            summary("a", "Review one", "w", "2026-01-01"),
            summary("b", "Review two", "w", "2026-01-02"),
        ],
    );
    show(cx, &rig, "b");
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "review");
    assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Review two"));
}

#[gpui_kit::test]
fn hint_in_the_session_scope(cx: &mut TestAppContext) {
    let rig = rig_with(cx, Page::Start, None, Vec::new());
    press_shortcut(cx, &rig, false);
    assert_eq!(
        super::placeholder(false, Scope::Sessions),
        "Search sessions…"
    );
    assert!(selector_shown(cx, &rig, "palette-scope-hint"));
}

#[gpui_kit::test]
fn hint_line_follows_the_scope(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Start,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    assert!(selector_shown(cx, &rig, "palette-scope-hint"));
    type_text(cx, &rig, ">");
    assert!(!selector_shown(cx, &rig, "palette-scope-hint"));
    keys(cx, &rig, "backspace");
    assert!(selector_shown(cx, &rig, "palette-scope-hint"));
    // The placeholder names what each scope searches.
    for (scope, text) in [
        (Scope::Sessions, "Search sessions…"),
        (Scope::Commands, "Search actions, commands and pages…"),
        (Scope::Slash, "Search slash commands…"),
    ] {
        assert_eq!(super::placeholder(false, scope), text);
    }
}

#[gpui_kit::test]
fn pick_a_session_with_enter(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![summary("a", "Alpha", "w", "2026-01-01")],
    );
    press_shortcut(cx, &rig, false);
    assert_eq!(highlighted_label(cx, &rig).as_deref(), Some("Alpha"));
    keys(cx, &rig, "enter");
    assert!(!is_open(cx, &rig));
    assert_eq!(
        main_session(cx, &rig),
        Some(SessionKey::new("test-agent", "a"))
    );
}

#[gpui_kit::test]
fn tab_on_a_session_row(cx: &mut TestAppContext) {
    let rig = rig_with(
        cx,
        Page::Sessions,
        None,
        vec![
            summary("a", "Alpha", "w", "2026-01-02"),
            summary("b", "Beta", "w", "2026-01-01"),
        ],
    );
    press_shortcut(cx, &rig, false);
    keys(cx, &rig, "down");
    let before = highlighted_label(cx, &rig);
    assert_eq!(before.as_deref(), Some("Beta"));
    press_tab(cx, &rig);
    assert!(is_open(cx, &rig));
    assert_eq!(highlighted_label(cx, &rig), before);
    assert!(!prompt_focused(cx, &rig), "the search field keeps focus");
}

/// Task 3.6: one build and filter of the session scope for a
/// three-word search over 5,000 sessions. Run with `--run-ignored only`
/// (in a release build for the 4 ms budget).
#[gpui_kit::test]
#[ignore = "timing"]
fn session_scope_with_5000_sessions(cx: &mut TestAppContext) {
    let sessions = (0..5000)
        .map(|i| {
            summary(
                &format!("s{i}"),
                &format!("Refactor the parser module number {i}"),
                &format!("project{}", i % 40),
                &format!("2026-01-{:02}", i % 28 + 1),
            )
        })
        .collect();
    let rig = rig_with(cx, Page::Sessions, None, sessions);
    press_shortcut(cx, &rig, false);
    type_text(cx, &rig, "refactor parser 4999");
    let runs = 20;
    let started = std::time::Instant::now();
    for _ in 0..runs {
        rig.app.read_with(cx, |app, cx| {
            let query = app.palette_ui.state.read(cx).query(cx).to_string();
            std::hint::black_box(app.scoped_groups(&query, cx));
        });
    }
    let per_build = started.elapsed() / runs;
    println!("session scope, 5000 sessions, 3 words: {per_build:?} per build and filter");
}

#[gpui_kit::test]
fn join_mesh_opens_from_any_page(cx: &mut TestAppContext) {
    let r = rig(cx, Page::Sessions, None, |_| {});
    let all = groups(cx, &r);
    assert!(entry_labels(&all, "Actions").contains(&"Join mesh\u{2026}".to_string()));
    pick(cx, &r, PaletteTarget::JoinMesh);
    let store = r.app.read_with(cx, |app, _| app.store.clone());
    assert!(store.read_with(cx, |s, _| s.join_flow().is_some()));
    // Over the current page: the page did not change.
    assert_eq!(r.app.read_with(cx, |app, _| app.page), Page::Sessions);
}

#[gpui_kit::test]
fn invite_machine_is_hidden_with_mesh_off(cx: &mut TestAppContext) {
    let off = rig(cx, Page::Sessions, None, |_| {});
    assert!(
        !entry_labels(&groups(cx, &off), "Actions").contains(&"Invite machine\u{2026}".to_string())
    );
    let on = rig(cx, Page::Sessions, None, |store| {
        store
            .runtime_mut_for_test("test-agent")
            .connection
            .capabilities = Some(json!({ "features": { "mesh": true } }));
    });
    assert!(
        entry_labels(&groups(cx, &on), "Actions").contains(&"Invite machine\u{2026}".to_string())
    );
    pick(cx, &on, PaletteTarget::InviteMachine);
    assert!(on.app.read_with(cx, |app, _| app.mesh.invite_form));
}

/// desktop-ui-driver / Go to a page by its sidebar entry: every sidebar
/// entry is found by its label.
#[gpui_kit::test]
fn go_to_a_page_by_its_sidebar_entry(cx: &mut TestAppContext) {
    let rig = rig(cx, Page::Start, None, |_| {});
    cx.update_window(rig.handle, |_, window, cx| window.click("Mesh", cx))
        .unwrap();
    cx.run_until_parked();
    assert!(rig.app.read_with(cx, |app, _| app.page == Page::Mesh));
}

/// desktop-ui-driver / Send a prompt by id: the send button is found by
/// `composer-send`.
#[gpui_kit::test]
fn send_a_prompt_by_id(cx: &mut TestAppContext) {
    let rig = rig(
        cx,
        Page::Session,
        Some(session_with(two_commands())),
        |_| {},
    );
    cx.update_window(rig.handle, |_, window, cx| {
        let pane = rig.app.read(cx).pane.clone();
        pane.update(cx, |pane, cx| pane.set_draft("hello driver", window, cx));
        window.render_frame(cx);
        window.click("composer-send", cx);
    })
    .unwrap();
    cx.run_until_parked();
    assert_eq!(prompts(&sent(&rig)), ["hello driver"]);
}
