use super::*;

#[test]
fn provider_errors_are_read_from_the_meta() {
    let errors = parse_provider_errors(&json!({
        "meta": { "provider_errors": { "a": "boom", "b": 3 } }
    }));
    assert_eq!(errors.len(), 1, "non-text errors are ignored");
    assert_eq!(errors["a"], "boom");
    assert!(parse_provider_errors(&json!({ "models": [] })).is_empty());
}

#[test]
fn mesh_models_name_their_node_like_the_mesh_page() {
    const PEER_A: &str = "12D3KooWExamplePeerIdForTests000000000000000000001";
    let mut rt = AgentRuntime::default();
    // No `node_label` (as an older peer sends): never the raw ID.
    rt.set_models(parse_models(&json!({ "models": [
            { "id": "codex/gpt-6.2-sol", "provider": "codex", "node_id": PEER_A },
            { "id": "codex/gpt-6.2-astra", "provider": "codex", "node_id": "n2", "node_label": "peer-b" },
        ] })));
    assert_eq!(
        rt.models_state.models[0].node.as_deref(),
        Some("12D3KooWExam\u{2026}00000001")
    );
    // The mesh list knows its name: used once it arrives.
    rt.mesh_state.mesh_nodes = vec![MeshNode {
        id: PEER_A.into(),
        label: "peer-a".into(),
        active_sessions: 0,
        capabilities: Vec::new(),
        transport: String::new(),
    }];
    rt.name_model_nodes();
    assert_eq!(rt.models_state.models[0].node.as_deref(), Some("peer-a"));
    assert_eq!(
        rt.models_state.models[1].node.as_deref(),
        Some("peer-b"),
        "the catalog's label wins"
    );
    // A peer that went offline keeps the name it had; a blank label is
    // not remembered as one.
    rt.mesh_state.mesh_nodes.push(MeshNode {
        id: "12D3KooWExamplePeerIdForTests000000000000000000003".into(),
        label: "  ".into(),
        active_sessions: 0,
        capabilities: Vec::new(),
        transport: String::new(),
    });
    rt.remember_peer_labels();
    rt.mesh_state.mesh_nodes.clear();
    assert_eq!(rt.mesh_state.peer_labels.len(), 1);
    assert_eq!(rt.peer_name(PEER_A), "peer-a");
    assert_eq!(
        rt.peer_name("12D3KooWExamplePeerIdForTests000000000000000000002"),
        "12D3KooWExam\u{2026}00000002"
    );
}

#[test]
fn session_list_entry_reads_relations_worktree_remote_and_status() {
    let entry = json!({
        "sessionId": "s1", "cwd": "/w/checkout", "title": "T", "updatedAt": "2026-11-07T23:26:14Z",
        "_meta": {
            "parentSessionId": "p1", "forkOrigin": "user", "forkCount": 2, "hasChildren": true,
            "messageCount": 5, "hasErrors": true,
            "location": "remote", "nodeId": "12D3KooWExamplePeerIdForTests000000000000000000001", "nodeLabel": "", "connectionState": "disconnected",
            "runtimeStatus": { "phase": "idle", "observation": { "availability": "unavailable" } },
            "querymt": {
                "lifecycle": { "session_id": "s1", "resolved": true, "archived": false },
                "pin": { "pinned": true, "pinned_at": "x" },
                "workspace": { "workspaceId": "w", "branch": "feat", "sourceCwd": "/w/repo", "lifecycle": "failed" }
            }
        }
    });
    let s = SessionSummary::from_list_entry("a", &entry);
    assert!(!s.root && s.parent.as_deref() == Some("p1"));
    assert_eq!((s.fork_count, s.has_children, s.messages), (2, true, 5));
    assert!(s.has_errors && s.pinned && s.resolved && !s.open && s.lifecycle_known);
    // Unobservable runtime is unknown, never running.
    assert!(s.status_unknown() && !s.running());
    assert_eq!(s.group_cwd(), "/w/repo");
    assert!(!s.worktree.as_ref().unwrap().usable());
    let remote = s.remote.unwrap();
    assert!(!remote.connected);
    // No label: the short peer ID, as everywhere.
    assert_eq!(remote.name(), "12D3KooWExam\u{2026}00000001");

    let bare = SessionSummary::from_list_entry("a", &json!({ "sessionId": "s2", "cwd": "/w" }));
    assert!(bare.root && !bare.lifecycle_known && bare.status_unknown());
    assert_eq!(bare.group_cwd(), "/w");
    let live = json!({ "sessionId": "s3", "_meta": { "runtimeStatus": { "phase": "tools" } } });
    assert!(SessionSummary::from_list_entry("a", &live).running());
}

