//! The session hosts of a runtime that lists the delegation extension: the
//! profile host and the host of its built members. Moved from
//! `agent/handle/ext_methods.rs` (task 8.3), where `TestAgent::new` listed the
//! members' extension; here the agent lists it itself.

use crate::delegation::members::members_factory;
use crate::test_utils::TestAgent;

async fn agent_with_members() -> (TestAgent, tempfile::TempDir) {
    let (roster, dir) = crate::delegation::roster::test_roster().await;
    let agent = TestAgent::new()
        .await
        .with_extensions(vec![members_factory(roster)]);
    (agent, dir)
}

/// The in-place hosts answer `None` for a session they do not hold, and
/// the profile host for a runtime without profiles.
#[tokio::test]
async fn session_hosts_answer_none_for_an_unknown_session() {
    let (agent, _dir) = agent_with_members().await;
    let hosts = agent.handle.ports().session_hosts();
    assert_eq!(hosts.len(), 2, "profiles, then the built members");
    for host in hosts {
        assert!(host.resolve("nobody").await.unwrap().is_none());
        assert!(host.resolve_loaded("nobody").await.is_none());
    }
}

/// A session of this runtime's own registry is not a member's session.
#[tokio::test]
async fn member_host_skips_a_session_the_runtime_holds() {
    let (agent, _dir) = agent_with_members().await;
    let session_id = agent.create_session().await;
    let materialized = agent
        .handle
        .registry
        .lock()
        .await
        .get(&session_id)
        .is_some();
    assert!(!materialized, "a stored session has no actor yet");
    let members = &agent.handle.ports().session_hosts()[1];
    assert!(members.resolve(&session_id).await.unwrap().is_none());
}
