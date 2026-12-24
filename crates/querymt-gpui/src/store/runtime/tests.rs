use super::*;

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
    // A session's machine: the peer's name before the listed one; the agent
    // sends "unknown" or the peer ID for a host without a name.
    let store = super::super::automations::schedule_ui_fixture();
    let machine = |label: &str| {
        let node_id = "12D3KooWExamplePeerIdForTests000000000000000000002".to_owned();
        let label = Some(label.to_owned());
        store.machine_name(
            "test-agent",
            &crate::store::RemoteOwner {
                node_id,
                label,
                connected: true,
            },
        )
    };
    assert_eq!(machine("build-laptop"), "build-laptop");
    for no_name in [
        "",
        "unknown",
        "12D3KooWExamplePeerIdForTests000000000000000000002",
    ] {
        assert_eq!(machine(no_name), "12D3KooWExam\u{2026}00000002");
    }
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
