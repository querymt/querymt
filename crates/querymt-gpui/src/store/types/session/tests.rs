use super::*;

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

/// Only a session of a node that answers, without an attachment here, is "not
/// attached"; every other unknown status stays unknown.
#[test]
fn not_attached_is_told_from_an_unknown_status() {
    let parse = |location: &str, connection: &str, reason: &str| {
        let entry = json!({ "sessionId": "s", "_meta": {
            "location": location, "nodeId": "n", "connectionState": connection,
            "runtimeStatus": { "phase": "unknown",
                "observation": { "availability": "unavailable", "reason": reason } } } });
        SessionSummary::from_list_entry("a", &entry)
    };
    for (location, connection, reason, expected) in [
        ("remote", "available", "session_not_found", true),
        ("remote", "available", "owner_unavailable", true),
        ("remote", "available", "observation_timeout", false),
        ("remote", "disconnected", "session_not_found", false),
        ("remote", "disconnected", "owner_unavailable", false),
        ("local", "", "owner_unavailable", false),
        ("local", "", "live_owner_elsewhere", false),
    ] {
        let s = parse(location, connection, reason);
        assert!(s.status_unknown());
        assert_eq!(s.not_attached, expected, "{location} {connection} {reason}");
    }
}