#[test]
fn new_session_params_send_only_non_default_profiles() {
    use launch::{WorktreeMode, new_session_params};
    let plain = new_session_params("/w", DEFAULT_PROFILE, WorktreeMode::Local, Vec::new());
    assert_eq!(plain, json!({ "cwd": "/w", "mcpServers": [] }));
    let bound = new_session_params("/w", "review", WorktreeMode::Local, Vec::new());
    assert_eq!(
        bound.pointer("/_meta/querymt/profile_id"),
        Some(&json!("review"))
    );
}

#[test]
fn send_shortcut_decides_which_enter_sends() {
    assert!(SendShortcut::Enter.submits(false, false));
    assert!(!SendShortcut::Enter.submits(true, false));
    assert!(SendShortcut::ShiftEnter.submits(true, false));
    assert!(!SendShortcut::ShiftEnter.submits(false, false));
    assert!(SendShortcut::SecondaryEnter.submits(false, true));
    assert!(!SendShortcut::SecondaryEnter.submits(false, false));
}

// ---- models per mode (change `gpui-mode-models`) ----

#[test]
fn old_prefs_load_with_quick_defaults() {
    // Saved before the quick panel existed.
    let prefs: Prefs = serde_json::from_str(r#"{"dark":true,"primary_agent":"a"}"#).unwrap();
    assert_eq!(prefs.quick, QuickPrefs::default());
    assert!(!prefs.quick.enabled);
    assert!(prefs.quick.shortcut.is_empty());
    // Settings saved before the picker had layouts open in the list.
    assert_eq!(prefs.quick.picker_layout, PickerLayout::List);
    let before_layouts: Prefs = serde_json::from_str(
        r#"{"dark":null,"primary_agent":null,"quick":{"enabled":true,"shortcut":"alt+KeyK"}}"#,
    )
    .unwrap();
    assert_eq!(before_layouts.quick.picker_layout, PickerLayout::List);
    // A saved choice survives a round trip.
    let json = serde_json::to_string(&Prefs {
        quick: QuickPrefs {
            enabled: true,
            shortcut: "alt+KeyK".into(),
            picker_layout: PickerLayout::Grid,
            positions: [(
                "display-1".to_string(),
                QuickPosition {
                    left: 10,
                    top: 20,
                    bottom: 84,
                },
            )]
            .into(),
        },
        ..prefs
    })
    .unwrap();
    assert!(json.contains(r#""picker_layout":"grid""#));
    let back: Prefs = serde_json::from_str(&json).unwrap();
    assert!(back.quick.enabled);
    assert_eq!(back.quick.shortcut, "alt+KeyK");
    assert_eq!(back.quick.picker_layout, PickerLayout::Grid);
    // A place left on a display survives a restart.
    assert_eq!(back.quick.positions["display-1"].bottom, 84);
    // A partial `quick` object fills in the rest.
    let partial: Prefs =
        serde_json::from_str(r#"{"dark":null,"primary_agent":null,"quick":{"enabled":true}}"#)
            .unwrap();
    assert!(partial.quick.enabled && partial.quick.shortcut.is_empty());
}

#[test]
fn prefs_without_image_mode_default_to_native_images() {
    let prefs: Prefs = serde_json::from_str(r#"{"dark":null,"primary_agent":null}"#).unwrap();
    assert_eq!(prefs.image_send_mode, ImageSendMode::Image);
    let json = serde_json::to_string(&Prefs {
        image_send_mode: ImageSendMode::Resource,
        ..prefs
    })
    .unwrap();
    assert!(json.contains(r#""image_send_mode":"resource""#));
}
