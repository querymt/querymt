//! Tests for remote session support: Arc<dyn SessionEndpoint>, SessionRegistry,
//! RemoteNodeManager, EventRelayActor, and EventForwarder.
//!
//! These tests exercise the local-variant code paths end-to-end without
//! requiring a live kameo mesh / libp2p swarm.  Feature-gated tests that
//! exercise the `Remote` variant live in a separate `#[cfg(feature = "remote")]`
//! submodule at the bottom.

use kameo::actor::Spawn;
use querymt::LLMParams;
use querymt::chat::ReasoningEffort;
use querymt_agent_core::events::{AgentEvent, AgentEventKind, EventOrigin};
use querymt_agent_kernel::agent::agent_config::KernelContext;
use querymt_agent_kernel::agent::core::{AgentMode, SessionRuntime};
use querymt_agent_kernel::agent::session_actor::SessionActor;
use querymt_agent_kernel::agent::session_registry::SessionRegistry;
use querymt_agent_kernel::extension::SessionEndpoint;
use querymt_agent_kernel::session::backend::StorageBackend;
use std::collections::HashMap;
use std::sync::Arc;
use tempfile::TempDir;

use crate::test_helpers::fixtures::test_agent_config;

// ═══════════════════════════════════════════════════════════════════════════
//  Test helpers
// ═══════════════════════════════════════════════════════════════════════════
/// The endpoint of the session `id` that `actor` serves with `config` (its reads
/// use the session id).
fn endpoint_of(
    id: &str,
    actor: kameo::actor::ActorRef<SessionActor>,
    config: &Arc<KernelContext>,
) -> Arc<dyn SessionEndpoint> {
    Arc::new(
        querymt_agent_kernel::agent::local_session::LocalSession::new(id, actor, config.clone()),
    )
}

/// Persist and spawn a `SessionActor` with default runtime.
async fn spawn_test_session_with_id(
    config: Arc<KernelContext>,
    session_id: &str,
) -> (Arc<dyn SessionEndpoint>, String) {
    let (actor, id) = spawn_test_actor_with_id(config.clone(), session_id).await;
    (
        std::sync::Arc::new(
            querymt_agent_kernel::agent::local_session::LocalSession::new(
                id.clone(),
                actor,
                config,
            ),
        ),
        id,
    )
}

/// Persist and spawn a `SessionActor` with default runtime.
async fn spawn_test_actor_with_id(
    config: Arc<KernelContext>,
    session_id: &str,
) -> (kameo::actor::ActorRef<SessionActor>, String) {
    let store = config.provider.history_store();
    let session = store
        .create_session(Some(session_id.to_string()), None, None, None)
        .await
        .expect("create test session");
    let llm_config = store
        .create_or_get_llm_config(&LLMParams::new().provider("mock").model("mock"))
        .await
        .expect("create test LLM config");
    store
        .set_session_llm_config(&session.public_id, llm_config.id)
        .await
        .expect("bind test LLM config");
    let public_id = session.public_id;
    let runtime = SessionRuntime::new(
        None,
        HashMap::new(),
        querymt_agent_kernel::agent::core::McpToolState::empty(),
    );
    let actor = SessionActor::new(config, public_id.clone(), runtime);
    let actor_ref = SessionActor::spawn(actor);
    actor_ref.wait_for_startup().await;
    (actor_ref, public_id)
}

async fn spawn_test_session(
    config: Arc<KernelContext>,
    session_id: &str,
) -> Arc<dyn SessionEndpoint> {
    spawn_test_session_with_id(config, session_id).await.0
}

// ═══════════════════════════════════════════════════════════════════════════
//  Arc<dyn SessionEndpoint> — Local variant
// ═══════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_local_ref_is_not_remote() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "test-local-1").await;
    assert!(!session_ref.is_remote());
    assert_eq!(session_ref.node_label(), "local");
}

#[tokio::test]
async fn test_local_ref_get_mode_default_is_build() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "test-mode-1").await;
    let mode = session_ref
        .get_mode()
        .await
        .expect("get_mode should succeed");
    assert_eq!(mode, AgentMode::Build);
}

#[tokio::test]
async fn test_local_ref_set_mode_roundtrip() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "test-mode-2").await;

    session_ref
        .set_mode(AgentMode::Plan)
        .await
        .expect("set_mode Plan");
    let mode = session_ref.get_mode().await.expect("get_mode");
    assert_eq!(mode, AgentMode::Plan);

    session_ref
        .set_mode(AgentMode::Build)
        .await
        .expect("set_mode Build");
    let mode = session_ref.get_mode().await.expect("get_mode");
    assert_eq!(mode, AgentMode::Build);
}

#[tokio::test]
async fn test_local_ref_mode_model_bindings_are_session_scoped() {
    let (config, _td) = test_agent_config().await;
    let (first, first_session_id) =
        spawn_test_session_with_id(config.clone(), "binding-first").await;
    let second = spawn_test_session(config.clone(), "binding-second").await;
    let remote_node = "12D3KooWRemotePlanNode";

    first
        .set_session_model(
            querymt_agent_kernel::agent::session_control::SessionModelSelection {
                model_id: "mock/build-model".to_string(),
                provider_node_id: None,
            },
        )
        .await
        .expect("set first build model");
    first.set_mode(AgentMode::Plan).await.expect("enter plan");
    first
        .set_session_model(
            querymt_agent_kernel::agent::session_control::SessionModelSelection {
                model_id: "mock/plan-model".to_string(),
                provider_node_id: Some(remote_node.to_string()),
            },
        )
        .await
        .expect("set first remote plan model");

    for _ in 0..2 {
        let build = first
            .set_mode(AgentMode::Build)
            .await
            .expect("return to build");
        assert_eq!(build.current.effective_model.model, "build-model");
        assert_eq!(build.current.effective_model.provider_node_id, None);

        let plan = first
            .set_mode(AgentMode::Plan)
            .await
            .expect("return to plan");
        assert_eq!(plan.current.effective_model.model, "plan-model");
        assert_eq!(
            plan.current.effective_model.provider_node_id.as_deref(),
            Some(remote_node)
        );
    }

    first.shutdown().await.expect("shutdown first actor");
    let runtime = SessionRuntime::new(
        None,
        HashMap::new(),
        querymt_agent_kernel::agent::core::McpToolState::empty(),
    );
    let resumed = querymt_agent_kernel::agent::local_endpoint::test_endpoint(
        SessionActor::spawn(SessionActor::new(config.clone(), first_session_id, runtime)),
        &config,
    );

    let resumed_plan = resumed
        .get_session_control()
        .await
        .expect("load persisted plan control state");
    assert_eq!(resumed_plan.active_mode, AgentMode::Plan);
    assert_eq!(resumed_plan.effective_model.model, "plan-model");
    assert_eq!(
        resumed_plan.effective_model.provider_node_id.as_deref(),
        Some(remote_node)
    );

    let resumed_build = resumed
        .set_mode(AgentMode::Build)
        .await
        .expect("restore persisted build model");
    assert_eq!(resumed_build.current.effective_model.model, "build-model");
    assert_eq!(resumed_build.current.effective_model.provider_node_id, None);

    let resumed_plan = resumed
        .set_mode(AgentMode::Plan)
        .await
        .expect("restore persisted remote plan model");
    assert_eq!(resumed_plan.current.effective_model.model, "plan-model");
    assert_eq!(
        resumed_plan
            .current
            .effective_model
            .provider_node_id
            .as_deref(),
        Some(remote_node)
    );

    let second_state = second
        .get_session_control()
        .await
        .expect("second control state");
    assert_eq!(second_state.effective_model.model, "mock");
}

#[tokio::test]
async fn stale_actor_rebases_mode_after_revision_conflict() {
    let (config, _td) = test_agent_config().await;
    let (fresh, session_id) = spawn_test_session_with_id(config.clone(), "stale-mode").await;
    let initial = fresh
        .get_session_control()
        .await
        .expect("initialize control state");
    assert_eq!(initial.revision, 1);

    let stale = querymt_agent_kernel::agent::local_endpoint::test_endpoint(
        SessionActor::spawn(
            SessionActor::new(
                config.clone(),
                session_id.clone(),
                SessionRuntime::new(
                    None,
                    HashMap::new(),
                    querymt_agent_kernel::agent::core::McpToolState::empty(),
                ),
            )
            .with_control_state(initial),
        ),
        &config,
    );

    let advanced = fresh
        .set_mode(AgentMode::Plan)
        .await
        .expect("fresh actor advances revision");
    assert_eq!(advanced.current.revision, 2);
    assert_eq!(advanced.current.active_mode, AgentMode::Plan);

    let rebased = stale
        .set_mode(AgentMode::Build)
        .await
        .expect("stale actor rebases onto latest revision");
    assert_eq!(rebased.current.active_mode, AgentMode::Build);
    assert!(rebased.current.revision > 2);

    let persisted = config
        .provider
        .history_store()
        .get_session_control(&session_id)
        .await
        .expect("load persisted control")
        .expect("control state exists");
    assert_eq!(persisted.active_mode, AgentMode::Build);
    assert_eq!(persisted.revision, rebased.current.revision);
}

#[tokio::test]
async fn stale_actor_rebases_model_after_revision_conflict() {
    let (config, _td) = test_agent_config().await;
    let (fresh, session_id) = spawn_test_session_with_id(config.clone(), "stale-model").await;
    let initial = fresh
        .get_session_control()
        .await
        .expect("initialize control state");

    let stale = querymt_agent_kernel::agent::local_endpoint::test_endpoint(
        SessionActor::spawn(
            SessionActor::new(
                config.clone(),
                session_id,
                SessionRuntime::new(
                    None,
                    HashMap::new(),
                    querymt_agent_kernel::agent::core::McpToolState::empty(),
                ),
            )
            .with_control_state(initial),
        ),
        &config,
    );

    fresh
        .set_mode(AgentMode::Plan)
        .await
        .expect("fresh actor switches to plan");

    let rebased = stale
        .set_session_model(
            querymt_agent_kernel::agent::session_control::SessionModelSelection {
                model_id: "mock/rebased-model".to_string(),
                provider_node_id: None,
            },
        )
        .await
        .expect("stale actor rebases model onto current mode");
    assert_eq!(rebased.current.active_mode, AgentMode::Plan);
    assert_eq!(rebased.current.effective_model.model, "rebased-model");
    assert_eq!(
        rebased
            .current
            .binding_for(AgentMode::Plan)
            .map(|binding| binding.model.as_str()),
        Some("rebased-model")
    );
}

#[tokio::test]
async fn stale_actor_rebases_reasoning_effort_after_revision_conflict() {
    let (config, _td) = test_agent_config().await;
    let (fresh, session_id) = spawn_test_session_with_id(config.clone(), "stale-effort").await;
    let initial = fresh
        .get_session_control()
        .await
        .expect("initialize control state");

    let stale = querymt_agent_kernel::agent::local_endpoint::test_endpoint(
        SessionActor::spawn(
            SessionActor::new(
                config.clone(),
                session_id.clone(),
                SessionRuntime::new(
                    None,
                    HashMap::new(),
                    querymt_agent_kernel::agent::core::McpToolState::empty(),
                ),
            )
            .with_control_state(initial),
        ),
        &config,
    );

    fresh
        .set_mode(AgentMode::Review)
        .await
        .expect("fresh actor switches to review");

    let rebased = stale
        .set_reasoning_effort(Some(ReasoningEffort::High))
        .await
        .expect("stale actor rebases effort onto current mode");
    assert_eq!(rebased.current.active_mode, AgentMode::Review);
    assert_eq!(
        rebased.current.reasoning_effort,
        Some(ReasoningEffort::High)
    );

    let persisted = config
        .provider
        .history_store()
        .get_session_control(&session_id)
        .await
        .expect("load persisted control")
        .expect("control state exists");
    assert_eq!(persisted.active_mode, AgentMode::Review);
    assert_eq!(persisted.reasoning_effort, Some(ReasoningEffort::High));
}

#[tokio::test]
async fn stale_actor_rebases_llm_config_after_revision_conflict() {
    let (config, _td) = test_agent_config().await;
    let (fresh, session_id) = spawn_test_session_with_id(config.clone(), "stale-config").await;
    let initial = fresh
        .get_session_control()
        .await
        .expect("initialize control state");

    let stale = querymt_agent_kernel::agent::local_endpoint::test_endpoint(
        SessionActor::spawn(
            SessionActor::new(
                config.clone(),
                session_id.clone(),
                SessionRuntime::new(
                    None,
                    HashMap::new(),
                    querymt_agent_kernel::agent::core::McpToolState::empty(),
                ),
            )
            .with_control_state(initial),
        ),
        &config,
    );

    fresh
        .set_reasoning_effort(Some(ReasoningEffort::Low))
        .await
        .expect("fresh actor sets effort");
    fresh
        .set_mode(AgentMode::Plan)
        .await
        .expect("fresh actor switches to plan");

    stale
        .set_llm_config(
            LLMParams::new().provider("mock").model("rebased-config"),
            None,
        )
        .await
        .expect("stale actor rebases llm config onto current mode");

    let persisted = config
        .provider
        .history_store()
        .get_session_control(&session_id)
        .await
        .expect("load persisted control")
        .expect("control state exists");
    assert_eq!(persisted.active_mode, AgentMode::Plan);
    assert_eq!(persisted.effective_model.model, "rebased-config");
    assert_eq!(persisted.reasoning_effort, Some(ReasoningEffort::Low));
    let llm = config
        .provider
        .history_store()
        .get_llm_config(persisted.effective_model.llm_config_id)
        .await
        .expect("load llm config")
        .expect("llm config exists");
    let params: LLMParams = llm
        .params
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();
    assert_eq!(params.reasoning_effort, Some(ReasoningEffort::Low));
}

#[tokio::test]
async fn stale_actor_keeps_explicit_llm_config_effort_after_revision_conflict() {
    let (config, _td) = test_agent_config().await;
    let (fresh, session_id) = spawn_test_session_with_id(config.clone(), "stale-explicit").await;
    let initial = fresh
        .get_session_control()
        .await
        .expect("initialize control state");

    let stale = querymt_agent_kernel::agent::local_endpoint::test_endpoint(
        SessionActor::spawn(
            SessionActor::new(
                config.clone(),
                session_id.clone(),
                SessionRuntime::new(
                    None,
                    HashMap::new(),
                    querymt_agent_kernel::agent::core::McpToolState::empty(),
                ),
            )
            .with_control_state(initial),
        ),
        &config,
    );

    fresh
        .set_reasoning_effort(Some(ReasoningEffort::Low))
        .await
        .expect("fresh actor sets effort");
    fresh
        .set_mode(AgentMode::Plan)
        .await
        .expect("fresh actor switches to plan");

    stale
        .set_llm_config(
            LLMParams::new()
                .provider("mock")
                .model("explicit-rebased")
                .reasoning_effort(ReasoningEffort::High),
            None,
        )
        .await
        .expect("stale actor rebases llm config keeping explicit effort");

    let persisted = config
        .provider
        .history_store()
        .get_session_control(&session_id)
        .await
        .expect("load persisted control")
        .expect("control state exists");
    assert_eq!(persisted.active_mode, AgentMode::Plan);
    assert_eq!(persisted.effective_model.model, "explicit-rebased");
    assert_eq!(persisted.reasoning_effort, Some(ReasoningEffort::Low));
    let llm = config
        .provider
        .history_store()
        .get_llm_config(persisted.effective_model.llm_config_id)
        .await
        .expect("load llm config")
        .expect("llm config exists");
    let params: LLMParams = llm
        .params
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();
    assert_eq!(params.reasoning_effort, Some(ReasoningEffort::High));
}

#[tokio::test]
async fn set_llm_config_keeps_params_effort_when_uncontended() {
    let (config, _td) = test_agent_config().await;
    let (session, session_id) =
        spawn_test_session_with_id(config.clone(), "uncontended-config").await;
    session
        .set_reasoning_effort(Some(ReasoningEffort::Low))
        .await
        .expect("set session effort");

    session
        .set_llm_config(
            LLMParams::new()
                .provider("mock")
                .model("explicit-effort")
                .reasoning_effort(ReasoningEffort::High),
            None,
        )
        .await
        .expect("uncontended llm config keeps params effort");

    let persisted = config
        .provider
        .history_store()
        .get_session_control(&session_id)
        .await
        .expect("load persisted control")
        .expect("control state exists");
    assert_eq!(persisted.reasoning_effort, Some(ReasoningEffort::Low));
    assert_eq!(persisted.effective_model.model, "explicit-effort");
    let llm = config
        .provider
        .history_store()
        .get_llm_config(persisted.effective_model.llm_config_id)
        .await
        .expect("load llm config")
        .expect("llm config exists");
    let params: LLMParams = llm
        .params
        .as_ref()
        .and_then(|value| serde_json::from_value(value.clone()).ok())
        .unwrap_or_default();
    assert_eq!(params.reasoning_effort, Some(ReasoningEffort::High));
}

#[tokio::test]
async fn test_local_ref_cancel_idle_session() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "test-cancel-1").await;
    // Cancel on idle session should succeed (no-op)
    session_ref.cancel().await.expect("cancel on idle session");
}

#[tokio::test]
async fn test_local_ref_shutdown() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "test-shutdown-1").await;
    session_ref.shutdown().await.expect("shutdown");
}

#[tokio::test]
async fn test_local_ref_get_session_limits_none() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "test-limits-1").await;
    let limits = session_ref
        .get_session_limits()
        .await
        .expect("get_session_limits");
    assert!(limits.is_none(), "no limits configured → None");
}

#[tokio::test]
async fn test_local_ref_get_llm_config() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "test-llm-1").await;
    let config = session_ref
        .get_llm_config()
        .await
        .expect("get LLM config")
        .expect("test session should have an LLM config");
    assert_eq!(config.provider, "mock");
    assert_eq!(config.model, "mock");
}

#[tokio::test]
async fn test_local_ref_get_history() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "test-history-1").await;
    let history = session_ref.get_history().await.expect("get history");
    assert!(history.is_empty());
}

// ═══════════════════════════════════════════════════════════════════════════
//  SessionRegistry — CRUD operations
// ═══════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_registry_initially_empty() {
    let (config, _td) = test_agent_config().await;
    let registry = SessionRegistry::new(config);
    assert!(registry.is_empty());
    assert_eq!(registry.len(), 0);
    assert!(registry.session_ids().is_empty());
}

#[tokio::test]
async fn test_registry_insert_and_get() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config.clone(), "reg-1").await;

    let mut registry = SessionRegistry::new(config);
    registry.insert("reg-1".to_string(), session_ref);

    assert_eq!(registry.len(), 1);
    assert!(!registry.is_empty());
    assert!(registry.get("reg-1").is_some());
    assert!(registry.get("reg-nonexistent").is_none());
}

#[tokio::test]
async fn test_registry_insert_and_remove() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config.clone(), "reg-2").await;

    let mut registry = SessionRegistry::new(config);
    registry.insert("reg-2".to_string(), session_ref);
    assert_eq!(registry.len(), 1);

    let removed = registry.remove("reg-2");
    assert!(removed.is_some());
    assert_eq!(registry.len(), 0);
    assert!(registry.get("reg-2").is_none());
}

#[tokio::test]
async fn test_registry_remove_nonexistent() {
    let (config, _td) = test_agent_config().await;
    let mut registry = SessionRegistry::new(config);
    let removed = registry.remove("does-not-exist");
    assert!(removed.is_none());
}

#[tokio::test]
async fn test_registry_session_ids() {
    let (config, _td) = test_agent_config().await;
    let ref1 = spawn_test_session(config.clone(), "id-a").await;
    let ref2 = spawn_test_session(config.clone(), "id-b").await;
    let ref3 = spawn_test_session(config.clone(), "id-c").await;

    let mut registry = SessionRegistry::new(config);
    registry.insert("id-a".to_string(), ref1);
    registry.insert("id-b".to_string(), ref2);
    registry.insert("id-c".to_string(), ref3);

    let mut ids = registry.session_ids();
    ids.sort();
    assert_eq!(ids, vec!["id-a", "id-b", "id-c"]);
}

#[tokio::test]
async fn test_registry_overwrite() {
    let (config, _td) = test_agent_config().await;
    let ref1 = spawn_test_session(config.clone(), "ow-1").await;
    let ref2 = spawn_test_session(config.clone(), "ow-1-replacement").await;

    let mut registry = SessionRegistry::new(config);
    registry.insert("ow-1".to_string(), ref1);
    assert_eq!(registry.len(), 1);

    // Insert again with same key — should overwrite
    registry.insert("ow-1".to_string(), ref2);
    assert_eq!(registry.len(), 1);

    // The stored ref should still be gettable
    assert!(registry.get("ow-1").is_some());
}

// ═══════════════════════════════════════════════════════════════════════════
//  EventRelayActor — extended tests
// ═══════════════════════════════════════════════════════════════════════════

mod event_relay_extended {
    use super::*;
    use crate::event_relay::{EventRelayActor, RelayedEvent};
    use querymt_agent_services::event_fanout::EventFanout;
    use querymt_agent_services::event_sink::EventSink;

    /// Create an EventSink backed by an in-memory journal.
    async fn make_sink() -> Arc<EventSink> {
        let storage = Arc::new(
            querymt_agent_kernel::session::sqlite_storage::SqliteStorage::connect(
                ":memory:".into(),
            )
            .await
            .unwrap(),
        );
        let journal = storage.event_journal();
        let fanout = Arc::new(EventFanout::new());
        Arc::new(EventSink::new(journal, fanout))
    }

    /// Gap recovery must stop before the received event's `session_seq`, so a
    /// repair never publishes host events that come after the event being
    /// delivered.
    #[tokio::test]
    async fn test_gap_recovery_stops_before_received_session_seq() {
        let (host_config, _td) = test_agent_config().await;
        let (host_ref, session_id) =
            spawn_test_session_with_id(host_config.clone(), "gap-bound").await;
        for _ in 0..6 {
            host_config
                .event_sink
                .emit_durable(&session_id, AgentEventKind::Cancelled)
                .await
                .unwrap();
        }
        let host_events = host_config
            .event_sink
            .journal()
            .load_session_stream(&session_id, None, None)
            .await
            .unwrap();
        assert!(host_events.len() >= 6);

        let local_sink = make_sink().await;
        let relay = EventRelayActor::new(
            local_sink.clone(),
            session_id.clone(),
            "host".to_string(),
            Some("node-a".to_string()),
            None,
        )
        .with_gap_source(host_ref);
        let relay_ref = <EventRelayActor as Spawn>::spawn(relay);

        // Deliver the first host event live, then skip ahead to an ephemeral
        // event numbered after host_events[3].
        relay_ref
            .ask(RelayedEvent {
                event: AgentEvent::from(host_events[0].clone()),
            })
            .await
            .unwrap();
        let received_seq = host_events[3].session_seq;
        relay_ref
            .ask(RelayedEvent {
                event: AgentEvent {
                    session_seq: received_seq,
                    seq: 0,
                    timestamp: 1,
                    session_id: session_id.clone(),
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind: AgentEventKind::AssistantContentDelta {
                        content: "t".into(),
                        message_id: "m".into(),
                    },
                },
            })
            .await
            .unwrap();

        let local: Vec<i64> = local_sink
            .journal()
            .load_session_stream(&session_id, None, None)
            .await
            .unwrap()
            .iter()
            .map(|event| event.session_seq)
            .collect();
        let expected: Vec<i64> = host_events[..3].iter().map(|e| e.session_seq).collect();
        assert_eq!(local, expected, "recovery must not reach the received seq");
    }

    #[tokio::test]
    async fn test_relay_multiple_events() {
        let sink = make_sink().await;
        let relay = EventRelayActor::new(
            sink.clone(),
            "s1".to_string(),
            "multi-test".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as Spawn>::spawn(relay);

        let mut rx = sink.fanout().subscribe();

        let events = vec![
            AgentEvent {
                session_seq: 0,
                seq: 1,
                timestamp: 100,
                session_id: "s1".to_string(),
                origin: EventOrigin::Local,
                source_node: None,
                kind: AgentEventKind::SessionCreated,
            },
            AgentEvent {
                session_seq: 0,
                seq: 2,
                timestamp: 200,
                session_id: "s1".to_string(),
                origin: EventOrigin::Local,
                source_node: None,
                kind: AgentEventKind::PromptReceived {
                    slash_command: None,
                    content: "hello".to_string(),
                    message_id: None,
                },
            },
            AgentEvent {
                session_seq: 0,
                seq: 3,
                timestamp: 300,
                session_id: "s1".to_string(),
                origin: EventOrigin::Local,
                source_node: None,
                kind: AgentEventKind::LlmRequestStart { message_count: 5 },
            },
        ];

        for event in &events {
            relay_ref
                .tell(RelayedEvent {
                    event: event.clone(),
                })
                .await
                .expect("tell should succeed");
        }

        // Receive all 3 events. The relay routes through EventSink which
        // assigns new journal stream_seq values (not the original seq).
        // We verify: session_id preserved, events arrive in order, seq monotonic.
        let mut received_seqs = Vec::new();
        for expected_event in &events {
            let received = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
                .await
                .expect("should receive within timeout")
                .expect("recv should succeed");

            assert_eq!(received.session_id(), expected_event.session_id);
            if let Some(de) = received.as_durable() {
                assert!(de.stream_seq >= 1, "journal-assigned seq must be >= 1");
                received_seqs.push(de.stream_seq);
            } else {
                panic!("expected durable event envelope");
            }
        }

        // Journal assigns monotonically increasing seqs.
        for window in received_seqs.windows(2) {
            assert!(
                window[0] < window[1],
                "journal stream_seq must be monotonically increasing: {} < {}",
                window[0],
                window[1]
            );
        }
    }

    #[tokio::test]
    async fn test_relay_preserves_session_id() {
        let sink = make_sink().await;
        let relay = EventRelayActor::new(
            sink.clone(),
            "unique-session-id-xyz".to_string(),
            "preserve-test".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as Spawn>::spawn(relay);

        let mut rx = sink.fanout().subscribe();

        let event = AgentEvent {
            session_seq: 0,
            seq: 99,
            timestamp: 555,
            session_id: "unique-session-id-xyz".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::SessionCreated,
        };

        relay_ref
            .tell(RelayedEvent {
                event: event.clone(),
            })
            .await
            .expect("tell");

        let received = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
            .await
            .expect("timeout")
            .expect("recv");

        assert_eq!(received.session_id(), "unique-session-id-xyz");
    }

    #[tokio::test]
    async fn test_relay_preserves_event_kind() {
        let sink = make_sink().await;
        let relay = EventRelayActor::new(
            sink.clone(),
            "s1".to_string(),
            "kind-test".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as Spawn>::spawn(relay);

        let mut rx = sink.fanout().subscribe();

        let event = AgentEvent {
            session_seq: 0,
            seq: 7,
            timestamp: 777,
            session_id: "s1".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::Error {
                message: "test error".to_string(),
            },
        };

        relay_ref
            .tell(RelayedEvent {
                event: event.clone(),
            })
            .await
            .expect("tell");

        let received = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
            .await
            .expect("timeout")
            .expect("recv");

        match received.kind() {
            AgentEventKind::Error { message } => {
                assert_eq!(message, "test error");
            }
            other => panic!("expected Error event, got {:?}", other),
        }
    }

    #[tokio::test]
    async fn test_relay_ignores_mismatched_session() {
        let sink = make_sink().await;
        let relay = EventRelayActor::new(
            sink.clone(),
            "session-a".to_string(),
            "multi-session".to_string(),
            None,
            None,
        );
        let relay_ref = <EventRelayActor as Spawn>::spawn(relay);

        let mut rx = sink.fanout().subscribe();

        let event_a = AgentEvent {
            session_seq: 0,
            seq: 1,
            timestamp: 100,
            session_id: "session-a".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::SessionCreated,
        };
        let event_b = AgentEvent {
            session_seq: 0,
            seq: 2,
            timestamp: 200,
            session_id: "session-b".to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            kind: AgentEventKind::SessionCreated,
        };

        relay_ref
            .tell(RelayedEvent {
                event: event_a.clone(),
            })
            .await
            .expect("tell a");
        relay_ref
            .tell(RelayedEvent {
                event: event_b.clone(),
            })
            .await
            .expect("tell b");

        let received = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
            .await
            .expect("timeout")
            .expect("recv");
        assert_eq!(received.session_id(), "session-a");

        let extra = tokio::time::timeout(std::time::Duration::from_millis(50), rx.recv()).await;
        assert!(extra.is_err(), "mismatched session event should be ignored");
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  EventForwarder — stub tests (no remote feature)
// ═══════════════════════════════════════════════════════════════════════════

// ═══════════════════════════════════════════════════════════════════════════
//  RemoteNodeManager — lifecycle tests (requires `remote` feature)
// ═══════════════════════════════════════════════════════════════════════════

#[cfg(test)]
mod node_manager_tests {
    use super::*;
    use crate::handle::remote_connect::RemoteConnectCoordinatorInternalExt as _;
    use crate::handle::remote_mesh::RemoteMeshExt as _;
    use crate::mesh_provider::SessionProviderMeshExt as _;
    use crate::node_manager::{
        AdmissionRequest, AdmissionResponse, CreateRemoteSchedule, CreateRemoteSession,
        ForkRemoteSession, GetNodeInfo, ListRemoteSchedules, ListRemoteSessions, RemoteNodeManager,
        ResumeRemoteSession, SessionHandoff, StopRemoteSessionRuntime,
    };
    use crate::test_helpers::SessionActorMeshExt as _;
    use crate::test_helpers::fixtures::get_test_mesh;
    use kameo::actor::{ActorRef, Spawn};
    use kameo::error::{RemoteSendError, SendError};
    use querymt::chat::ChatRole;
    use querymt_agent_core::model::{AgentMessage, MessagePart};
    use querymt_agent_kernel::session::domain::IntentSnapshot;
    use std::time::Duration;
    use tokio::sync::Mutex;
    use uuid::Uuid;

    /// Spawn a `RemoteNodeManager` actor without mesh and return its `ActorRef`.
    async fn spawn_test_node_manager_no_mesh()
    -> (ActorRef<RemoteNodeManager>, Arc<KernelContext>, TempDir) {
        let (config, td) = test_agent_config().await;
        let registry = Arc::new(Mutex::new(SessionRegistry::new(config.clone())));
        let nm = RemoteNodeManager::new(
            config.clone(),
            registry.clone(),
            std::sync::Arc::new(querymt_agent_kernel::agent::SessionMaterializer::new(
                config.clone(),
            )),
            None,
            None,
        );
        let actor_ref = RemoteNodeManager::spawn(nm);
        (actor_ref, config, td)
    }

    /// Spawn a `RemoteNodeManager` actor with mesh enabled and return its `ActorRef`.
    async fn spawn_test_node_manager_with_mesh()
    -> (ActorRef<RemoteNodeManager>, Arc<KernelContext>, TempDir) {
        let mesh = get_test_mesh().await;
        let (config, td) = test_agent_config().await;
        let mut registry = SessionRegistry::new(config.clone());
        // As the agent handle does: sessions the node manager materializes are
        // exported on the mesh when registered, before their handoff is sent.
        crate::test_helpers::set_registry_mesh(&mut registry, Some(mesh.clone()));
        let registry = Arc::new(Mutex::new(registry));
        let nm = RemoteNodeManager::new(
            config.clone(),
            registry.clone(),
            std::sync::Arc::new(querymt_agent_kernel::agent::SessionMaterializer::new(
                config.clone(),
            )),
            Some(mesh.clone()),
            None,
        );
        let actor_ref = RemoteNodeManager::spawn(nm);
        crate::test_helpers::fixtures::route_node_manager(mesh, &actor_ref);
        (actor_ref, config, td)
    }

    #[tokio::test]
    async fn guarded_admission_binds_peer_and_keeps_discovery_identity_only() {
        use kameo::remote::messaging::SwarmResponse;
        use querymt_remote::mesh_ingress::{InboundRouter, MeshIngress};
        use querymt_remote::peer_access::{
            GrantStore, GrantStoreError, PeerGrant, PeerGrantKey, PeerGrantState,
        };

        struct EmptyStore;
        #[async_trait::async_trait]
        impl GrantStore for EmptyStore {
            async fn grant(&self, _: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
                Ok(PeerGrantState::default())
            }
            async fn replace_grant(
                &self,
                _: &PeerGrantKey,
                _: Uuid,
                _: PeerGrant,
            ) -> Result<PeerGrantState, GrantStoreError> {
                panic!("admission must not write a grant")
            }
            async fn managed_peers(
                &self,
                _: &querymt_remote::NodeId,
            ) -> Result<Vec<querymt_remote::NodeId>, GrantStoreError> {
                Ok(Vec::new())
            }
        }

        let mesh = get_test_mesh().await;
        let (actor, _config, _td) = spawn_test_node_manager_with_mesh().await;
        let store = Arc::new(EmptyStore);
        let ingress = InboundRouter::new(*mesh.peer_id(), store.clone());
        RemoteNodeManager::register_guarded_discovery(&ingress, store, &actor);
        let invite = mesh
            .create_invite(Some("named-mesh".into()), None, Some(1), false)
            .unwrap();
        let joiner = libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id();
        let request = AdmissionRequest::Invite {
            invite_id: invite.grant.invite_id,
            mesh_name: invite.grant.mesh_name,
            peer_id: joiner.to_string(),
        };
        let Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes)))) = ingress
            .handle_v1(
                libp2p::PeerId::random(),
                node_ask::<RemoteNodeManager, _>(actor.id(), &request),
            )
            .await
        else {
            panic!("expected a caller mismatch")
        };
        assert_eq!(
            rmp_serde::from_slice::<crate::node_manager::AdmissionRejection>(&bytes).unwrap(),
            crate::node_manager::AdmissionRejection::PeerIdMismatch
        );
        let SwarmResponse::Ask(Ok(bytes)) = ingress
            .handle_v1(
                joiner,
                node_ask::<RemoteNodeManager, _>(actor.id(), &request),
            )
            .await
            .unwrap()
        else {
            panic!("the rejected caller must not consume the single-use invite")
        };
        let AdmissionResponse::Admitted {
            membership_token, ..
        } = rmp_serde::from_slice(&bytes).unwrap()
        else {
            panic!("expected admission")
        };
        assert_eq!(membership_token.peer_id, joiner.to_string());
        assert_eq!(
            membership_token.mesh_id,
            crate::invite::mesh_id_for(&mesh.peer_id().to_string(), Some("named-mesh"))
        );
        let SwarmResponse::Ask(Ok(bytes)) = ingress
            .handle_v1(
                joiner,
                node_ask::<RemoteNodeManager, _>(actor.id(), &GetNodeInfo),
            )
            .await
            .unwrap()
        else {
            panic!("admitted peer should discover the host even without a grant")
        };
        let info: crate::NodeInfo = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(info.node_id.as_peer_id(), mesh.peer_id());
        assert!(info.capabilities.is_empty());
        assert_eq!(info.active_sessions, None);
    }

    /// The session of fixtures that only need some id for their routes. A
    /// fixture with a persisted session registers its actor under that
    /// session's id instead.
    const TEST_SESSION: &str = "test-session";

    /// A session request in the sharing-protocol format, for `session_id`.
    fn session_ask_for<M>(
        actor_id: kameo::actor::ActorId,
        session_id: &str,
        message: &M,
    ) -> kameo::remote::messaging::SwarmRequest
    where
        M: crate::wire::ToWire,
        M::Wire: serde::Serialize,
        crate::session_gateway::SessionGateway: kameo::remote::RemoteMessage<M::Wire>,
    {
        kameo::remote::messaging::SwarmRequest::Ask {
            actor_id,
            actor_remote_id: <crate::session_gateway::SessionGateway as kameo::remote::RemoteActor>::REMOTE_ID.into(),
            message_remote_id: <crate::session_gateway::SessionGateway as kameo::remote::RemoteMessage<M::Wire>>::REMOTE_ID.into(),
            payload: rmp_serde::to_vec_named(&message.to_wire(session_id)).unwrap(),
            mailbox_timeout: None,
            reply_timeout: None,
            immediate: false,
        }
    }

    fn node_ask<A, M>(
        actor_id: kameo::actor::ActorId,
        message: &M,
    ) -> kameo::remote::messaging::SwarmRequest
    where
        A: kameo::remote::RemoteActor + kameo::remote::RemoteMessage<M>,
        M: serde::Serialize,
    {
        kameo::remote::messaging::SwarmRequest::Ask {
            actor_id,
            actor_remote_id: <A as kameo::remote::RemoteActor>::REMOTE_ID.into(),
            message_remote_id: <A as kameo::remote::RemoteMessage<M>>::REMOTE_ID.into(),
            payload: rmp_serde::to_vec_named(message).unwrap(),
            mailbox_timeout: None,
            reply_timeout: None,
            immediate: false,
        }
    }

    #[tokio::test]
    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    async fn guarded_turns_do_not_control_owner_work_and_recheck_on_revocation() {
        use kameo::remote::messaging::SwarmResponse;
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_kernel::agent::messages::{
            Cancel, DiscardQueuedInput, DiscardQueuedInputResult, GetRuntimeStatus, InputDelivery,
            Prompt, SubmitInput, SubmitInputResult, SubmitSessionInput,
        };
        use querymt_agent_kernel::error::AgentError;
        use querymt_remote::mesh_ingress::{InboundRouter, MeshIngress, SharingRejection};
        use querymt_remote::peer_access::{
            GrantStore, GrantStoreError, PeerGrant, PeerGrantKey, PeerGrantState,
        };

        struct Store(PeerGrantKey, parking_lot::Mutex<PeerGrantState>);
        #[async_trait::async_trait]
        impl GrantStore for Store {
            async fn grant(&self, key: &PeerGrantKey) -> Result<PeerGrantState, GrantStoreError> {
                Ok(if *key == self.0 {
                    self.1.lock().clone()
                } else {
                    PeerGrantState::default()
                })
            }
            async fn replace_grant(
                &self,
                _: &PeerGrantKey,
                _: Uuid,
                _: PeerGrant,
            ) -> Result<PeerGrantState, GrantStoreError> {
                unreachable!("test changes its fixture state directly")
            }
            async fn managed_peers(
                &self,
                _: &querymt_remote::NodeId,
            ) -> Result<Vec<querymt_remote::NodeId>, GrantStoreError> {
                unreachable!("unused by turn routes")
            }
        }

        let mesh = get_test_mesh().await;
        let (config, _dir) = test_agent_config().await;
        let history = config.provider.history_store().clone();
        let id = history
            .create_session(Some("turn-revocation".into()), None, None, None)
            .await
            .unwrap()
            .public_id;
        let runtime = SessionRuntime::new(
            None,
            HashMap::new(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        );
        // Keep the production execution future waiting before any history or provider IO.
        let _permit = runtime
            .execution_permit
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let session = SessionActor::spawn(SessionActor::new(config.clone(), id.clone(), runtime));
        session.wait_for_startup().await;
        let host = *mesh.peer_id();
        let peer = libp2p::PeerId::random();
        let store = Arc::new(Store(
            PeerGrantKey {
                host: querymt_remote::NodeId::from_peer_id(host),
                peer: querymt_remote::NodeId::from_peer_id(peer),
            },
            parking_lot::Mutex::new(PeerGrantState::default()),
        ));
        let set_grant = |grant| {
            *store.1.lock() = PeerGrantState {
                grant,
                revision: Uuid::now_v7(),
            }
        };
        let ingress = InboundRouter::new(host, store.clone());
        crate::test_helpers::fixtures::register_session_turns(
            &ingress,
            store.clone(),
            &session,
            &config,
            &id,
        );
        let input = |delivery, expected_run_id| {
            SubmitSessionInput::new(SubmitInput {
                session_id: id.clone(),
                client_input_id: Some("same-key".into()),
                expected_run_id,
                delivery,
                prompt: vec!["inert prompt".into()],
            })
        };
        let queue = || {
            session_ask_for(
                crate::test_helpers::fixtures::gateway_id(&session),
                &id,
                &input(InputDelivery::Queue, None),
            )
        };
        let read_receipt = |response| {
            let SwarmResponse::Ask(Ok(bytes)) = response else {
                panic!("expected successful turn receipt: {response:?}");
            };
            rmp_serde::from_slice::<SubmitInputResult>(&bytes).unwrap()
        };
        let denied = |response| {
            let SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes))) = response else {
                panic!("expected actor denial: {response:?}");
            };
            assert!(matches!(
                rmp_serde::from_slice::<AgentError>(&bytes).unwrap(),
                AgentError::MeshAccessDenied
            ));
        };
        let wait_idle = || async {
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    if session
                        .ask(GetRuntimeStatus)
                        .await
                        .unwrap()
                        .active_run_id
                        .is_none()
                    {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(10)).await;
                }
            })
            .await
            .expect("run must stop after cancellation");
        };

        set_grant(PeerGrant::Custom {
            sessions: false,
            filesystem: false,
            shell: false,
            providers: vec![],
        });
        assert!(matches!(
            ingress.handle_v1(peer, queue()).await,
            Err(SharingRejection::Denied)
        ));
        set_grant(PeerGrant::Full);
        // The wire prompt has no authority field: the owner builds the authority
        // from the authenticated peer, so no payload can carry one.
        let prompt = Prompt::new(querymt_agent_core::protocol::PromptRequest::new(
            id.clone(),
            vec![],
        ));
        let response = ingress
            .handle_v1(
                peer,
                session_ask_for(
                    crate::test_helpers::fixtures::gateway_id(&session),
                    &id,
                    &prompt,
                ),
            )
            .await;
        let Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes)))) = response else {
            panic!("expected Prompt to return a typed handler error: {response:?}");
        };
        assert!(matches!(
            rmp_serde::from_slice::<AgentError>(&bytes).unwrap(),
            AgentError::InvalidPromptContent { .. }
        ));

        let SubmitInputResult::Started {
            run_id: owner_run, ..
        } = session
            .ask(input(InputDelivery::Queue, None))
            .await
            .unwrap()
        else {
            panic!("owner prompt must start");
        };
        let status_request = || {
            session_ask_for(
                crate::test_helpers::fixtures::gateway_id(&session),
                &id,
                &GetRuntimeStatus,
            )
        };
        let Ok(SwarmResponse::Ask(Ok(bytes))) = ingress.handle_v1(peer, status_request()).await
        else {
            panic!("peer should be able to observe the owner's active run");
        };
        let status = rmp_serde::from_slice::<
            querymt_agent_kernel::agent::messages::SessionRuntimeStatus,
        >(&bytes)
        .unwrap();
        assert_eq!(status.active_run_id.as_deref(), Some(owner_run.as_str()));
        assert!(!status.steerable);
        assert!(session.ask(GetRuntimeStatus).await.unwrap().steerable);
        let steer = input(InputDelivery::Steer, Some(owner_run.clone()));
        denied(
            ingress
                .handle_v1(
                    peer,
                    session_ask_for(
                        crate::test_helpers::fixtures::gateway_id(&session),
                        &id,
                        &steer,
                    ),
                )
                .await
                .unwrap(),
        );
        denied(
            ingress
                .handle_v1(
                    peer,
                    session_ask_for(
                        crate::test_helpers::fixtures::gateway_id(&session),
                        &id,
                        &Cancel,
                    ),
                )
                .await
                .unwrap(),
        );

        // Same key as the owner must not return the owner's receipt.
        let first = read_receipt(ingress.handle_v1(peer, queue()).await.unwrap());
        let SubmitInputResult::Queued {
            input_id: peer_input,
            ..
        } = first
        else {
            panic!("peer input must queue");
        };
        assert_ne!(peer_input, "same-key");
        assert!(
            matches!(read_receipt(ingress.handle_v1(peer, queue()).await.unwrap()),
            SubmitInputResult::Queued { input_id, .. } if input_id == peer_input)
        );
        let owner_queue = session
            .ask(SubmitSessionInput::new(SubmitInput {
                client_input_id: Some("owner-pending".into()),
                ..input(InputDelivery::Queue, None).input
            }))
            .await
            .unwrap();
        assert!(matches!(owner_queue, SubmitInputResult::Queued { .. }));
        let discard = DiscardQueuedInput::new("owner-pending".into());
        let result = ingress
            .handle_v1(
                peer,
                session_ask_for(
                    crate::test_helpers::fixtures::gateway_id(&session),
                    &id,
                    &discard,
                ),
            )
            .await
            .unwrap();
        let SwarmResponse::Ask(Ok(bytes)) = result else {
            panic!("expected discard receipt");
        };
        assert!(matches!(
            rmp_serde::from_slice::<DiscardQueuedInputResult>(&bytes).unwrap(),
            DiscardQueuedInputResult::NotPending { .. }
        ));
        session.ask(discard).await.unwrap();

        set_grant(PeerGrant::None);
        assert_eq!(
            session
                .ask(GetRuntimeStatus)
                .await
                .unwrap()
                .active_run_id
                .as_deref(),
            Some(owner_run.as_str())
        );
        session.tell(Cancel).await.unwrap();
        wait_idle().await;
        let stream = config.event_sink.session_stream(&id);
        stream.flush().await;
        let events = config
            .event_sink
            .journal()
            .load_session_stream(&id, None, None)
            .await
            .unwrap();
        assert!(events.iter().any(|event| matches!(&event.kind,
            AgentEventKind::QueuedInputDiscarded { input_id, reason }
                if input_id == &peer_input && reason == "mesh_access_denied")));
        assert!(!events.iter().any(|event| matches!(&event.kind,
            AgentEventKind::QueuedInputStarted { input_id, .. } if input_id == &peer_input)));

        set_grant(PeerGrant::Full);
        wait_idle().await;
        stream.flush().await;
        assert!(history.get_history(&id).await.unwrap().is_empty());
    }

    /// An owner with access policy exporting one session's routes, and a peer
    /// (the owner's own node, as the fixtures share one process-local peer id)
    /// with Full access.
    async fn session_owner_fixture(
        session_id: &str,
    ) -> (
        crate::MeshHandle,
        kameo::actor::ActorRef<SessionActor>,
        libp2p::PeerId,
        tempfile::TempDir,
        Arc<KernelContext>,
    ) {
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let store = mesh.quota_store();
        let peer = *mesh.peer_id();
        let key = PeerGrantKey {
            host: querymt_remote::NodeId::from_peer_id(peer),
            peer: querymt_remote::NodeId::from_peer_id(peer),
        };
        let initial = store.grant(&key).await.unwrap();
        store
            .replace_grant(&key, initial.revision, PeerGrant::Full)
            .await
            .unwrap();
        let (session, _) = spawn_test_actor_with_id(config.clone(), session_id).await;
        crate::test_helpers::fixtures::serve_session(&mesh, &session, &config, session_id);
        (mesh, session, peer, dir, config)
    }

    fn not_delivered_actor_not_running(
        response: Result<
            kameo::remote::messaging::SwarmResponse,
            querymt_remote::mesh_ingress::SharingRejection,
        >,
    ) {
        use kameo::remote::messaging::SwarmResponse;
        let Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes)))) = response else {
            panic!("expected a typed refusal, got {response:?}");
        };
        let error: querymt_agent_kernel::error::AgentError = rmp_serde::from_slice(&bytes).unwrap();
        let failure = error.transport_failure().expect("typed transport failure");
        assert_eq!(
            failure.kind,
            querymt_remote::RemoteTransportFailureKind::ActorUnavailable
        );
        assert!(failure.proven_not_delivered());
        assert!(failure.is_retryable_kind());
    }

    #[tokio::test]
    async fn reference_reused_by_another_session() {
        use querymt_agent_kernel::agent::messages::Cancel;
        use querymt_remote::mesh_ingress::MeshIngress;

        let (mesh, session, peer, _dir, config) = session_owner_fixture("session-b").await;
        let ingress = mesh.inbound_router();
        // The reference of session A now belongs to session B.
        not_delivered_actor_not_running(
            ingress
                .handle_v1(
                    peer,
                    session_ask_for(
                        crate::test_helpers::fixtures::gateway_id(&session),
                        "session-a",
                        &Cancel,
                    ),
                )
                .await,
        );
        // The refusal runs no handler: the actor saw no message at all.
        let status =
            querymt_agent_kernel::agent::local_endpoint::test_endpoint(session.clone(), &config)
                .get_runtime_status()
                .await
                .unwrap();
        assert_eq!(
            status.phase,
            querymt_agent_core::runtime_status::SessionRuntimePhase::Idle
        );
    }

    #[tokio::test]
    async fn mode_change_aimed_at_another_session() {
        use querymt_agent_kernel::agent::messages::SetMode;
        use querymt_remote::mesh_ingress::MeshIngress;

        let (mesh, session, peer, _dir, config) = session_owner_fixture("session-b").await;
        let ingress = mesh.inbound_router();
        let local =
            querymt_agent_kernel::agent::local_endpoint::test_endpoint(session.clone(), &config);
        let before = local.get_mode().await.unwrap();
        assert_ne!(before, AgentMode::Plan);
        not_delivered_actor_not_running(
            ingress
                .handle_v1(
                    peer,
                    session_ask_for(
                        crate::test_helpers::fixtures::gateway_id(&session),
                        "session-a",
                        &SetMode {
                            mode: AgentMode::Plan,
                        },
                    ),
                )
                .await,
        );
        assert_eq!(local.get_mode().await.unwrap(), before);
    }

    /// A runtime of its own on a guarded mesh that grants this node itself Full
    /// access: its sessions are served through gateways, as in production.
    async fn owner_runtime_on_guarded_mesh() -> (
        Arc<querymt_agent_kernel::agent::handle::AgentRuntime>,
        crate::MeshHandle,
        libp2p::PeerId,
        tempfile::TempDir,
    ) {
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let store = mesh.quota_store();
        let peer = *mesh.peer_id();
        let key = PeerGrantKey {
            host: querymt_remote::NodeId::from_peer_id(peer),
            peer: querymt_remote::NodeId::from_peer_id(peer),
        };
        let initial = store.grant(&key).await.unwrap();
        store
            .replace_grant(&key, initial.revision, PeerGrant::Full)
            .await
            .unwrap();
        let handle = Arc::new(crate::extension::handle_with_mesh(config));
        handle.set_mesh(mesh.clone());
        (handle, mesh, peer, dir)
    }

    /// A session that is unloaded and loaded again on its owner is served by a
    /// new gateway; a reference from before the unload is refused as "actor not
    /// running", not delivered.
    #[tokio::test]
    async fn session_loaded_again_on_the_owner() {
        use querymt_agent_kernel::agent::messages::GetMode;
        use querymt_agent_kernel::agent::session_materializer::PreparedSessionResult;
        use querymt_remote::mesh_ingress::MeshIngress;

        let (handle, mesh, peer, _dir) = owner_runtime_on_guarded_mesh().await;
        let prepared = handle
            .session_materializer
            .prepare_new_session(querymt_agent_core::protocol::NewSessionRequest::new(
                std::path::PathBuf::new(),
            ))
            .await
            .unwrap();
        let id = prepared.session_id.clone();
        querymt_agent_kernel::agent::session_registry::register_prepared_session(
            &handle.registry,
            &prepared,
        )
        .await;
        handle
            .session_materializer
            .finalize_session(&prepared)
            .await
            .unwrap();
        let before = handle
            .session_gateway_id(&id)
            .await
            .expect("the loaded session has a gateway");
        let ingress = mesh.inbound_router();
        let response = ingress
            .handle_v1(peer, session_ask_for(before, &id, &GetMode))
            .await;
        assert!(
            matches!(
                response,
                Ok(kameo::remote::messaging::SwarmResponse::Ask(Ok(_)))
            ),
            "{response:?}"
        );

        // Unload.
        let actor = prepared.actor_ref.clone();
        drop(prepared);
        handle
            .registry
            .lock()
            .await
            .remove_local_if_same_actor(&id, actor.id());
        actor.kill();
        actor.wait_for_shutdown().await;

        // Load again.
        let PreparedSessionResult::Prepared(reloaded) = handle
            .session_materializer
            .prepare_resume_session(
                querymt_agent_core::protocol::ResumeSessionRequest::new(
                    querymt_agent_core::protocol::SessionId::from(id.clone()),
                    std::path::PathBuf::new(),
                ),
                Some(&handle.registry),
            )
            .await
            .unwrap()
        else {
            panic!("the unloaded session is prepared again");
        };
        querymt_agent_kernel::agent::session_registry::register_prepared_session(
            &handle.registry,
            &reloaded,
        )
        .await;
        handle
            .session_materializer
            .finalize_session(&reloaded)
            .await
            .unwrap();
        let after = handle.session_gateway_id(&id).await.expect("a new gateway");
        assert_ne!(before, after, "the reloaded session has its own gateway");

        // The unload withdrew the old gateway's routes: the router itself
        // answers that no such actor is running, and nothing was delivered.
        let stale = ingress
            .handle_v1(peer, session_ask_for(before, &id, &GetMode))
            .await;
        assert!(
            matches!(
                stale,
                Ok(kameo::remote::messaging::SwarmResponse::Ask(Err(
                    RemoteSendError::ActorNotRunning
                )))
            ),
            "{stale:?}"
        );
        let response = ingress
            .handle_v1(peer, session_ask_for(after, &id, &GetMode))
            .await;
        assert!(
            matches!(
                response,
                Ok(kameo::remote::messaging::SwarmResponse::Ask(Ok(_)))
            ),
            "{response:?}"
        );
    }

    /// When a node's mesh is replaced by another, a reference obtained through
    /// the first mesh is refused as "actor not running", and the session can be
    /// looked up in the second.
    #[tokio::test]
    async fn mesh_replaced() {
        use querymt_agent_kernel::agent::messages::GetMode;
        use querymt_remote::mesh_ingress::MeshIngress;

        let (handle, first, peer, _dir) = owner_runtime_on_guarded_mesh().await;
        // The same node with an export runtime of its own: one process runs one swarm.
        let second = first.with_separate_export_runtime();
        let second_peer = *second.peer_id();

        let prepared = handle
            .session_materializer
            .prepare_new_session(querymt_agent_core::protocol::NewSessionRequest::new(
                std::path::PathBuf::new(),
            ))
            .await
            .unwrap();
        let id = prepared.session_id.clone();
        querymt_agent_kernel::agent::session_registry::register_prepared_session(
            &handle.registry,
            &prepared,
        )
        .await;
        let name = crate::scope::scoped_session(&crate::MeshScopeId::lan_default(), &id);
        let old = handle.session_gateway_id(&id).await.expect("a gateway");
        assert!(first.has_re_register_fn(&name));
        let response = first
            .inbound_router()
            .handle_v1(peer, session_ask_for(old, &id, &GetMode))
            .await;
        assert!(
            matches!(
                response,
                Ok(kameo::remote::messaging::SwarmResponse::Ask(Ok(_)))
            ),
            "{response:?}"
        );

        handle.set_mesh(second.clone());

        let stale = first
            .inbound_router()
            .handle_v1(peer, session_ask_for(old, &id, &GetMode))
            .await;
        assert!(
            matches!(
                stale,
                Ok(kameo::remote::messaging::SwarmResponse::Ask(Err(
                    RemoteSendError::ActorNotRunning
                )))
            ),
            "{stale:?}"
        );
        assert!(!first.has_re_register_fn(&name));
        assert!(second.has_re_register_fn(&name));
        let new = handle.session_gateway_id(&id).await.expect("a new gateway");
        assert_ne!(old, new);
        let response = second
            .inbound_router()
            .handle_v1(second_peer, session_ask_for(new, &id, &GetMode))
            .await;
        assert!(
            matches!(
                response,
                Ok(kameo::remote::messaging::SwarmResponse::Ask(Ok(_)))
            ),
            "{response:?}"
        );
    }

    /// Loads a session on `handle` and serves it, as a session loaded on a node
    /// that is in a mesh is. Returns the session's actor and its gateway's id.
    async fn loaded_and_served(
        handle: &querymt_agent_kernel::agent::handle::AgentRuntime,
    ) -> (
        String,
        kameo::actor::ActorRef<SessionActor>,
        kameo::actor::ActorId,
    ) {
        let prepared = handle
            .session_materializer
            .prepare_new_session(querymt_agent_core::protocol::NewSessionRequest::new(
                std::path::PathBuf::new(),
            ))
            .await
            .unwrap();
        querymt_agent_kernel::agent::session_registry::register_prepared_session(
            &handle.registry,
            &prepared,
        )
        .await;
        handle
            .session_materializer
            .finalize_session(&prepared)
            .await
            .unwrap();
        let id = prepared.session_id.clone();
        let gateway = handle.session_gateway_id(&id).await.expect("a gateway");
        (id, prepared.actor_ref.clone(), gateway)
    }

    /// The answer is "actor not running", not delivered: typed by a route, or
    /// the router's own once the routes are withdrawn.
    fn refused_as_not_running(
        response: Result<
            kameo::remote::messaging::SwarmResponse,
            querymt_remote::mesh_ingress::SharingRejection,
        >,
    ) {
        if matches!(
            response,
            Ok(kameo::remote::messaging::SwarmResponse::Ask(Err(
                RemoteSendError::ActorNotRunning
            )))
        ) {
            return;
        }
        not_delivered_actor_not_running(response);
    }

    #[tokio::test]
    async fn request_after_the_session_was_unloaded() {
        use querymt_agent_kernel::agent::messages::GetMode;
        use querymt_remote::mesh_ingress::MeshIngress;

        let (handle, mesh, peer, _dir) = owner_runtime_on_guarded_mesh().await;
        let (id, actor, gateway) = loaded_and_served(&handle).await;
        // The reference the peer obtained while the session was loaded.
        let ingress = mesh.inbound_router();
        assert!(matches!(
            ingress
                .handle_v1(peer, session_ask_for(gateway, &id, &GetMode))
                .await,
            Ok(kameo::remote::messaging::SwarmResponse::Ask(Ok(_)))
        ));

        handle
            .registry
            .lock()
            .await
            .remove_local_if_same_actor(&id, actor.id());
        actor.kill();
        actor.wait_for_shutdown().await;

        refused_as_not_running(
            ingress
                .handle_v1(peer, session_ask_for(gateway, &id, &GetMode))
                .await,
        );
    }

    /// A session that fails is refused by its routes at once, before the
    /// gateway has seen it stop, and the gateway then withdraws its routes and
    /// names.
    #[tokio::test]
    async fn request_between_the_session_stopping_and_its_routes_being_withdrawn() {
        use querymt_agent_kernel::agent::messages::SetMode;
        use querymt_remote::mesh_ingress::MeshIngress;

        let (handle, mesh, peer, _dir) = owner_runtime_on_guarded_mesh().await;
        let (id, actor, gateway) = loaded_and_served(&handle).await;
        let name = crate::scope::scoped_session(&crate::MeshScopeId::lan_default(), &id);
        assert!(mesh.has_re_register_fn(&name));
        let ingress = mesh.inbound_router();

        // The session actor is killed and the request sent before anything
        // yields to the gateway: the routes are still there.
        actor.kill();
        assert!(
            !ingress.registered_messages(gateway).is_empty(),
            "the routes have not been withdrawn yet"
        );
        let response = ingress
            .handle_v1(
                peer,
                session_ask_for(
                    gateway,
                    &id,
                    &SetMode {
                        mode: AgentMode::Plan,
                    },
                ),
            )
            .await;
        not_delivered_actor_not_running(response);

        // The gateway watches the session: routes and names go.
        tokio::time::timeout(Duration::from_secs(5), async {
            while !ingress.registered_messages(gateway).is_empty() || mesh.has_re_register_fn(&name)
            {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the gateway withdraws its routes and names");
    }

    #[tokio::test]
    async fn request_for_the_session_the_actor_serves() {
        use querymt_agent_kernel::agent::messages::SetMode;
        use querymt_remote::mesh_ingress::MeshIngress;

        let (mesh, session, peer, _dir, config) = session_owner_fixture("session-b").await;
        let ingress = mesh.inbound_router();
        let response = ingress
            .handle_v1(
                peer,
                session_ask_for(
                    crate::test_helpers::fixtures::gateway_id(&session),
                    "session-b",
                    &SetMode {
                        mode: AgentMode::Plan,
                    },
                ),
            )
            .await;
        assert!(
            matches!(
                response,
                Ok(kameo::remote::messaging::SwarmResponse::Ask(Ok(_)))
            ),
            "{response:?}"
        );
        assert_eq!(
            querymt_agent_kernel::agent::local_endpoint::test_endpoint(session, &config)
                .get_mode()
                .await
                .unwrap(),
            AgentMode::Plan
        );
    }

    #[tokio::test]
    async fn paged_history_request_from_another_node() {
        use crate::wire::GetMode as Wire;
        use kameo::remote::messaging::{SwarmRequest, SwarmResponse};
        use querymt_remote::mesh_ingress::MeshIngress;

        let (mesh, session, peer, _dir, _config) = session_owner_fixture(TEST_SESSION).await;
        let ingress = mesh.inbound_router();
        let request = |message_remote_id: &'static str, payload: Vec<u8>| SwarmRequest::Ask {
            actor_id: crate::test_helpers::fixtures::gateway_id(&session),
            actor_remote_id: "querymt::SessionActor".into(),
            message_remote_id: message_remote_id.into(),
            payload,
            mailbox_timeout: None,
            reply_timeout: None,
            immediate: false,
        };
        // The paged history messages of the older builds are not served:
        // neither under their old ids nor under an id of the session wire.
        let session_id = TEST_SESSION.to_string();
        let payload = rmp_serde::to_vec_named(&Wire { session_id }).unwrap();
        let since = request("querymt::session::GetEventStreamSince", payload.clone());
        let whole = request("querymt::session::GetEventStream", payload);
        for removed in [since, whole] {
            // The owner answers "unknown message" and returns no events.
            assert!(
                matches!(
                    ingress.handle_v1(peer, removed).await,
                    Ok(SwarmResponse::Ask(Err(
                        RemoteSendError::UnknownMessage { .. }
                    )))
                ),
                "a removed paged history request is not served"
            );
        }
    }

    #[tokio::test]
    async fn session_request_without_a_session_id() {
        use kameo::remote::messaging::{SwarmRequest, SwarmResponse};
        use querymt_remote::mesh_ingress::MeshIngress;

        #[derive(serde::Serialize)]
        struct BareSetMode {
            mode: AgentMode,
        }

        let (mesh, session, peer, _dir, config) = session_owner_fixture("session-b").await;
        let ingress = mesh.inbound_router();
        let local =
            querymt_agent_kernel::agent::local_endpoint::test_endpoint(session.clone(), &config);
        let before = local.get_mode().await.unwrap();
        // The bare message, without the session id the owner requires.
        let legacy = || SwarmRequest::Ask {
            actor_id: crate::test_helpers::fixtures::gateway_id(&session),
            actor_remote_id: "querymt::SessionActor".into(),
            message_remote_id: "querymt::session::SetMode".into(),
            payload: rmp_serde::to_vec_named(&BareSetMode {
                mode: AgentMode::Plan,
            })
            .unwrap(),
            mailbox_timeout: None,
            reply_timeout: None,
            immediate: false,
        };
        assert!(matches!(
            ingress.handle_v1(peer, legacy()).await,
            Ok(SwarmResponse::Ask(Err(_)))
        ));
        assert_eq!(local.get_mode().await.unwrap(), before);
    }

    /// A holder's request to a session actor that has stopped is refused as not
    /// delivered, through the sharing protocol and the owner's ingress; the
    /// recovery engine replaces the attachment on this failure.
    #[tokio::test]
    async fn holder_request_to_a_stopped_session_actor_is_not_delivered() {
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};
        use querymt_remote::{DeliveryCertainty, NodeId, RemoteTransportFailureKind};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let peer = *mesh.peer_id();
        let store = mesh.quota_store();
        let key = PeerGrantKey {
            host: NodeId::from_peer_id(peer),
            peer: NodeId::from_peer_id(peer),
        };
        let initial = store.grant(&key).await.unwrap();
        store
            .replace_grant(
                &key,
                initial.revision,
                PeerGrant::Custom {
                    sessions: true,
                    filesystem: false,
                    shell: false,
                    providers: vec![],
                },
            )
            .await
            .unwrap();
        let (session, id) = spawn_test_actor_with_id(config.clone(), "stopped-owner-actor").await;
        crate::test_helpers::fixtures::serve_session(&mesh, &session, &config, &id);
        let holder = std::sync::Arc::new(crate::actor_ref::RemoteSession {
            actor_ref: crate::test_helpers::fixtures::gateway_ref(&session).await,
            peer_label: "owner".into(),
            remote_node_id: Some(peer.to_string()),
            mesh: Some(Arc::new(mesh.clone())),
            session_id: id.clone(),
        });

        holder.get_mode().await.expect("the live actor answers");
        session.kill();
        session.wait_for_shutdown().await;
        let failure = holder
            .get_mode()
            .await
            .unwrap_err()
            .transport_failure()
            .cloned()
            .expect("a typed transport failure");
        assert_eq!(
            failure.kind,
            RemoteTransportFailureKind::ActorUnavailable,
            "{failure:?}"
        );
        assert_eq!(failure.delivery, DeliveryCertainty::NotDelivered);
    }

    /// A viewer holding an attachment to a session of a guarded owner: the
    /// holder's requests reach the owner's ingress as the sharing protocol
    /// delivers them, so the owner's grant decides them.
    struct ReusedAttachment {
        viewer: querymt_agent_kernel::agent::handle::AgentRuntime,
        owner: Arc<KernelContext>,
        session: kameo::actor::ActorRef<SessionActor>,
        id: String,
        connected: crate::handle::remote_connect::ConnectedRemoteSession,
        store: Arc<dyn querymt_remote::peer_access::quota::QuotaStore>,
        key: querymt_remote::peer_access::PeerGrantKey,
        grant: querymt_remote::peer_access::PeerGrant,
        revision: Uuid,
        _dirs: (TempDir, TempDir),
    }

    impl ReusedAttachment {
        async fn new(name: &str) -> Self {
            use crate::handle::remote_connect::{ConnectedRemoteSession, RemoteConnectOutcome};
            use querymt_remote::NodeId;
            use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

            let (owner, owner_dir) = test_agent_config().await;
            let mesh = bootstrap_guarded_lan(&owner_dir).await;
            let peer = *mesh.peer_id();
            let store = mesh.quota_store();
            let key = PeerGrantKey {
                host: NodeId::from_peer_id(peer),
                peer: NodeId::from_peer_id(peer),
            };
            let grant = PeerGrant::Custom {
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![],
            };
            let initial = store.grant(&key).await.unwrap();
            let allowed = store
                .replace_grant(&key, initial.revision, grant.clone())
                .await
                .unwrap();
            let (session, id) = spawn_test_actor_with_id(owner.clone(), name).await;
            crate::test_helpers::fixtures::serve_session(&mesh, &session, &owner, &id);
            let (viewer_config, viewer_dir) = test_agent_config().await;
            let viewer = crate::extension::handle_with_mesh(viewer_config);
            let session_ref = std::sync::Arc::new(crate::actor_ref::RemoteSession {
                actor_ref: crate::test_helpers::fixtures::gateway_ref(&session).await,
                peer_label: "owner".into(),
                remote_node_id: Some(peer.to_string()),
                mesh: Some(Arc::new(mesh.clone())),
                session_id: id.clone(),
            });
            let connected = ConnectedRemoteSession {
                session_ref,
                attachment_id: 1,
                bookmark: Some(
                    querymt_agent_kernel::session::store::RemoteSessionBookmark {
                        session_id: id.clone(),
                        node_id: peer.to_string(),
                        peer_label: "owner".into(),
                        cwd: None,
                        created_at: 0,
                        title: None,
                        fork_origin: None,
                    },
                ),
                outcome: RemoteConnectOutcome::Reused,
            };
            Self {
                viewer,
                owner,
                session,
                id,
                connected,
                store: store.clone(),
                key,
                grant,
                revision: allowed.revision,
                _dirs: (owner_dir, viewer_dir),
            }
        }

        async fn emit_on_owner(&self, count: usize) {
            for _ in 0..count {
                self.owner
                    .emit_event_persisted(&self.id, AgentEventKind::SessionCreated)
                    .await
                    .unwrap();
            }
        }

        async fn load(&self) -> Result<(), querymt_agent_kernel::error::AgentError> {
            self.viewer
                .sync_remote_for_load(&self.id, &self.connected, false)
                .await
        }
    }

    #[tokio::test]
    async fn reopening_while_attached_asks_the_owner_once() {
        let fixture = ReusedAttachment::new("reopen-once").await;
        fixture.emit_on_owner(3).await;
        fixture.load().await.expect("the first load");

        // The attachment is still active and the owner has nothing new.
        let probe = querymt_agent_kernel::agent::load_telemetry::LoadProbe::start();
        fixture.load().await.expect("the reopening");
        let (requests, events) = probe.mesh_delta();
        assert_eq!(requests, 1, "one history request for the load");
        assert_eq!(events, 0, "no event crosses the mesh again");
        fixture.session.kill();
    }

    #[tokio::test]
    async fn reopening_while_still_attached() {
        let fixture = ReusedAttachment::new("reopen-attached").await;
        fixture.emit_on_owner(3).await;
        fixture.load().await.expect("the first load");
        let held = || async {
            fixture
                .viewer
                .config
                .event_sink
                .journal()
                .load_remote_history(
                    &fixture.id,
                    &fixture.connected.bookmark.as_ref().unwrap().node_id,
                )
                .await
                .unwrap()
                .len()
        };
        let before = held().await;

        // The attachment stays active while the owner gains events.
        fixture.emit_on_owner(4).await;
        fixture.load().await.expect("the reopening");
        assert_eq!(held().await, before + 4, "the load includes the new events");
        fixture.session.kill();
    }

    /// A gap in the events relayed live is repaired with chunked requests: the
    /// owner serves no other history message.
    #[tokio::test]
    async fn gap_in_the_live_relay() {
        let fixture = ReusedAttachment::new("relay-gap").await;
        fixture.emit_on_owner(5).await;
        let node_id = fixture.connected.bookmark.as_ref().unwrap().node_id.clone();
        let sink = fixture.viewer.config.event_sink.clone();
        let state = sink.remote_sync(&fixture.id, &node_id);
        let tip = crate::event_backfill::recover_source_gap(
            &sink,
            &fixture.connected.session_ref,
            &state,
            "owner",
            0,
            None,
        )
        .await
        .expect("the gap is fetched with chunk requests");
        let owner_tip = fixture
            .owner
            .event_sink
            .journal()
            .max_stream_seq(&fixture.id)
            .await
            .unwrap();
        assert_eq!(tip, owner_tip);
        let held = sink
            .journal()
            .load_session_stream(&fixture.id, None, None)
            .await
            .unwrap();
        assert_eq!(held.len() as i64, owner_tip);
        fixture.session.kill();
    }

    #[tokio::test]
    async fn owner_denies_history_on_a_reused_attachment() {
        use querymt_agent_kernel::error::AgentError;
        use querymt_remote::peer_access::PeerGrant;

        let fixture = ReusedAttachment::new("reopen-denied").await;
        fixture.emit_on_owner(3).await;
        fixture.load().await.expect("the first load");

        let revoked = fixture
            .store
            .replace_grant(&fixture.key, fixture.revision, PeerGrant::None)
            .await
            .unwrap();
        let error = fixture.load().await.expect_err("history is denied");
        assert!(matches!(error, AgentError::MeshAccessDenied), "{error:?}");

        // The denial holds, rather than being answered from the local copy,
        // until the owner permits the read again.
        let error = fixture.load().await.expect_err("still denied");
        assert!(matches!(error, AgentError::MeshAccessDenied), "{error:?}");
        fixture
            .store
            .replace_grant(&fixture.key, revoked.revision, fixture.grant.clone())
            .await
            .unwrap();
        fixture.load().await.expect("loads again once permitted");
        fixture.session.kill();
    }

    /// The event subscription, unsubscription and attachment check, which the
    /// session's gateway serves (design D8, G4, G9) without the session's mailbox.
    mod session_gateway {
        use super::*;
        use crate::EventRelayActor;
        use crate::remote_actor_impl::register_session_relay;
        use crate::session_gateway::SessionGateway;
        use crate::test_helpers::fixtures::{gateway_id, serve_session_with_events};
        use crate::wire::{Subscribe, Unsubscribe, VerifyAttachment};
        use kameo::message::{Context, Message};
        use kameo::remote::messaging::{SwarmRequest, SwarmResponse};
        use querymt_agent_core::events::AgentEventKind;
        use querymt_agent_kernel::agent::messages::{AttachmentStatus, GetMode};
        use querymt_agent_kernel::agent::session_actor::SessionActor;
        use querymt_agent_kernel::error::AgentError;
        use querymt_remote::NodeId;
        use querymt_remote::mesh_ingress::MeshIngress;
        use querymt_remote::mesh_ingress::SharingRejection;
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

        /// Keeps the session's actor busy until it is released: what a request
        /// that takes a long time does to the mailbox.
        struct Hold(Arc<tokio::sync::Notify>);

        impl Message<Hold> for SessionActor {
            type Reply = ();

            async fn handle(&mut self, msg: Hold, _ctx: &mut Context<Self, Self::Reply>) {
                msg.0.notified().await;
            }
        }

        /// An owner node with a served session and a peer (this process) that
        /// holds a relay for it.
        struct Owner {
            config: Arc<KernelContext>,
            viewer: Arc<KernelContext>,
            mesh: querymt_remote::MeshHandle,
            peer: libp2p::PeerId,
            session: ActorRef<SessionActor>,
            id: String,
            relay: ActorRef<EventRelayActor>,
            relay_ref: kameo::actor::RemoteActorRef<EventRelayActor>,
            _dirs: (TempDir, TempDir),
        }

        impl Owner {
            async fn start(id: &str, grant: PeerGrant) -> Self {
                let (config, dir) = test_agent_config().await;
                let (viewer, viewer_dir) = test_agent_config().await;
                let mesh = bootstrap_guarded_lan(&dir).await;
                // Kameo exports fixture actors with the single process-local peer ID.
                let peer = *mesh.peer_id();
                let key = PeerGrantKey {
                    host: NodeId::from_peer_id(peer),
                    peer: NodeId::from_peer_id(peer),
                };
                let store = mesh.quota_store();
                let initial = store.grant(&key).await.unwrap();
                store
                    .replace_grant(&key, initial.revision, grant)
                    .await
                    .unwrap();
                let (session, id) = spawn_test_actor_with_id(config.clone(), id).await;
                serve_session_with_events(
                    &mesh,
                    &session,
                    &config,
                    &id,
                    Some(config.event_sink.fanout().clone()),
                );
                let relay = EventRelayActor::spawn(
                    EventRelayActor::new(
                        viewer.event_sink.clone(),
                        id.clone(),
                        "test relay".into(),
                        Some(peer.to_string()),
                        None,
                    )
                    .with_gap_source(endpoint_of(
                        &id,
                        session.clone(),
                        &config,
                    )),
                );
                register_session_relay(mesh.inbound_router(), &relay, peer, &id);
                let relay_ref = relay.clone().into_remote_ref().await;
                Self {
                    config,
                    viewer,
                    mesh,
                    peer,
                    session,
                    id,
                    relay,
                    relay_ref,
                    _dirs: (dir, viewer_dir),
                }
            }

            fn request<M>(&self, message: &M) -> SwarmRequest
            where
                M: crate::wire::ToWire,
                M::Wire: serde::Serialize,
                SessionGateway: kameo::remote::RemoteMessage<M::Wire>,
            {
                session_ask_for(gateway_id(&self.session), &self.id, message)
            }

            fn relay_actor_id(&self) -> u64 {
                self.relay.id().sequence_id()
            }

            fn subscribe(&self, name: &str) -> SwarmRequest {
                self.request(&Subscribe {
                    session_id: self.id.clone(),
                    relay_actor_id: self.relay_actor_id(),
                    relay_ref: self.relay_ref.clone(),
                    relay_dht_name: name.into(),
                })
            }

            fn unsubscribe(&self, relay_actor_id: u64, name: &str) -> SwarmRequest {
                self.request(&Unsubscribe {
                    session_id: self.id.clone(),
                    relay_actor_id,
                    relay_dht_name: name.into(),
                })
            }

            async fn send(&self, request: SwarmRequest) -> Result<SwarmResponse, SharingRejection> {
                self.mesh
                    .inbound_router()
                    .handle_v1(self.peer, request)
                    .await
            }

            async fn acknowledged(&self, request: SwarmRequest) {
                let response = self.send(request).await;
                assert!(
                    matches!(response, Ok(SwarmResponse::Ask(Ok(_)))),
                    "{response:?}"
                );
            }

            async fn refused_with(&self, request: SwarmRequest) -> AgentError {
                let Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes)))) =
                    self.send(request).await
                else {
                    panic!("expected a handler error");
                };
                rmp_serde::from_slice(&bytes).unwrap()
            }

            async fn attachment(&self, relay_actor_id: u64, name: &str) -> bool {
                let request = self.request(&VerifyAttachment {
                    session_id: self.id.clone(),
                    relay_actor_id,
                    relay_dht_name: name.into(),
                });
                let Ok(SwarmResponse::Ask(Ok(bytes))) = self.send(request).await else {
                    panic!("attachment check was not answered");
                };
                rmp_serde::from_slice::<AttachmentStatus>(&bytes)
                    .unwrap()
                    .subscribed
            }

            /// Occupies the session's mailbox until the returned handle is notified.
            async fn hold_the_session(&self) -> Arc<tokio::sync::Notify> {
                let release = Arc::new(tokio::sync::Notify::new());
                self.session.tell(Hold(release.clone())).await.unwrap();
                assert!(
                    tokio::time::timeout(Duration::from_millis(200), self.session.ask(GetMode))
                        .await
                        .is_err(),
                    "the session's mailbox must be busy"
                );
                release
            }

            async fn emit(&self, content: &str) {
                self.config
                    .emit_event_persisted(
                        &self.id,
                        AgentEventKind::PromptReceived {
                            slash_command: None,
                            content: content.into(),
                            message_id: None,
                        },
                    )
                    .await
                    .unwrap();
            }

            async fn shut_down(self) {
                self.relay.kill();
                self.session.kill();
                self.mesh.shutdown().await;
            }
        }

        fn sessions_grant() -> PeerGrant {
            PeerGrant::Custom {
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![],
            }
        }

        #[tokio::test]
        async fn older_attaching_agent_newer_owner() {
            let owner = Owner::start("older-attaching-agent", PeerGrant::Full).await;
            // The prompt as a build from before this change sends it: the old
            // message id, with a payload of that build's form.
            let prompt = querymt_agent_kernel::agent::messages::Prompt::new(
                querymt_agent_core::protocol::PromptRequest::new(
                    owner.id.clone(),
                    vec!["hello".into()],
                ),
            );
            // That build's envelope: `ForSession { session_id, message: Prompt { req } }`.
            #[derive(serde::Serialize)]
            struct OldPrompt<'a> {
                req: &'a querymt_agent_core::protocol::PromptRequest,
            }
            #[derive(serde::Serialize)]
            struct ForSession<'a> {
                session_id: &'a str,
                message: OldPrompt<'a>,
            }
            let mut request = owner.request(&prompt);
            let SwarmRequest::Ask {
                message_remote_id,
                payload,
                ..
            } = &mut request
            else {
                unreachable!()
            };
            *message_remote_id = "querymt::Prompt".into();
            *payload = rmp_serde::to_vec_named(&ForSession {
                session_id: &owner.id,
                message: OldPrompt { req: &prompt.req },
            })
            .unwrap();
            assert!(matches!(
                owner.send(request).await,
                Ok(SwarmResponse::Ask(Err(
                    RemoteSendError::UnknownMessage { .. }
                )))
            ));
            // No run was started and no prompt was recorded.
            let status = owner
                .session
                .ask(querymt_agent_kernel::agent::messages::GetRuntimeStatus)
                .await
                .unwrap();
            assert!(status.active_run_id.is_none());
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn subscription_while_the_session_is_busy() {
            let owner = Owner::start("busy-subscription", sessions_grant()).await;
            let release = owner.hold_the_session().await;
            tokio::time::timeout(
                Duration::from_secs(1),
                owner.acknowledged(owner.subscribe("relay/busy")),
            )
            .await
            .expect("the subscription must not wait for the busy session");
            release.notify_one();
            owner.shut_down().await;
        }

        /// A peer's prompt, steer and cancel are in flight together (nothing is
        /// awaited between the sends) while the session is busy. They reach the
        /// session through its mailbox in the order they were sent: the prompt
        /// queues behind the peer's running turn, the steer is accepted by it,
        /// and the cancel discards the steer, never the other way round.
        #[tokio::test]
        #[expect(
            clippy::excessive_nesting,
            reason = "baseline debt; split, do not copy"
        )]
        async fn prompt_steer_cancel_from_one_peer_keep_their_order() {
            use crate::test_helpers::seed_loopback_peer_run;
            use querymt_agent_kernel::agent::messages::{Cancel, Prompt, SubmitSessionInput};
            use querymt_agent_kernel::agent::turn_control::{
                InputDelivery, SubmitInput, SubmitInputResult,
            };

            let owner = Owner::start("peer-turn-order", PeerGrant::Full).await;
            let run_id = seed_loopback_peer_run(&owner.session, &owner.config, &owner.mesh).await;
            let mut events = owner.config.event_sink.fanout().subscribe();
            let release = owner.hold_the_session().await;

            let prompt = owner.request(&Prompt::new(
                querymt_agent_core::protocol::PromptRequest::new(
                    owner.id.clone(),
                    vec!["queued prompt".into()],
                ),
            ));
            let steer = owner.request(&SubmitSessionInput::new(SubmitInput {
                session_id: owner.id.clone(),
                client_input_id: None,
                expected_run_id: Some(run_id),
                delivery: InputDelivery::Steer,
                prompt: vec!["steer".into()],
            }));
            let cancel = owner.request(&Cancel);
            // The prompt waits for a turn that never completes here, so its
            // answer is not awaited past a short time.
            let (_prompt_answer, steered, cancelled, ()) = tokio::join!(
                tokio::time::timeout(Duration::from_millis(500), owner.send(prompt)),
                owner.send(steer),
                owner.send(cancel),
                async {
                    tokio::time::sleep(Duration::from_millis(100)).await;
                    release.notify_one();
                },
            );

            let Ok(SwarmResponse::Ask(Ok(bytes))) = steered else {
                panic!("the steer must be accepted by the peer's own run: {steered:?}");
            };
            assert!(matches!(
                rmp_serde::from_slice::<SubmitInputResult>(&bytes).unwrap(),
                SubmitInputResult::Steered { .. }
            ));
            assert!(
                matches!(cancelled, Ok(SwarmResponse::Ask(Ok(_)))),
                "{cancelled:?}"
            );

            let mut seen = Vec::new();
            tokio::time::timeout(Duration::from_secs(5), async {
                while seen.last() != Some(&"SteeringDiscarded") {
                    match events.recv().await.unwrap().kind() {
                        AgentEventKind::InputQueued { .. } => seen.push("InputQueued"),
                        AgentEventKind::SteeringAccepted { .. } => seen.push("SteeringAccepted"),
                        AgentEventKind::SteeringDiscarded { .. } => seen.push("SteeringDiscarded"),
                        _ => {}
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("events seen: {seen:?}"));
            assert_eq!(
                seen,
                ["InputQueued", "SteeringAccepted", "SteeringDiscarded"],
                "prompt, steer and cancel are handled in the order they were sent"
            );
            owner.shut_down().await;
        }

        #[tokio::test]
        #[expect(
            clippy::excessive_nesting,
            reason = "baseline debt; split, do not copy"
        )]
        async fn event_produced_right_after_the_acknowledgement() {
            let owner = Owner::start("event-after-ack", sessions_grant()).await;
            let mut viewer = owner.viewer.event_sink.fanout().subscribe();
            owner.acknowledged(owner.subscribe("relay/after-ack")).await;
            owner.emit("right after the acknowledgement").await;
            tokio::time::timeout(Duration::from_secs(5), async {
                loop {
                    let event = viewer.recv().await.unwrap();
                    if matches!(
                        event.kind(),
                        AgentEventKind::PromptReceived { content, .. }
                            if content == "right after the acknowledgement"
                    ) {
                        break;
                    }
                }
            })
            .await
            .expect("the event must reach the subscriber");
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn attachment_check_while_the_session_is_busy() {
            let owner = Owner::start("busy-attachment-check", sessions_grant()).await;
            owner
                .acknowledged(owner.subscribe("relay/busy-check"))
                .await;
            let release = owner.hold_the_session().await;
            let live = tokio::time::timeout(
                Duration::from_secs(1),
                owner.attachment(owner.relay_actor_id(), "relay/busy-check"),
            )
            .await
            .expect("the check must not wait for the busy session");
            assert!(live);
            release.notify_one();
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn subscriber_without_session_access() {
            let owner = Owner::start("no-session-access", PeerGrant::None).await;
            let fanout = owner.config.event_sink.fanout();
            let baseline = fanout.subscriber_count();
            assert!(matches!(
                owner.send(owner.subscribe("relay/denied")).await,
                Err(SharingRejection::Denied)
            ));
            assert_eq!(
                fanout.subscriber_count(),
                baseline,
                "no delivery is installed"
            );
            owner.shut_down().await;
        }

        #[tokio::test]
        #[expect(
            clippy::excessive_nesting,
            reason = "baseline debt; split, do not copy"
        )]
        async fn same_relay_subscribes_twice() {
            let owner = Owner::start("same-relay-twice", sessions_grant()).await;
            let mut viewer = owner.viewer.event_sink.fanout().subscribe();
            owner.acknowledged(owner.subscribe("relay/twice")).await;
            const EVENTS: usize = 40;
            let producer = {
                let (config, id) = (owner.config.clone(), owner.id.clone());
                tokio::spawn(async move {
                    for n in 0..EVENTS {
                        config
                            .emit_event_persisted(
                                &id,
                                AgentEventKind::PromptReceived {
                                    slash_command: None,
                                    content: format!("event-{n}"),
                                    message_id: None,
                                },
                            )
                            .await
                            .unwrap();
                        tokio::task::yield_now().await;
                    }
                })
            };
            tokio::time::sleep(Duration::from_millis(5)).await;
            owner.acknowledged(owner.subscribe("relay/twice")).await;
            producer.await.unwrap();
            let mut seen = std::collections::BTreeSet::new();
            tokio::time::timeout(Duration::from_secs(10), async {
                while seen.len() < EVENTS {
                    let event = viewer.recv().await.unwrap();
                    if let AgentEventKind::PromptReceived { content, .. } = event.kind()
                        && let Some(n) = content.strip_prefix("event-")
                    {
                        seen.insert(n.parse::<usize>().unwrap());
                    }
                }
            })
            .await
            .unwrap_or_else(|_| panic!("events lost across the replacement: {seen:?}"));
            assert_eq!(seen.len(), EVENTS);
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn unsubscribe_by_name_and_reference() {
            let owner = Owner::start("unsubscribe-by-name", sessions_grant()).await;
            let (id, name) = (owner.relay_actor_id(), "relay/by-name");
            owner.acknowledged(owner.subscribe(name)).await;
            owner
                .acknowledged(owner.unsubscribe(id, "other-name"))
                .await;
            owner.acknowledged(owner.unsubscribe(id + 1, name)).await;
            assert!(
                owner.attachment(id, name).await,
                "neither name nor id matched"
            );
            owner.acknowledged(owner.unsubscribe(id, name)).await;
            assert!(!owner.attachment(id, name).await);
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn unsubscribe_disambiguates_relay_sequence_ids_by_peer_scoped_name() {
            use crate::event_forwarder::EventForwarder;
            let owner = Owner::start("unsubscribe-disambiguates", sessions_grant()).await;
            let egress = owner.mesh.sharing_egress();
            let handle = || {
                EventForwarder::start(
                    owner.config.event_sink.fanout(),
                    owner.relay_ref.clone(),
                    "test".into(),
                    owner.id.clone(),
                    egress.clone(),
                )
            };
            let peer = || {
                libp2p::identity::Keypair::generate_ed25519()
                    .public()
                    .to_peer_id()
            };
            let (a, b) = (
                kameo::actor::ActorId::new_with_peer_id(42, peer()),
                kameo::actor::ActorId::new_with_peer_id(42, peer()),
            );
            let mut gateway = SessionGateway::for_test(&owner.session, &owner.config);
            gateway.insert_forwarder(a, "relay/peer-a", handle());
            assert!(
                !gateway.remove_forwarder(b, "relay/peer-a"),
                "another peer's sequence ID cannot unsubscribe A"
            );
            gateway.insert_forwarder(b, "relay/peer-b", handle());
            assert!(!gateway.remove_forwarder(a, "relay/peer-b"));
            assert!(
                gateway.remove_forwarder(b, "relay/peer-b"),
                "matching B forwarder"
            );
            assert!(gateway.has_forwarder(a));
            assert!(!gateway.has_forwarder(b));
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn event_subscriptions_require_a_name_even_with_direct_capability() {
            let owner = Owner::start("subscription-needs-a-name", sessions_grant()).await;
            let fanout = owner.config.event_sink.fanout();
            let baseline = fanout.subscriber_count();
            for name in [String::new(), "  ".into()] {
                let error = owner.refused_with(owner.subscribe(&name)).await;
                assert!(
                    error
                        .to_string()
                        .contains("requires a non-empty relay_dht_name"),
                    "{error}"
                );
            }
            assert_eq!(fanout.subscriber_count(), baseline);
            owner.acknowledged(owner.subscribe("relay/viewer")).await;
            owner
                .acknowledged(owner.unsubscribe(owner.relay_actor_id(), "relay/viewer"))
                .await;
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn subscription_with_a_relay_reference() {
            let owner = Owner::start("subscription-with-a-reference", sessions_grant()).await;
            let fanout = owner.config.event_sink.fanout();
            let baseline = fanout.subscriber_count();
            owner
                .acknowledged(owner.subscribe("relay/with-reference"))
                .await;
            assert_eq!(
                fanout.subscriber_count(),
                baseline + 1,
                "live delivery is installed"
            );
            assert!(
                owner
                    .attachment(owner.relay_actor_id(), "relay/with-reference")
                    .await
            );
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn subscription_with_a_name_only() {
            // What a build from before this change sent: a relay name, no reference.
            #[derive(serde::Serialize)]
            struct NameOnly<'a> {
                session_id: &'a str,
                relay_actor_id: u64,
                relay_dht_name: &'a str,
            }
            let owner = Owner::start("subscription-with-a-name-only", sessions_grant()).await;
            let fanout = owner.config.event_sink.fanout();
            let baseline = fanout.subscriber_count();
            let mut request = owner.subscribe("relay/name-only");
            let SwarmRequest::Ask { payload, .. } = &mut request else {
                unreachable!()
            };
            *payload = rmp_serde::to_vec_named(&NameOnly {
                session_id: &owner.id,
                relay_actor_id: owner.relay_actor_id(),
                relay_dht_name: "relay/name-only",
            })
            .unwrap();
            assert!(matches!(
                owner.send(request).await,
                Ok(SwarmResponse::Ask(Err(_)))
            ));
            assert_eq!(
                fanout.subscriber_count(),
                baseline,
                "no delivery is installed"
            );
            assert!(
                !owner
                    .attachment(owner.relay_actor_id(), "relay/name-only")
                    .await
            );
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn relay_reference_of_another_peer() {
            let owner = Owner::start("relay-of-another-peer", sessions_grant()).await;
            let fanout = owner.config.event_sink.fanout();
            let baseline = fanout.subscriber_count();
            // A different peer, with its own session grant, names this node's relay.
            let other = libp2p::identity::Keypair::generate_ed25519()
                .public()
                .to_peer_id();
            let key = PeerGrantKey {
                host: NodeId::from_peer_id(owner.peer),
                peer: NodeId::from_peer_id(other),
            };
            let store = owner.mesh.quota_store();
            let initial = store.grant(&key).await.unwrap();
            store
                .replace_grant(&key, initial.revision, sessions_grant())
                .await
                .unwrap();
            let response = owner
                .mesh
                .inbound_router()
                .handle_v1(other, owner.subscribe("relay/of-another-peer"))
                .await;
            let Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(bytes)))) = response else {
                panic!("expected a handler error: {response:?}");
            };
            assert!(matches!(
                rmp_serde::from_slice::<AgentError>(&bytes).unwrap(),
                AgentError::MeshAccessDenied
            ));
            assert_eq!(
                fanout.subscriber_count(),
                baseline,
                "no delivery is installed"
            );
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn only_observer_link_failures_are_isolated() {
            let owner = Owner::start("observer-link-failures", sessions_grant()).await;
            owner.acknowledged(owner.subscribe("relay/observer")).await;
            // The gateway is not linked with the session, and a forwarder is
            // linked with nothing: the relay's death ends neither.
            owner.relay.kill();
            owner.relay.wait_for_shutdown().await;
            tokio::time::sleep(Duration::from_millis(50)).await;
            owner
                .session
                .ask(querymt_agent_kernel::agent::messages::SetReasoningEffort {
                    effort: Some(querymt::chat::ReasoningEffort::High),
                })
                .await
                .expect("observer death must not stop the session");
            assert_eq!(
                owner
                    .session
                    .ask(querymt_agent_kernel::agent::messages::GetReasoningEffort)
                    .await
                    .unwrap(),
                Some(querymt::chat::ReasoningEffort::High)
            );
            // Unrelated linked actors retain Kameo's failure propagation behavior.
            let unrelated = EventRelayActor::spawn(EventRelayActor::new(
                owner.config.event_sink.clone(),
                owner.id.clone(),
                "unrelated".into(),
                None,
                None,
            ));
            unrelated.link(&owner.session).await;
            unrelated.kill();
            let stopped = tokio::time::timeout(
                Duration::from_secs(2),
                owner.session.wait_for_shutdown_result(),
            )
            .await
            .expect("unrelated actor failures still propagate")
            .unwrap();
            assert!(matches!(
                stopped,
                kameo::error::ActorStopReason::LinkDied { .. }
            ));
            owner.mesh.shutdown().await;
        }

        #[tokio::test]
        async fn test_subscribe_unsubscribe_events_no_panic() {
            let owner = Owner::start("subscribe-unsubscribe-no-panic", sessions_grant()).await;
            // Nothing was subscribed: the unsubscription is a no-op and the
            // relay is not reported as attached.
            owner
                .acknowledged(owner.unsubscribe(42, "event_relay::test::peer-X"))
                .await;
            assert!(!owner.attachment(42, "event_relay::test::peer-X").await);
            owner.shut_down().await;
        }

        #[tokio::test]
        async fn test_local_ref_subscribe_unsubscribe_events() {
            get_test_mesh().await;
            let (config, _td) = test_agent_config().await;
            let session_ref = spawn_test_session(config.clone(), "test-events-1").await;
            // A local session has no relay subscription: its events are on this
            // node's fanout already. The gateway of the owner serves peers.
            assert!(!session_ref.is_remote());
            assert!(session_ref.local().is_some());
        }

        #[tokio::test]
        #[expect(
            clippy::excessive_nesting,
            reason = "baseline debt; split, do not copy"
        )]
        async fn v1_subscription_survives_quota_edits_but_not_revocation() {
            use crate::EventRelayActor;
            use crate::event_relay::RelayLagged;
            use crate::remote_actor_impl::register_session_relay;
            use kameo::remote::messaging::SwarmResponse;
            use querymt_agent_kernel::agent::messages::{EventStreamChunk, GetEventStreamChunk};
            use querymt_agent_kernel::error::AgentError;
            use querymt_remote::NodeId;
            use querymt_remote::mesh_ingress::{MeshIngress, SharingRejection};
            use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

            let (config, dir) = test_agent_config().await;
            let owner_mesh = bootstrap_guarded_lan(&dir).await;
            let ingress = owner_mesh.inbound_router();
            let store = owner_mesh.quota_store();
            // Kameo exports fixture actors with the single process-local peer ID.
            let peer = *owner_mesh.peer_id();
            let key = PeerGrantKey {
                host: NodeId::from_peer_id(*owner_mesh.peer_id()),
                peer: NodeId::from_peer_id(peer),
            };
            let grant = PeerGrant::Custom {
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![],
            };
            let initial = store.grant(&key).await.unwrap();
            let allowed = store
                .replace_grant(&key, initial.revision, grant.clone())
                .await
                .unwrap();
            let (session, id) =
                spawn_test_actor_with_id(config.clone(), "revision-bound-relay").await;
            crate::test_helpers::fixtures::serve_session_with_events(
                &owner_mesh,
                &session,
                &config,
                &id,
                Some(config.event_sink.fanout().clone()),
            );
            let (viewer, _viewer_dir) = test_agent_config().await;
            let relay = EventRelayActor::spawn(
                EventRelayActor::new(
                    viewer.event_sink.clone(),
                    id.clone(),
                    "test relay".into(),
                    Some(peer.to_string()),
                    None,
                )
                .with_gap_source(endpoint_of(&id, session.clone(), &config)),
            );
            register_session_relay(ingress, &relay, peer, &id);
            let relay_ref = relay.into_remote_ref().await;
            let relay_actor_id = relay_ref.id().sequence_id();
            let relay_name = "revision-bound-relay";
            let subscribe = || {
                session_ask_for(
                    crate::test_helpers::fixtures::gateway_id(&session),
                    &id,
                    &Subscribe {
                        session_id: id.clone(),
                        relay_actor_id,
                        relay_ref: relay_ref.clone(),
                        relay_dht_name: relay_name.into(),
                    },
                )
            };
            let unsubscribe = |name: &str| {
                session_ask_for(
                    crate::test_helpers::fixtures::gateway_id(&session),
                    &id,
                    &Unsubscribe {
                        session_id: id.clone(),
                        relay_actor_id,
                        relay_dht_name: name.into(),
                    },
                )
            };
            let replay = || {
                session_ask_for(
                    crate::test_helpers::fixtures::gateway_id(&session),
                    &id,
                    &GetEventStreamChunk {
                        after_source_seq: None,
                        before_source_seq: None,
                        tail: false,
                        max_events: 10,
                        max_bytes:
                            querymt_agent_kernel::agent::messages::MAX_EVENT_STREAM_CHUNK_BYTES,
                    },
                )
            };
            let fanout = config.event_sink.fanout();
            // A local observer of the session, which the peer's revocation must not
            // stop. It is counted in the baseline, so retirement leaves it in place.
            let mut local = fanout.subscribe();
            let baseline = fanout.subscriber_count();
            let wait_for_retirement = || async {
                tokio::time::timeout(Duration::from_secs(3), async {
                    while fanout.subscriber_count() != baseline {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("forwarder did not release its subscription");
            };

            assert!(matches!(
                ingress.handle_v1(peer, subscribe()).await,
                Ok(SwarmResponse::Ask(Ok(_)))
            ));
            assert!(matches!(
                ingress.handle_v1(peer, unsubscribe("other-name")).await,
                Ok(SwarmResponse::Ask(Ok(_)))
            ));
            assert_eq!(fanout.subscriber_count(), baseline + 1);
            assert!(matches!(
                ingress.handle_v1(peer, unsubscribe(relay_name)).await,
                Ok(SwarmResponse::Ask(Ok(_)))
            ));
            wait_for_retirement().await;

            assert!(matches!(
                ingress.handle_v1(peer, subscribe()).await,
                Ok(SwarmResponse::Ask(Ok(_)))
            ));
            use querymt_remote::peer_access::quota::{
                QuotaEdit, QuotaLimit, QuotaScope, QuotaWindow,
            };
            let revision = store
                .edit_quota(
                    &key,
                    allowed.revision,
                    &QuotaScope {
                        provider_id: "mock".into(),
                        model_id: None,
                    },
                    QuotaEdit::Reconfigure(QuotaLimit::Finite {
                        tokens: 20,
                        window: QuotaWindow::Manual,
                    }),
                    time::OffsetDateTime::now_utc().unix_timestamp(),
                )
                .await
                .unwrap();
            // This fixture uses a process-local relay identity; measure the host's
            // held subscription rather than requiring the LAN transport to dial itself.
            assert!(
                tokio::time::timeout(Duration::from_millis(350), wait_for_retirement())
                    .await
                    .is_err()
            );
            assert_eq!(fanout.subscriber_count(), baseline + 1);
            let revoked = store
                .replace_grant(&key, revision, PeerGrant::None)
                .await
                .unwrap();
            assert!(matches!(
                ingress.handle_v1(peer, replay()).await,
                Err(SharingRejection::Denied)
            ));
            store
                .replace_grant(&key, revoked.revision, grant)
                .await
                .unwrap();
            wait_for_retirement().await;

            config
                .emit_event_persisted(&id, AgentEventKind::SessionCreated)
                .await
                .unwrap();
            let Ok(SwarmResponse::Ask(Ok(bytes))) = ingress.handle_v1(peer, replay()).await else {
                panic!("a fresh history request must use the current grant");
            };
            let page: EventStreamChunk = rmp_serde::from_slice(&bytes).unwrap();
            let [event] = page.events.as_slice() else {
                panic!("expected the durable event written after regrant");
            };
            assert_eq!(event.session_id, id);
            assert!(matches!(event.kind, AgentEventKind::SessionCreated));
            // The local observer outlived the peer's revocation and still receives.
            tokio::time::timeout(Duration::from_secs(3), async {
                loop {
                    let envelope = local.recv().await.expect("local observer stays subscribed");
                    if let querymt_agent_core::events::EventEnvelope::Durable(event) = &*envelope
                        && event.session_id == id
                        && matches!(event.kind, AgentEventKind::SessionCreated)
                    {
                        break;
                    }
                }
            })
            .await
            .expect("the local observer did not receive the event after the revocation");

            // A lag notice is an owner-to-viewer callback, not a session-grant RPC.
            // The relay still requires both the attached owner and the attached session.
            let lag = |session_id: &str| {
                node_ask::<EventRelayActor, _>(
                    relay.id(),
                    &RelayLagged {
                        session_id: session_id.into(),
                        skipped: 1,
                    },
                )
            };
            for (sender, session_id) in [(libp2p::PeerId::random(), id.as_str()), (peer, "other")] {
                let Ok(SwarmResponse::Ask(Err(RemoteSendError::HandlerError(error)))) =
                    ingress.handle_v1(sender, lag(session_id)).await
                else {
                    panic!("lag notice did not match the attachment");
                };
                assert!(matches!(
                    rmp_serde::from_slice::<AgentError>(&error).unwrap(),
                    AgentError::MeshAccessDenied
                ));
            }
            let mut events = viewer.event_sink.fanout().subscribe();
            assert!(matches!(
                ingress.handle_v1(peer, lag(&id)).await,
                Ok(SwarmResponse::Ask(Ok(_)))
            ));
            let recovered = tokio::time::timeout(Duration::from_secs(3), events.recv())
                .await
                .expect("lag notice should recover a durable tail without another live event")
                .unwrap();
            assert_eq!(recovered.session_id(), id);
            assert!(matches!(recovered.kind(), AgentEventKind::SessionCreated));
            assert_eq!(
                viewer
                    .event_sink
                    .journal()
                    .latest_source_seq(&id, &peer.to_string())
                    .await
                    .unwrap(),
                Some(event.seq)
            );
            owner_mesh.shutdown().await;
        }
    }

    #[tokio::test]
    async fn test_admission_readmits_valid_member_but_rejects_other_scopes_and_bad_signatures() {
        use querymt_remote::{InvitePermissions, MembershipToken, MeshScopeId};
        let mesh = get_test_mesh().await;
        let (config, _td) = test_agent_config().await;
        let registry = Arc::new(Mutex::new(SessionRegistry::new(config.clone())));
        let nm = RemoteNodeManager::spawn(RemoteNodeManager::new(
            config.clone(),
            registry.clone(),
            std::sync::Arc::new(querymt_agent_kernel::agent::SessionMaterializer::new(
                config.clone(),
            )),
            Some(mesh.clone()),
            None,
        ));
        let name = format!("admission-{}", Uuid::now_v7());
        let invite = mesh
            .create_invite(Some(name), None, Some(1), false)
            .unwrap();
        let subject = libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id()
            .to_string();
        let response = nm
            .ask(AdmissionRequest::Invite {
                invite_id: invite.grant.invite_id.clone(),
                mesh_name: invite.grant.mesh_name.clone(),
                peer_id: subject.clone(),
            })
            .await
            .unwrap();
        let AdmissionResponse::Admitted {
            membership_token, ..
        } = response
        else {
            panic!("expected admission");
        };
        let response = nm
            .ask(AdmissionRequest::Token {
                membership_token: membership_token.clone(),
                peer_id: subject.clone(),
            })
            .await
            .unwrap();
        assert!(matches!(response, AdmissionResponse::Readmitted { .. }));

        let foreign_scope = format!("foreign-{}", Uuid::now_v7());
        let foreign = MembershipToken::issue(
            foreign_scope.clone(),
            &subject,
            mesh.keypair(),
            "foreign".into(),
            InvitePermissions::default(),
            0,
        )
        .unwrap();
        let response = nm
            .ask(AdmissionRequest::Token {
                membership_token: foreign,
                peer_id: subject.clone(),
            })
            .await;
        assert!(
            matches!(
                response,
                Err(kameo::error::SendError::HandlerError(
                    crate::node_manager::AdmissionRejection::Denied(_)
                        | crate::node_manager::AdmissionRejection::NotAMember
                ))
            ),
            "{response:?}"
        );
        assert!(!mesh.active_scopes().contains(&MeshScopeId::Iroh {
            mesh_id: foreign_scope
        }));

        let mut invalid = membership_token;
        invalid.signature.clear();
        let response = nm
            .ask(AdmissionRequest::Token {
                membership_token: invalid,
                peer_id: subject,
            })
            .await;
        assert!(
            matches!(
                response,
                Err(kameo::error::SendError::HandlerError(
                    crate::node_manager::AdmissionRejection::Denied(_)
                ))
            ),
            "{response:?}"
        );
    }

    #[tokio::test]
    async fn test_create_session_no_cwd() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create session should succeed");

        assert!(
            !resp.session_id.is_empty(),
            "session_id should not be empty"
        );
        assert!(resp.created_at >= 0, "created_at should be populated");
        assert!(matches!(resp.handoff, SessionHandoff::DirectRemote { .. }));
    }

    #[tokio::test]
    async fn test_create_session_no_mesh_never_claims_lookup_fallback() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_no_mesh().await;

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create session without mesh should succeed");

        assert!(
            matches!(
                resp.handoff,
                SessionHandoff::DirectRemote { .. } | SessionHandoff::NoAttachPath
            ),
            "no-mesh environments must not advertise lookup-only handoff"
        );

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;
        assert!(sessions.iter().any(|s| s.session_id == resp.session_id));
    }

    #[tokio::test]
    async fn test_create_session_valid_cwd() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;
        let cwd_dir = TempDir::new().unwrap();

        let resp = nm_ref
            .ask(CreateRemoteSession {
                cwd: Some(cwd_dir.path().to_string_lossy().to_string()),
            })
            .await
            .expect("create session with valid cwd should succeed");

        assert!(!resp.session_id.is_empty());
    }

    #[tokio::test]
    async fn test_create_session_nonexistent_cwd() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let resp = nm_ref
            .ask(CreateRemoteSession {
                cwd: Some("/this/path/does/not/exist/anywhere".to_string()),
            })
            .await
            .expect("create session with nonexistent cwd should succeed (workspace index skipped)");

        assert!(!resp.session_id.is_empty());
    }

    #[tokio::test]
    async fn test_create_session_relative_cwd_rejected() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let result = nm_ref
            .ask(CreateRemoteSession {
                cwd: Some("relative/path".to_string()),
            })
            .await;

        match result {
            Err(SendError::HandlerError(err)) => {
                assert!(
                    err.to_string().contains("absolute"),
                    "error should mention absolute path: {:?}",
                    err
                );
            }
            Ok(_) => panic!("relative cwd should be rejected, but got Ok"),
            Err(e) => panic!("unexpected error variant: {:?}", e),
        }
    }

    #[tokio::test]
    async fn test_list_sessions_empty() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list should succeed")
            .sessions;

        assert!(sessions.is_empty());
    }

    #[tokio::test]
    async fn test_list_sessions_after_create() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create");

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, resp.session_id);
        assert!(!sessions[0].peer_label.is_empty());
    }

    #[tokio::test]
    async fn test_remote_schedule_create_rejects_missing_peer_origin() {
        let (nm_ref, config, _td) = spawn_test_node_manager_with_mesh().await;

        let session = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create session");

        let result = nm_ref
            .ask(CreateRemoteSchedule {
                session_id: session.session_id.clone(),
                prompt: "run every minute".to_string(),
                trigger:
                    querymt_agent_kernel::session::domain_schedule::ScheduleTrigger::Interval {
                        seconds: 60,
                    },
                max_steps: Some(5),
                max_cost_usd: Some(1.5),
                max_runs: Some(3),
            })
            .await;

        match result {
            Err(SendError::HandlerError(err)) => {
                let message = err.to_string();
                assert!(
                    message.contains("requires an authenticated peer origin"),
                    "missing origin should be reported at creation: {message}"
                );
            }
            Ok(_) => panic!("expected missing peer origin to reject schedule creation"),
            Err(e) => panic!("unexpected error variant: {e:?}"),
        }
        // This node manager has no scheduler extension, so its list is always
        // empty; read the store to show that nothing was kept.
        assert!(
            nm_ref
                .ask(ListRemoteSchedules {
                    session_id: Some(session.session_id.clone()),
                })
                .await
                .unwrap()
                .schedules
                .is_empty()
        );
        let repository = config
            .storage
            .schedule_repository()
            .expect("the test storage has a schedule repository");
        assert!(
            repository
                .list_schedules(&session.session_id)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// A node dispatches only routed messages, and each route must require the
    /// access pinned here. Widening a route's access, or routing a new message,
    /// has to update this table on purpose.
    #[tokio::test]
    async fn guarded_routes_match_the_pinned_access_table() {
        use kameo::remote::RemoteActor;
        use querymt_remote::mesh_ingress::InboundAccess::{Filesystem, Full, Identity, Sessions};
        use std::collections::BTreeMap;

        let expected_node_manager = BTreeMap::from([
            ("querymt::AdmissionRequest", Identity),
            ("querymt::GetNodeInfo", Identity),
            ("querymt::CreateRemoteSchedule", Sessions),
            ("querymt::ListRemoteSchedules", Sessions),
            ("querymt::PauseRemoteSchedule", Sessions),
            ("querymt::ResumeRemoteSchedule", Sessions),
            ("querymt::TriggerRemoteSchedule", Sessions),
            ("querymt::DeleteRemoteSchedule", Sessions),
            ("querymt::ResumeRemoteSession", Sessions),
            ("querymt::CreateRemoteSession", Sessions),
            ("querymt::CreateRemoteSessionWithProfile", Sessions),
            ("querymt::ForkRemoteSession", Sessions),
            ("querymt::SetRemoteSessionLifecycle", Sessions),
            ("querymt::StopRemoteSessionRuntime", Sessions),
            ("querymt::GetRemoteSessionProfile", Sessions),
            ("querymt::ListRemoteSessions", Sessions),
            ("querymt::ListRemoteSessionsWithLifecycle", Sessions),
            ("querymt::GetRemoteSessionLifecycle", Sessions),
            ("querymt::GetSessionGlance", Sessions),
            ("querymt::ListRemoteProfiles", Sessions),
            ("querymt::GetRemoteDelegateModels", Sessions),
            ("querymt::CreateRemoteDelegationSession", Full),
            ("querymt::SetRemoteDelegateModel", Full),
        ]);
        let expected_session = BTreeMap::from([
            ("querymt::session::GetHistory", Sessions),
            ("querymt::session::GetUserPrompts", Sessions),
            ("querymt::session::GetToolImage", Sessions),
            ("querymt::session::GetEventStreamChunk", Sessions),
            ("querymt::session::SessionDeliveryBarrier", Sessions),
            ("querymt::session::GetSessionControl", Sessions),
            ("querymt::session::GetMode", Sessions),
            ("querymt::session::GetSessionLimits", Sessions),
            // Provider parameters are stripped below a full grant.
            ("querymt::session::GetLlmConfig", Sessions),
            ("querymt::session::GetReasoningEffort", Sessions),
            ("querymt::session::SetMode", Full),
            ("querymt::session::SetReasoningEffort", Full),
            // Below full access, only a model on the caller's own node.
            ("querymt::session::SetSessionModel", Sessions),
            ("querymt::session::SetLlmConfig", Full),
            ("querymt::session::SetPlanningContext", Full),
            ("querymt::session::Undo", Full),
            ("querymt::session::Redo", Full),
            ("querymt::session::GetFileIndex", Filesystem),
            ("querymt::session::ReadRemoteFile", Filesystem),
            ("querymt::session::Subscribe", Sessions),
            ("querymt::session::Unsubscribe", Sessions),
            ("querymt::session::VerifyAttachment", Sessions),
            // Turns carry the peer into the actor, which checks it per turn.
            ("querymt::session::Prompt", Sessions),
            ("querymt::session::SubmitInput", Sessions),
            ("querymt::session::DiscardQueuedInput", Sessions),
            ("querymt::session::GetRuntimeStatus", Sessions),
            ("querymt::session::Cancel", Sessions),
            ("querymt::session::ListPendingInteractions", Sessions),
            ("querymt::session::ClaimInteractionDelivery", Sessions),
            ("querymt::session::ResolveInteraction", Sessions),
        ]);

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let router = mesh.inbound_router();
        let (manager, _, _manager_dir) = spawn_test_node_manager_no_mesh().await;
        RemoteNodeManager::register_guarded_discovery(router, mesh.quota_store().clone(), &manager);
        let (session, id) = spawn_test_actor_with_id(config.clone(), "route-coverage").await;
        crate::test_helpers::fixtures::serve_session(&mesh, &session, &config, &id);

        for (actor, actor_id, expected) in [
            (
                <RemoteNodeManager as RemoteActor>::REMOTE_ID,
                manager.id(),
                &expected_node_manager,
            ),
            (
                <crate::session_gateway::SessionGateway as RemoteActor>::REMOTE_ID,
                crate::test_helpers::fixtures::gateway_id(&session),
                &expected_session,
            ),
        ] {
            let routed: BTreeMap<_, _> = router.registered_messages(actor_id).into_iter().collect();
            assert_eq!(
                &routed, expected,
                "{actor} guarded routes differ from the pinned access table"
            );
        }
    }

    /// Task 2.6: what a peer can ask of this node does not include the management of
    /// recipes. Every message reachable from another node, on the provider host, the provider
    /// catalog, the node manager and a session, is listed, and none of them adds, removes,
    /// downloads, trusts or cancels a recipe.
    #[tokio::test]
    async fn no_mesh_route_manages_recipes() {
        let (config, dir) = test_agent_config().await;
        let runtime = bootstrap_guarded_runtime(&dir).await;
        let mesh = runtime.as_mesh_handle().clone();
        let router = mesh.inbound_router();
        let (manager, _, _manager_dir) = spawn_test_node_manager_no_mesh().await;
        RemoteNodeManager::register_guarded_discovery(router, mesh.quota_store().clone(), &manager);
        let (session, id) = spawn_test_actor_with_id(config.clone(), "no-recipe-routes").await;
        crate::test_helpers::fixtures::serve_session(&mesh, &session, &config, &id);
        let share = querymt_remote::ProviderShare::new(
            crate::provider_host_backend::provider_backend_from_config(config.clone()),
            Arc::new(querymt_remote::StaticCatalogBackend::provider_models(
                "node",
                None,
                "p",
                ["m".to_string()],
            )),
        );
        share.register_on_mesh(&runtime).await;

        let mut routed = Vec::new();
        for actor in [
            manager.id(),
            crate::test_helpers::fixtures::gateway_id(&session),
            share.provider_host().id(),
            share.provider_catalog().id(),
        ] {
            routed.extend(
                router
                    .registered_messages(actor)
                    .into_iter()
                    .map(|(m, _)| m),
            );
        }
        assert!(routed.len() > 20, "the routes were listed: {routed:?}");
        let management = ["recipe", "download", "trust", "cancelDownload"];
        let offending: Vec<_> = routed
            .iter()
            .filter(|message| {
                let lowered = message.to_lowercase();
                management
                    .iter()
                    .any(|word| lowered.contains(&word.to_lowercase()))
            })
            .collect();
        assert!(offending.is_empty(), "{offending:?}");
        // The provider host serves chat and its contract, not the recipes' management.
        let host: Vec<_> = router
            .registered_messages(share.provider_host().id())
            .into_iter()
            .map(|(m, _)| m)
            .collect();
        assert!(host.iter().any(|m| m.contains("MeteredChat")), "{host:?}");
    }

    async fn bootstrap_guarded_lan(dir: &TempDir) -> querymt_remote::MeshHandle {
        bootstrap_guarded_runtime(dir)
            .await
            .as_mesh_handle()
            .clone()
    }

    async fn bootstrap_guarded_runtime(dir: &TempDir) -> querymt_remote::MeshRuntimeHandle {
        use querymt_remote::{LanDiscovery, LanMeshConfig, MeshRuntimeConfig};

        let store = Arc::new(querymt_remote::MeshAccessStore::new(
            querymt_remote::MeshStateStore::shared(
                &dir.path().join("guarded-host.key.mesh_state.json"),
            )
            .unwrap(),
        ));
        let config = MeshRuntimeConfig {
            enabled: true,
            lan: Some(LanMeshConfig {
                listen: Some("/ip4/127.0.0.1/tcp/0".into()),
                discovery: LanDiscovery::None,
                directory: Default::default(),
            }),
            iroh_enabled: false,
            iroh_gso: true,
            iroh_dns: None,
            iroh_scopes: Vec::new(),
            identity_file: Some(dir.path().join("guarded-host.key")),
            request_timeout: Duration::from_secs(3),
            stream_reconnect_grace: Duration::from_secs(3),
            node_name: None,
            peers: Vec::new(),
            auto_fallback: false,
            access: Default::default(),
        };
        crate::mesh::bootstrap_mesh_runtime(&config, store)
            .await
            .unwrap()
    }

    fn successful_ask<R: serde::de::DeserializeOwned>(
        reply: Result<
            kameo::remote::messaging::SwarmResponse,
            querymt_remote::mesh_ingress::SharingRejection,
        >,
    ) -> R {
        let Ok(kameo::remote::messaging::SwarmResponse::Ask(Ok(bytes))) = reply else {
            panic!("expected successful guarded ask, got {reply:?}");
        };
        rmp_serde::from_slice(&bytes).unwrap()
    }

    #[tokio::test]
    async fn guarded_full_peer_can_recover_and_resolve_its_own_remote_approval() {
        use querymt_agent_core::protocol::{
            PermissionOption, PermissionOptionKind, RequestPermissionRequest, ToolCallUpdate,
            ToolCallUpdateFields,
        };
        use querymt_agent_kernel::agent::messages::{
            ClaimInteractionDelivery, InputDelivery, ListPendingInteractions, ResolveInteraction,
            SubmitInput, SubmitInputResult, SubmitSessionInput,
        };
        use querymt_agent_kernel::elicitation::{
            ClaimedElicitationDelivery, ElicitationResolution, ElicitationResponse,
            PendingElicitationSnapshot,
        };
        use querymt_remote::mesh_ingress::{MeshIngress, SharingRejection};
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let router = mesh.inbound_router();
        let store = mesh.quota_store();
        let peer = libp2p::PeerId::random();
        let key = PeerGrantKey {
            host: querymt_remote::NodeId::from_peer_id(*mesh.peer_id()),
            peer: querymt_remote::NodeId::from_peer_id(peer),
        };
        let grant = store
            .replace_grant(
                &key,
                store.grant(&key).await.unwrap().revision,
                PeerGrant::Full,
            )
            .await
            .unwrap();
        let id = config
            .provider
            .history_store()
            .create_session(None, None, None, None)
            .await
            .unwrap()
            .public_id;
        let runtime = SessionRuntime::new(
            None,
            HashMap::new(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        );
        let _permit = runtime
            .execution_permit
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let session = SessionActor::spawn(SessionActor::new(config.clone(), id.clone(), runtime));
        session.wait_for_startup().await;
        crate::test_helpers::fixtures::serve_session(&mesh, &session, &config, &id);
        let input = SubmitSessionInput::new(SubmitInput {
            session_id: id.clone(),
            client_input_id: None,
            expected_run_id: None,
            delivery: InputDelivery::Queue,
            prompt: vec!["remote approval fixture".into()],
        });
        let SubmitInputResult::Started { run_id, .. } = successful_ask(
            router
                .handle_v1(
                    peer,
                    session_ask_for(
                        crate::test_helpers::fixtures::gateway_id(&session),
                        &id,
                        &input,
                    ),
                )
                .await,
        ) else {
            panic!("expected the peer to start a run");
        };

        let (tx, mut rx) = tokio::sync::oneshot::channel();
        let interaction_id = "approval-fixture".to_string();
        let permission = RequestPermissionRequest::new(
            id.clone(),
            ToolCallUpdate::new("tool-fixture", ToolCallUpdateFields::new()),
            vec![PermissionOption::new(
                "allow_once",
                "Allow once",
                PermissionOptionKind::AllowOnce,
            )],
        );
        querymt_agent_kernel::elicitation::register_pending_permission(
            &config.pending_elicitations,
            interaction_id.clone(),
            id.clone(),
            permission,
            Some(run_id),
            Some("tool-fixture".into()),
            tx,
        )
        .await;
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));

        let list = session_ask_for(
            crate::test_helpers::fixtures::gateway_id(&session),
            &id,
            &ListPendingInteractions {
                assign_authority: Some("recovery-verifier".into()),
            },
        );
        let pending: Vec<PendingElicitationSnapshot> =
            successful_ask(router.handle_v1(peer, list).await);
        assert_eq!(pending.len(), 1);
        assert_eq!(
            pending[0].owner_authority.as_deref(),
            Some("recovery-verifier")
        );
        let claim = session_ask_for(
            crate::test_helpers::fixtures::gateway_id(&session),
            &id,
            &ClaimInteractionDelivery {
                interaction_id: None,
                connection_id: "connection".into(),
                authority: Some("recovery-verifier".into()),
            },
        );
        let deliveries: Vec<ClaimedElicitationDelivery> =
            successful_ask(router.handle_v1(peer, claim).await);
        assert_eq!(deliveries.len(), 1);
        assert_eq!(deliveries[0].elicitation_id, interaction_id);
        let resolve = || {
            session_ask_for(
                crate::test_helpers::fixtures::gateway_id(&session),
                &id,
                &ResolveInteraction {
                    interaction_id: interaction_id.clone(),
                    connection_id: "connection".into(),
                    delivery_generation: Some(deliveries[0].delivery_generation),
                    response: ElicitationResponse::permission_selected("allow_once"),
                },
            )
        };
        assert!(matches!(
            router.handle_v1(libp2p::PeerId::random(), resolve()).await,
            Err(SharingRejection::Denied)
        ));
        assert!(matches!(
            rx.try_recv(),
            Err(tokio::sync::oneshot::error::TryRecvError::Empty)
        ));
        let resolution: ElicitationResolution =
            successful_ask(router.handle_v1(peer, resolve()).await);
        assert_eq!(resolution, ElicitationResolution::Resolved);
        assert_eq!(
            rx.try_recv().unwrap().selected_permission_option(),
            Some("allow_once")
        );

        store
            .replace_grant(&key, grant.revision, PeerGrant::None)
            .await
            .unwrap();
        assert!(matches!(
            router.handle_v1(peer, resolve()).await,
            Err(SharingRejection::Denied)
        ));
    }

    #[tokio::test]
    async fn guarded_full_peer_can_create_delegation_and_change_mode() {
        use crate::{CreateRemoteDelegationSession, CreateRemoteSessionResponse};
        use querymt_agent_kernel::agent::core::AgentMode;
        use querymt_agent_kernel::agent::messages::SetMode;
        use querymt_agent_kernel::agent::session_control::SessionControlTransition;
        use querymt_agent_kernel::session::domain::ForkOrigin;
        use querymt_remote::mesh_ingress::{MeshIngress, SharingRejection};
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let handle = crate::extension::handle_with_mesh(config.clone());
        handle.set_mesh(mesh.clone());
        let refs = crate::remote_setup::spawn_and_register_local_mesh_actors(&handle, &mesh).await;
        let router = mesh.inbound_router();
        let store = mesh.quota_store();
        let peer = libp2p::PeerId::random();
        let key = PeerGrantKey {
            host: querymt_remote::NodeId::from_peer_id(*mesh.peer_id()),
            peer: querymt_remote::NodeId::from_peer_id(peer),
        };
        let custom = PeerGrant::Custom {
            sessions: true,
            filesystem: false,
            shell: false,
            providers: vec![],
        };
        let grant = store
            .replace_grant(
                &key,
                store.grant(&key).await.unwrap().revision,
                custom.clone(),
            )
            .await
            .unwrap();
        let create = || {
            node_ask::<RemoteNodeManager, _>(
                refs.node_manager.id(),
                &CreateRemoteDelegationSession { cwd: None },
            )
        };
        assert!(matches!(
            router.handle_v1(peer, create()).await,
            Err(SharingRejection::Denied)
        ));
        let full = store
            .replace_grant(&key, grant.revision, PeerGrant::Full)
            .await
            .unwrap();
        let created: CreateRemoteSessionResponse =
            successful_ask(router.handle_v1(peer, create()).await);
        assert_eq!(
            config
                .provider
                .get_session(&created.session_id)
                .await
                .unwrap()
                .unwrap()
                .fork_origin,
            Some(ForkOrigin::Delegation),
        );
        let session = handle
            .registry
            .lock()
            .await
            .get(&created.session_id)
            .unwrap()
            .clone();
        assert!(session.local().is_some(), "expected a local owner actor");
        // The registry exported the session: its gateway is what a peer addresses.
        let gateway = handle
            .registry
            .lock()
            .await
            .get(&created.session_id)
            .and_then(|session| session.local())
            .and_then(|local| local.ext::<crate::session_gateway::GatewaySlot>())
            .and_then(|slot| slot.get())
            .expect("the exported session has a gateway");
        let set_mode = |mode| session_ask_for(gateway.id(), &created.session_id, &SetMode { mode });
        let transition: SessionControlTransition =
            successful_ask(router.handle_v1(peer, set_mode(AgentMode::Plan)).await);
        assert_eq!(transition.current.active_mode, AgentMode::Plan);
        store
            .replace_grant(&key, full.revision, custom)
            .await
            .unwrap();
        assert!(matches!(
            router.handle_v1(peer, set_mode(AgentMode::Build)).await,
            Err(SharingRejection::Denied)
        ));
    }

    #[tokio::test]
    async fn held_scheduled_turn_survives_quota_edit_but_not_revocation() {
        use querymt_agent_kernel::agent::messages::{GetRuntimeStatus, ScheduledPrompt};
        use querymt_agent_kernel::error::AgentError;
        use querymt_agent_kernel::session::domain_schedule::ScheduleOrigin;
        use querymt_remote::NodeId;
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let store = mesh.quota_store();
        let key = PeerGrantKey {
            host: NodeId::from_peer_id(*mesh.peer_id()),
            peer: NodeId::from_peer_id(libp2p::PeerId::random()),
        };
        let custom = PeerGrant::Custom {
            sessions: true,
            filesystem: false,
            shell: false,
            providers: vec![querymt_remote::peer_access::ProviderGrant {
                provider_id: "mock".into(),
                models: querymt_remote::peer_access::ModelSelection::All,
            }],
        };
        let initial = store.grant(&key).await.unwrap();
        let granted = store
            .replace_grant(&key, initial.revision, custom.clone())
            .await
            .unwrap();
        let history = config.provider.history_store();
        let sid = config
            .provider
            .create_session(None, None, &Default::default())
            .await
            .unwrap()
            .session()
            .public_id
            .clone();
        let runtime = SessionRuntime::new(
            None,
            HashMap::new(),
            querymt_agent_kernel::agent::core::McpToolState::empty(),
        );
        let permit = runtime
            .execution_permit
            .clone()
            .acquire_owned()
            .await
            .unwrap();
        let actor = SessionActor::spawn(
            SessionActor::new(config.clone(), sid.clone(), runtime).with_mesh(Some(mesh.clone())),
        );
        let origin = |host, peer| ScheduleOrigin::Peer { host, peer };
        let message = |origin| ScheduledPrompt {
            schedule_public_id: "fixture-schedule".into(),
            turn_id: querymt_agent_core::model::TurnId::new(),
            task_public_id: "fixture-task".into(),
            prompt_text: "inert scheduled prompt".into(),
            execution_limits: None,
            origin,
        };
        let denied = |reply| {
            assert!(matches!(
                reply,
                Err(SendError::HandlerError(AgentError::MeshAccessDenied))
            ))
        };
        for rejected in [
            origin(libp2p::PeerId::random().to_string(), key.peer.to_string()),
            origin(key.host.to_string(), "invalid peer ID".into()),
        ] {
            denied(actor.ask(message(rejected)).await);
        }
        assert!(
            actor
                .ask(GetRuntimeStatus)
                .await
                .unwrap()
                .active_run_id
                .is_none()
        );
        let saved = origin(key.host.to_string(), key.peer.to_string());
        let start = actor.clone();
        let running = tokio::spawn(async move { start.ask(message(saved)).await });
        tokio::time::timeout(Duration::from_secs(3), async {
            while actor
                .ask(GetRuntimeStatus)
                .await
                .unwrap()
                .active_run_id
                .is_none()
            {
                tokio::task::yield_now().await;
            }
        })
        .await
        .expect("current schedule must begin under its peer authority");
        use querymt_remote::peer_access::quota::{QuotaEdit, QuotaLimit, QuotaScope, QuotaWindow};
        let revision = store
            .edit_quota(
                &key,
                granted.revision,
                &QuotaScope {
                    provider_id: "mock".into(),
                    model_id: None,
                },
                QuotaEdit::Reconfigure(QuotaLimit::Finite {
                    tokens: 20,
                    window: QuotaWindow::Manual,
                }),
                time::OffsetDateTime::now_utc().unix_timestamp(),
            )
            .await
            .unwrap();
        let mut running = running;
        assert!(
            tokio::time::timeout(Duration::from_millis(350), &mut running)
                .await
                .is_err()
        );
        let revoked = store
            .replace_grant(&key, revision, PeerGrant::None)
            .await
            .unwrap();
        let regranted = store
            .replace_grant(&key, revoked.revision, custom)
            .await
            .unwrap();
        assert_ne!(regranted.revision, granted.revision);
        // Even immediate regrant does not resurrect this admitted turn.
        denied(
            tokio::time::timeout(Duration::from_secs(3), running)
                .await
                .expect("revoked scheduled run must stop while waiting")
                .unwrap(),
        );
        store
            .replace_grant(&key, regranted.revision, PeerGrant::None)
            .await
            .unwrap();
        denied(
            actor
                .ask(message(origin(key.host.to_string(), key.peer.to_string())))
                .await,
        );
        assert!(history.get_history(&sid).await.unwrap().is_empty());
        drop(permit);
        mesh.shutdown().await;
    }

    /// A peer that prompts a hosted session bound to a model on its own node
    /// spends nothing on the host: the turn is routed back to that node, which
    /// authorizes and meters it, whatever the host grants for its own models.
    #[tokio::test]
    async fn peer_turn_runs_its_own_model_on_its_node_and_refuses_third_nodes() {
        use querymt_agent_kernel::agent::session_actor::TurnAuthority;
        use querymt_agent_kernel::error::AgentError;
        use querymt_agent_kernel::session::domain_schedule::ScheduleOrigin;
        use querymt_remote::NodeId;
        use querymt_remote::peer_access::{ModelSelection, PeerGrant, PeerGrantKey, ProviderGrant};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        config.provider.set_mesh(Some(mesh.clone()));
        let store = mesh.quota_store();
        let key = PeerGrantKey {
            host: NodeId::from_peer_id(*mesh.peer_id()),
            peer: NodeId::from_peer_id(libp2p::PeerId::random()),
        };
        let host = key.host.to_string();
        let caller = key.peer.to_string();
        let third = libp2p::PeerId::random().to_string();
        let (_, sid) = spawn_test_session_with_id(config.clone(), "peer-own-model").await;
        let history = config.provider.history_store();

        let peer_turn = |grant: PeerGrant| {
            let store = store.clone();
            let key = key.clone();
            let mesh = mesh.clone();
            async move {
                let current = store.grant(&key).await.unwrap();
                store
                    .replace_grant(&key, current.revision, grant)
                    .await
                    .unwrap();
                let TurnAuthority::External(peer) = crate::peer_turn::stored_authority(
                    ScheduleOrigin::Peer {
                        host: key.host.to_string(),
                        peer: key.peer.to_string(),
                    },
                    Some(&mesh),
                )
                .await
                .unwrap() else {
                    panic!("expected a peer turn");
                };
                peer
            }
        };
        let prepare =
            |node: Option<String>,
             peer: Arc<dyn querymt_agent_kernel::extension::TurnPrincipal>| {
                let history = history.clone();
                let config = config.clone();
                let sid = sid.clone();
                async move {
                    history
                        .set_session_provider_node_id(&sid, node.as_deref())
                        .await
                        .unwrap();
                    let session = config.provider.with_session(&sid).await.unwrap();
                    let binding = querymt_agent_kernel::extension::TurnPrincipal::host_binding(
                        &*peer, &session,
                    )
                    .map(|(provider, model)| (provider.to_string(), model.to_string()));
                    peer.check(binding.as_ref().map(|(p, m)| (p.as_str(), m.as_str())))
                        .await?;
                    peer.admit_session(session, None)
                }
            };

        // A Custom grant that shares no provider still lets the peer run
        // its own model: only the session grant is needed on this host.
        let custom = peer_turn(PeerGrant::Custom {
            sessions: true,
            filesystem: false,
            shell: false,
            providers: vec![],
        })
        .await;
        let own = prepare(Some(caller.clone()), custom.clone())
            .await
            .expect("the peer's own model needs no model grant on the host");
        assert!(
            own.uses_explicit_mesh_provider(),
            "the turn must stream from the peer's node"
        );
        // Not built from the host's mock provider: the unreachable peer
        // node fails the remote contract negotiation instead.
        let Err(error) = own.provider().await else {
            panic!("the peer's model must not be built from this node's providers");
        };
        let error = error.to_string();
        assert!(
            !error.contains("profile-locked") && !error.contains("mesh access"),
            "the turn must be routed to the peer node, got: {error}"
        );

        // The host's own models still need the grant to include them.
        for node in [None, Some(host.clone())] {
            assert!(matches!(
                prepare(node, custom.clone()).await,
                Err(AgentError::MeshAccessDenied)
            ));
        }
        // Below Full access, a third node's model needs the peer's model pass.
        assert!(matches!(
            prepare(Some(third.clone()), custom).await,
            Err(AgentError::MeshAccessDenied)
        ));

        let shared = peer_turn(PeerGrant::Custom {
            sessions: true,
            filesystem: false,
            shell: false,
            providers: vec![ProviderGrant {
                provider_id: "mock".into(),
                models: ModelSelection::All,
            }],
        })
        .await;
        let hosted = prepare(Some(host.clone()), shared)
            .await
            .expect("a granted host model is allowed");
        assert!(!hosted.uses_explicit_mesh_provider());
        hosted
            .provider()
            .await
            .expect("a host model is built from this node's providers");

        let full = peer_turn(PeerGrant::Full).await;
        prepare(Some(caller), full.clone())
            .await
            .expect("full access may run the peer's own model");
        // Full access may use the host's own access on a third node.
        let third_turn = prepare(Some(third), full)
            .await
            .expect("full access may use the host's own access on a third node");
        assert!(third_turn.uses_explicit_mesh_provider());
        mesh.shutdown().await;
    }

    /// A hosted session bound to a third node's model: the prompting peer lends
    /// its own access with a model pass, Full access may use the host's, and
    /// nothing else leaves the host.
    struct ThirdNode {
        mesh: querymt_remote::MeshHandle,
        config: Arc<KernelContext>,
        sid: String,
        key: querymt_remote::peer_access::PeerGrantKey,
        issuer: libp2p::identity::Keypair,
        node: String,
        _dir: TempDir,
    }

    impl ThirdNode {
        async fn new(name: &str) -> Self {
            use querymt_remote::NodeId;
            use querymt_remote::peer_access::PeerGrantKey;

            let (config, dir) = test_agent_config().await;
            let mesh = bootstrap_guarded_lan(&dir).await;
            config.provider.set_mesh(Some(mesh.clone()));
            let issuer = libp2p::identity::Keypair::generate_ed25519();
            let (_, sid) = spawn_test_session_with_id(config.clone(), name).await;
            let node = libp2p::PeerId::random().to_string();
            config
                .provider
                .history_store()
                .set_session_provider_node_id(&sid, Some(&node))
                .await
                .unwrap();
            Self {
                key: PeerGrantKey {
                    host: NodeId::from_peer_id(*mesh.peer_id()),
                    peer: NodeId::from_peer_id(issuer.public().to_peer_id()),
                },
                mesh,
                config,
                sid,
                issuer,
                node,
                _dir: dir,
            }
        }

        fn sessions_only() -> querymt_remote::peer_access::PeerGrant {
            querymt_remote::peer_access::PeerGrant::Custom {
                sessions: true,
                filesystem: false,
                shell: false,
                providers: vec![],
            }
        }

        async fn grant(&self, grant: querymt_remote::peer_access::PeerGrant) {
            let store = self.mesh.quota_store();
            let current = store.grant(&self.key).await.unwrap();
            store
                .replace_grant(&self.key, current.revision, grant)
                .await
                .unwrap();
        }

        /// The pass the prompter signs for this session, with `edit` applied to
        /// what it names before signing.
        async fn pass(
            &self,
            edit: impl FnOnce(&mut [String; 5]),
            issued_at: Option<u64>,
        ) -> querymt_remote::ModelPass {
            let session = self.config.provider.with_session(&self.sid).await.unwrap();
            let llm = session.llm_config().unwrap();
            let mut names = [
                self.key.host.to_string(),
                self.node.clone(),
                llm.provider.clone(),
                llm.model.clone(),
                self.sid.clone(),
            ];
            edit(&mut names);
            let claim = querymt_remote::ModelPassClaim {
                audience: &names[0],
                model_node: &names[1],
                provider: &names[2],
                model: &names[3],
                session_id: &names[4],
            };
            match issued_at {
                Some(at) => querymt_remote::ModelPass::issue(&self.issuer, claim, at, 3600),
                None => querymt_remote::ModelPass::issue_now(&self.issuer, claim),
            }
            .unwrap()
        }

        /// What the host does when this turn starts.
        async fn start(
            &self,
            pass: Option<querymt_remote::ModelPass>,
        ) -> Result<
            querymt_agent_kernel::session::provider::SessionHandle,
            querymt_agent_kernel::error::AgentError,
        > {
            use crate::peer_turn::PeerTurn;

            let store = self.mesh.quota_store();
            let peer = PeerTurn::test_peer_with_pass(
                self.key.clone(),
                store.grant(&self.key).await.unwrap().grant,
                store.clone(),
                pass,
            );
            let session = self.config.provider.with_session(&self.sid).await.unwrap();
            let binding =
                querymt_agent_kernel::extension::TurnPrincipal::host_binding(&*peer, &session)
                    .map(|(provider, model)| (provider.to_string(), model.to_string()));
            peer.grant_for(binding.as_ref().map(|(p, m)| (p.as_str(), m.as_str())))
                .await?;
            querymt_agent_kernel::extension::TurnPrincipal::admit_session(peer, session, None)
        }
    }

    #[tokio::test]
    async fn a_prompter_lends_its_model_access_to_a_hosted_session() {
        let fixture = ThirdNode::new("third-node-pass").await;
        // The host gives this peer sessions and no model at all.
        fixture.grant(ThirdNode::sessions_only()).await;
        let pass = fixture.pass(|_| {}, None).await;
        let turn = fixture
            .start(Some(pass))
            .await
            .expect("a pass lends the peer's own access on the model node");
        assert!(
            turn.uses_explicit_mesh_provider(),
            "the turn must be dispatched to the model node, not to this host's providers"
        );
        // The pass reaches the model node: the unreachable fixture node fails
        // the contract handshake instead of this host's mock provider answering.
        let Err(error) = turn.provider().await else {
            panic!("the model must not be built from this node's providers");
        };
        let error = error.to_string();
        assert!(
            !error.contains("profile-locked") && !error.contains("mesh access"),
            "the turn must be routed to the model node, got: {error}"
        );
        fixture.mesh.shutdown().await;
    }

    #[tokio::test]
    async fn the_host_forwards_only_the_prompters_pass() {
        use querymt_agent_kernel::error::AgentError;

        let fixture = ThirdNode::new("third-node-other-pass").await;
        fixture.grant(ThirdNode::sessions_only()).await;
        let other = libp2p::PeerId::random().to_string();
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_secs();

        let mut refused = vec![
            (
                "another host",
                fixture.pass(|n| n[0] = other.clone(), None).await,
            ),
            (
                "another model node",
                fixture.pass(|n| n[1] = other.clone(), None).await,
            ),
            (
                "another provider",
                fixture.pass(|n| n[2] = "other".into(), None).await,
            ),
            (
                "another model",
                fixture.pass(|n| n[3] = "other".into(), None).await,
            ),
            (
                "another session",
                fixture.pass(|n| n[4] = other.clone(), None).await,
            ),
            (
                "an expired pass",
                fixture.pass(|_| {}, Some(now - 7200)).await,
            ),
        ];
        // A pass signed by another peer than the submitter.
        let stranger = libp2p::identity::Keypair::generate_ed25519();
        let claim_names = fixture.pass(|_| {}, None).await;
        let stranger_pass = querymt_remote::ModelPass::issue_now(
            &stranger,
            querymt_remote::ModelPassClaim {
                audience: &claim_names.audience,
                model_node: &claim_names.model_node,
                provider: &claim_names.provider,
                model: &claim_names.model,
                session_id: &claim_names.session_id,
            },
        )
        .unwrap();
        refused.push(("another peer's pass", stranger_pass));
        // An altered pass.
        let mut altered = fixture.pass(|_| {}, None).await;
        altered.model_node = other.clone();
        refused.push(("an altered pass", altered));

        for (name, pass) in refused {
            assert!(
                matches!(
                    fixture.start(Some(pass)).await,
                    Err(AgentError::MeshAccessDenied)
                ),
                "{name} must refuse the turn"
            );
        }

        // A pass for a session bound to this host's own model is refused too:
        // the pass names a third node.
        let own = fixture.pass(|_| {}, None).await;
        fixture
            .config
            .provider
            .history_store()
            .set_session_provider_node_id(&fixture.sid, Some(&fixture.key.host.to_string()))
            .await
            .unwrap();
        assert!(matches!(
            fixture.start(Some(own)).await,
            Err(AgentError::MeshAccessDenied)
        ));
        fixture.mesh.shutdown().await;
    }

    /// Full access lets a turn without a pass use the host's own access, but a
    /// pass that is present and invalid refuses the turn: it never falls back.
    #[tokio::test]
    async fn a_pass_that_does_not_verify_refuses_the_turn_even_with_full_access() {
        use querymt_agent_kernel::error::AgentError;

        let fixture = ThirdNode::new("third-node-full-bad-pass").await;
        fixture
            .grant(querymt_remote::peer_access::PeerGrant::Full)
            .await;
        let other = libp2p::PeerId::random().to_string();

        let mut bad_signature = fixture.pass(|_| {}, None).await;
        let first = bad_signature.signature.remove(0);
        bad_signature
            .signature
            .insert(0, if first == '0' { '1' } else { '0' });
        let mut altered = fixture.pass(|_| {}, None).await;
        altered.model_node = other.clone();
        let cases = [
            ("a bad signature", bad_signature),
            ("an altered pass", altered),
            (
                "another model node",
                fixture.pass(|n| n[1] = other.clone(), None).await,
            ),
            (
                "an expired pass",
                fixture
                    .pass(
                        |_| {},
                        Some(
                            std::time::SystemTime::now()
                                .duration_since(std::time::UNIX_EPOCH)
                                .unwrap()
                                .as_secs()
                                - 7200,
                        ),
                    )
                    .await,
            ),
        ];
        for (name, pass) in cases {
            assert!(
                matches!(
                    fixture.start(Some(pass)).await,
                    Err(AgentError::MeshAccessDenied)
                ),
                "{name} must refuse the turn under Full access"
            );
        }

        // Without a pass, and with a valid one, Full access still runs the turn.
        fixture
            .start(None)
            .await
            .expect("Full access without a pass uses the host's access");
        let valid = fixture.pass(|_| {}, None).await;
        fixture
            .start(Some(valid))
            .await
            .expect("a valid pass is accepted under Full access");
        fixture.mesh.shutdown().await;
    }

    /// The pass the owner's node signs is the pass the session host accepts, and
    /// only a model on a third node gets one.
    #[tokio::test]
    async fn an_owner_issued_pass_is_accepted_by_the_session_host() {
        use crate::actor_ref::{sign_owner_pass, third_node};
        use querymt_agent_core::session_control::SessionModelBinding;

        let fixture = ThirdNode::new("third-node-owner-pass").await;
        fixture.grant(ThirdNode::sessions_only()).await;
        let session = fixture
            .config
            .provider
            .with_session(&fixture.sid)
            .await
            .unwrap();
        let llm = session.llm_config().unwrap();
        let binding = |node: Option<String>| SessionModelBinding {
            model_id: format!("{}/{}", llm.provider, llm.model),
            provider: llm.provider.clone(),
            model: llm.model.clone(),
            llm_config_id: llm.id,
            provider_node_id: node,
        };
        let host = *fixture.mesh.peer_id();
        let own = fixture.issuer.public().to_peer_id();

        let third = binding(Some(fixture.node.clone()));
        let node = third_node(&host, &own, third.provider_node_id.as_deref())
            .expect("a third node's model needs a pass");
        let pass = sign_owner_pass(&fixture.issuer, &host, &node, &third, &fixture.sid)
            .expect("the owner signs a pass");
        fixture
            .start(Some(pass))
            .await
            .expect("the session host accepts the pass its prompter signed");

        // The host's own model, this node's own model and no model need none.
        for node in [
            Some(host.to_string()),
            Some(own.to_string()),
            Some("local".to_string()),
            None,
        ] {
            assert!(third_node(&host, &own, node.as_deref()).is_none());
        }
        fixture.mesh.shutdown().await;
    }

    #[tokio::test]
    async fn full_access_may_use_the_hosts_own_access() {
        let fixture = ThirdNode::new("third-node-full").await;
        fixture
            .grant(querymt_remote::peer_access::PeerGrant::Full)
            .await;
        let turn = fixture
            .start(None)
            .await
            .expect("Full access may use the host's own access on a third node");
        assert!(turn.uses_explicit_mesh_provider());
        fixture.mesh.shutdown().await;
    }

    #[tokio::test]
    async fn below_full_a_third_node_needs_a_pass() {
        use querymt_agent_kernel::agent::session_actor::TurnAuthority;
        use querymt_agent_kernel::error::AgentError;
        use querymt_agent_kernel::session::domain_schedule::ScheduleOrigin;

        let fixture = ThirdNode::new("third-node-no-pass").await;
        fixture.grant(ThirdNode::sessions_only()).await;
        assert!(matches!(
            fixture.start(None).await,
            Err(AgentError::MeshAccessDenied)
        ));

        // A scheduled turn carries no pass.
        // `from_stored_origin` makes its principal with `PeerTurn::from_stored`.
        let stored = crate::peer_turn::PeerTurn::from_stored(
            &fixture.key.host.to_string(),
            &fixture.key.peer.to_string(),
            Some(&fixture.mesh),
        )
        .await
        .unwrap();
        assert!(stored.pass().is_none());
        let TurnAuthority::External(peer) = crate::peer_turn::stored_authority(
            ScheduleOrigin::Peer {
                host: fixture.key.host.to_string(),
                peer: fixture.key.peer.to_string(),
            },
            Some(&fixture.mesh),
        )
        .await
        .unwrap() else {
            panic!("expected a peer turn");
        };
        let session = fixture
            .config
            .provider
            .with_session(&fixture.sid)
            .await
            .unwrap();
        peer.check(None).await.unwrap();
        assert!(matches!(
            peer.clone().admit_session(session, None),
            Err(AgentError::MeshAccessDenied)
        ));
        fixture.mesh.shutdown().await;
    }

    /// `SetSessionModel` below full access may pin another node, never this host.
    #[tokio::test]
    async fn selecting_a_host_model_needs_full_access() {
        use kameo::remote::messaging::SwarmResponse;
        use querymt_agent_kernel::agent::session_control::SessionModelSelection;
        use querymt_agent_kernel::error::AgentError;
        use querymt_remote::NodeId;
        use querymt_remote::mesh_ingress::MeshIngress as _;
        use querymt_remote::peer_access::{PeerGrant, PeerGrantKey};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let router = mesh.inbound_router();
        let store = mesh.quota_store();
        let peer = libp2p::PeerId::random();
        let key = PeerGrantKey {
            host: NodeId::from_peer_id(*mesh.peer_id()),
            peer: NodeId::from_peer_id(peer),
        };
        let initial = store.grant(&key).await.unwrap();
        store
            .replace_grant(
                &key,
                initial.revision,
                PeerGrant::Custom {
                    sessions: true,
                    filesystem: false,
                    shell: false,
                    providers: vec![],
                },
            )
            .await
            .unwrap();
        let (session, id) = spawn_test_actor_with_id(config.clone(), "peer-model-selection").await;
        crate::test_helpers::fixtures::serve_session(&mesh, &session, &config, &id);
        let select = |node: Option<String>| {
            session_ask_for(
                crate::test_helpers::fixtures::gateway_id(&session),
                &id,
                &querymt_agent_kernel::agent::messages::SetSessionModel {
                    selection: SessionModelSelection {
                        model_id: "mock/peer-model".into(),
                        provider_node_id: node,
                    },
                    recipe_checked: false,
                },
            )
        };

        let Ok(SwarmResponse::Ask(Ok(_))) =
            router.handle_v1(peer, select(Some(peer.to_string()))).await
        else {
            panic!("a session grant may pin the caller's own node");
        };
        // A third node's model is selectable too: using it needs the peer's pass.
        let Ok(SwarmResponse::Ask(Ok(_))) = router
            .handle_v1(peer, select(Some(libp2p::PeerId::random().to_string())))
            .await
        else {
            panic!("a session grant may pin a third node");
        };
        for node in [
            None,
            Some("local".to_string()),
            Some(mesh.peer_id().to_string()),
            Some("not-a-node".to_string()),
        ] {
            let Ok(SwarmResponse::Ask(Err(kameo::error::RemoteSendError::HandlerError(error)))) =
                router.handle_v1(peer, select(node)).await
            else {
                panic!("a session grant must not select one of the host's own models");
            };
            assert!(matches!(
                rmp_serde::from_slice::<AgentError>(&error).unwrap(),
                AgentError::MeshAccessDenied
            ));
        }
        mesh.shutdown().await;
    }

    #[tokio::test]
    async fn peer_access_read_and_usage_hints_are_scoped_to_the_authenticated_peer() {
        use crate::node_manager::{GetPeerSharing, PeerAccessInvalidated};
        use crate::remote_setup::spawn_and_register_local_mesh_actors;
        use kameo::remote::messaging::SwarmResponse;
        use querymt_remote::NodeId;
        use querymt_remote::mesh_ingress::MeshIngress;
        use querymt_remote::peer_access::quota::{
            AttemptUsage, QuotaAttempt, QuotaEdit, QuotaLimit, QuotaScope, QuotaWindow,
        };
        use querymt_remote::peer_access::{ModelSelection, PeerGrant, PeerGrantKey, ProviderGrant};
        use serde_json::{Value, json};

        let (config, dir) = test_agent_config().await;
        let mesh = bootstrap_guarded_lan(&dir).await;
        let handle = crate::extension::handle_with_mesh(config);
        handle.set_mesh(mesh.clone());
        let refs = spawn_and_register_local_mesh_actors(&handle, &mesh).await;
        let node = refs.node_manager.id();
        let router = mesh.inbound_router();
        let store = mesh.quota_store();
        let host = NodeId::from_peer_id(*mesh.peer_id());
        let recipient = libp2p::PeerId::random();
        let other = libp2p::PeerId::random();
        let key = PeerGrantKey {
            host,
            peer: NodeId::from_peer_id(recipient),
        };
        let get = |peer| async move {
            let SwarmResponse::Ask(Ok(bytes)) = router
                .handle_v1(
                    peer,
                    node_ask::<RemoteNodeManager, _>(node, &GetPeerSharing),
                )
                .await
                .unwrap()
            else {
                panic!("expected peer-specific access snapshot");
            };
            rmp_serde::from_slice::<Value>(&bytes).unwrap()
        };
        assert_eq!(get(recipient).await, json!({"status":"denied"}));
        let initial = store.grant(&key).await.unwrap();
        let custom = store
            .replace_grant(
                &key,
                initial.revision,
                PeerGrant::Custom {
                    sessions: true,
                    filesystem: false,
                    shell: false,
                    providers: vec![ProviderGrant {
                        provider_id: "mock".into(),
                        models: ModelSelection::All,
                    }],
                },
            )
            .await
            .unwrap();
        let now = time::OffsetDateTime::now_utc().unix_timestamp();
        let scope = QuotaScope {
            provider_id: "mock".into(),
            model_id: None,
        };
        let revision = store
            .edit_quota(
                &key,
                custom.revision,
                &scope,
                QuotaEdit::Reconfigure(QuotaLimit::Finite {
                    tokens: 30,
                    window: QuotaWindow::Manual,
                }),
                now,
            )
            .await
            .unwrap();
        let visible = get(recipient).await;
        assert_eq!(visible["status"], "granted");
        assert_eq!(visible["effective"]["mode"], "custom");
        assert_eq!(visible["effective"]["shell"], false);
        assert_eq!(visible["quotas"][0]["limit"]["limit_tokens"], "30");
        assert_eq!(get(other).await, json!({"status":"denied"}));

        let mut updates = handle.subscribe_ext_notifications();
        let attempt = store
            .reserve(QuotaAttempt {
                peer: key.clone(),
                provider_id: "mock".into(),
                model_id: "fixture".into(),
                request_id: Uuid::now_v7(),
                estimate: querymt_remote::peer_access::quota::QuotaEstimate {
                    reserved_tokens: 20,
                    prompt_tokens: 5,
                },
                now,
            })
            .await
            .unwrap();
        store.mark_dispatched(attempt).await.unwrap();
        store
            .settle(attempt, AttemptUsage::Observed(12))
            .await
            .unwrap();
        // Both reservation and settlement change the peer-visible balance.
        for _ in 0..2 {
            let event = tokio::time::timeout(Duration::from_secs(3), updates.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(
                serde_json::from_str::<Value>(event.params.get()).unwrap(),
                json!({"version":1,"peer_id":recipient.to_string(),"direction":"outgoing","reason":"quota"})
            );
        }
        assert_eq!(
            get(recipient).await["quotas"][0]["usage"]["available_tokens"],
            "18"
        );
        assert_eq!(store.grant(&key).await.unwrap().revision, revision);

        let full = store
            .replace_grant(&key, revision, PeerGrant::Full)
            .await
            .unwrap();
        let visible = get(recipient).await;
        assert_eq!(visible["effective"]["mode"], "full");
        assert_eq!(visible["effective"]["shell"], true);
        assert_eq!(visible["quotas"], json!([]));
        store
            .replace_grant(&key, full.revision, PeerGrant::None)
            .await
            .unwrap();
        assert_eq!(get(recipient).await, json!({"status":"denied"}));
        let hint = router
            .handle_v1(
                other,
                node_ask::<RemoteNodeManager, _>(node, &PeerAccessInvalidated::Policy),
            )
            .await
            .unwrap();
        assert!(matches!(hint, SwarmResponse::Ask(Ok(_))));
        let event = tokio::time::timeout(Duration::from_secs(3), updates.recv())
            .await
            .unwrap()
            .unwrap();
        assert_eq!(
            serde_json::from_str::<Value>(event.params.get()).unwrap(),
            json!({"version":1,"peer_id":other.to_string(),"direction":"incoming","reason":"policy"})
        );
        refs.node_manager.stop_gracefully().await.unwrap();
        mesh.shutdown().await;
    }

    #[tokio::test]
    async fn test_list_sessions_uses_initial_intent_snapshot_as_title() {
        assert_mesh_session_title_precedence(false).await;
    }

    #[tokio::test]
    async fn mesh_reads_show_the_owners_name_before_initial_intent() {
        assert_mesh_session_title_precedence(true).await;
    }

    async fn assert_mesh_session_title_precedence(rename_first: bool) {
        use crate::node_manager::ListRemoteSessionsWithLifecycle;

        let (nm_ref, config, _td) = spawn_test_node_manager_with_mesh().await;

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create");

        let session = config
            .provider
            .history_store()
            .get_session(&resp.session_id)
            .await
            .expect("session lookup")
            .expect("created session should exist");

        config
            .provider
            .history_store()
            .create_intent_snapshot(IntentSnapshot {
                id: 0,
                session_id: session.id,
                task_id: None,
                summary: "Remote title from snapshot".to_string(),
                constraints: None,
                next_step_hint: None,
                revision: 1,
                source: "test".to_string(),
                source_ref: None,
                created_at: time::OffsetDateTime::now_utc(),
            })
            .await
            .expect("create intent snapshot");

        let store = config.provider.history_store();
        let names = if rename_first {
            &[Some("Saved name"), None][..]
        } else {
            &[None]
        };
        for &name in names {
            if rename_first {
                store
                    .set_session_name(&resp.session_id, name.map(str::to_owned))
                    .await
                    .unwrap();
            }
            let expected = name.or(Some("Remote title from snapshot"));
            let listed = nm_ref
                .ask(ListRemoteSessions {
                    offset: None,
                    limit: None,
                })
                .await
                .unwrap();
            let item = listed
                .sessions
                .iter()
                .find(|row| row.session_id == resp.session_id)
                .unwrap();
            assert_eq!(item.title.as_deref(), expected);

            let listed = nm_ref
                .ask(ListRemoteSessionsWithLifecycle {
                    offset: None,
                    limit: None,
                    cwd: None,
                    scope: Default::default(),
                    lifecycle: Default::default(),
                })
                .await
                .unwrap();
            let item = listed
                .sessions
                .iter()
                .find(|row| row.session.session_id == resp.session_id)
                .unwrap();
            assert_eq!(item.session.title.as_deref(), expected);

            let resumed = nm_ref
                .ask(ResumeRemoteSession {
                    session_id: resp.session_id.clone(),
                })
                .await
                .unwrap();
            assert_eq!(resumed.title.as_deref(), expected);
        }
    }

    #[tokio::test]
    async fn test_create_multiple_sessions() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let mut session_ids = Vec::new();
        for _ in 0..3 {
            let resp = nm_ref
                .ask(CreateRemoteSession { cwd: None })
                .await
                .expect("create");

            session_ids.push(resp.session_id);
        }

        // All IDs should be unique
        let mut sorted = session_ids.clone();
        sorted.sort();
        sorted.dedup();
        assert_eq!(sorted.len(), 3, "all session IDs should be unique");

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;
        assert_eq!(sessions.len(), 3);
    }

    #[tokio::test]
    async fn test_stop_session_runtime() {
        let (nm_ref, config, _td) = spawn_test_node_manager_with_mesh().await;

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create");

        nm_ref
            .ask(StopRemoteSessionRuntime {
                session_id: resp.session_id.clone(),
            })
            .await
            .expect("stop runtime should succeed");

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;
        // Stop removes the runtime actor but the session row persists in
        // SQLite, so ListRemoteSessions (which now queries the session store)
        // still returns it.
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, resp.session_id);
        assert!(
            config
                .provider
                .history_store()
                .get_session(&resp.session_id)
                .await
                .expect("session lookup")
                .is_some(),
            "stop should remove only the runtime, not persisted history"
        );
    }

    #[tokio::test]
    async fn test_stop_nonexistent_session_runtime() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let result = nm_ref
            .ask(StopRemoteSessionRuntime {
                session_id: "does-not-exist".to_string(),
            })
            .await;

        assert!(
            matches!(result, Err(SendError::HandlerError(_))),
            "stopping nonexistent session should fail with HandlerError"
        );
    }

    #[tokio::test]
    async fn test_get_node_info() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let info = nm_ref
            .ask(GetNodeInfo)
            .await
            .expect("get_node_info should succeed");

        assert!(!info.hostname.is_empty(), "hostname should not be empty");
        assert_eq!(info.active_sessions, Some(0));
        assert!(!info.capabilities.is_empty());
    }

    #[tokio::test]
    async fn test_get_node_info_reflects_session_count() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        for _ in 0..2 {
            nm_ref
                .ask(CreateRemoteSession { cwd: None })
                .await
                .expect("create");
        }

        let info = nm_ref.ask(GetNodeInfo).await.expect("info");
        assert_eq!(info.active_sessions, Some(2));
    }

    #[tokio::test]
    async fn test_create_session_emits_events() {
        let (nm_ref, config, _td) = spawn_test_node_manager_no_mesh().await;

        let mut rx = config.subscribe_events();

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create");

        let event = tokio::time::timeout(std::time::Duration::from_millis(500), async {
            loop {
                let event = rx.recv().await.expect("recv");
                if event.session_id() == resp.session_id
                    && matches!(event.kind(), AgentEventKind::SessionCreated)
                {
                    break event;
                }
            }
        })
        .await
        .expect("should receive SessionCreated event within timeout");

        assert_eq!(event.session_id(), resp.session_id);
        assert!(matches!(event.kind(), AgentEventKind::SessionCreated));
    }

    #[tokio::test]
    async fn test_create_session_cwd_tracked_in_list() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;
        let cwd_dir = TempDir::new().unwrap();
        let cwd_str = cwd_dir.path().to_string_lossy().to_string();

        let resp = nm_ref
            .ask(CreateRemoteSession {
                cwd: Some(cwd_str.clone()),
            })
            .await
            .expect("create");

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;

        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, resp.session_id);
        assert_eq!(sessions[0].cwd, Some(cwd_str));
    }

    #[tokio::test]
    async fn test_stop_then_create_reuses_slot() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        // Create + destroy
        let resp1 = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create 1");

        nm_ref
            .ask(StopRemoteSessionRuntime {
                session_id: resp1.session_id.clone(),
            })
            .await
            .expect("stop");

        // Create again — should succeed and produce a different session ID
        let resp2 = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create 2");

        assert_ne!(resp1.session_id, resp2.session_id);

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;
        // Both sessions appear: resp1 is stopped but still persisted in
        // SQLite, resp2 is the newly created live session.
        assert_eq!(sessions.len(), 2);
        let ids: Vec<&str> = sessions.iter().map(|s| s.session_id.as_str()).collect();
        assert!(
            ids.contains(&resp1.session_id.as_str()),
            "stopped session should still be listed from SQLite"
        );
        assert!(
            ids.contains(&resp2.session_id.as_str()),
            "new session should be listed"
        );
    }

    #[tokio::test]
    async fn test_resume_stopped_session() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create");

        nm_ref
            .ask(StopRemoteSessionRuntime {
                session_id: resp.session_id.clone(),
            })
            .await
            .expect("stop");

        let resumed = nm_ref
            .ask(ResumeRemoteSession {
                session_id: resp.session_id.clone(),
            })
            .await
            .expect("resume");

        assert_eq!(resumed.session_id, resp.session_id);

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].session_id, resp.session_id);
    }

    /// Regression test: after stopping and resuming a session, the
    /// rematerialized actor's remote `GetEventStream` should include
    /// previously persisted events. Multi-thread runtime is required so
    /// mesh I/O on `MESH_RUNTIME` cannot deadlock against a current-thread
    /// test runtime waiting on the session actor.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn test_resume_session_exposes_persisted_event_stream() {
        let (nm_ref, config, _td) = spawn_test_node_manager_with_mesh().await;
        let control_timeout = Duration::from_secs(5);

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .mailbox_timeout(control_timeout)
            .reply_timeout(control_timeout)
            .send()
            .await
            .unwrap_or_else(|err| panic!("create timed out after {control_timeout:?}: {err}"));

        // Persist a durable event through the agent's event sink.
        config
            .emit_event_persisted(
                &resp.session_id,
                querymt_agent_core::events::AgentEventKind::SessionCreated,
            )
            .await
            .expect("persist SessionCreated event");

        // More events than one chunk holds, so the read must continue across
        // the chunk boundary (the first event, SessionCreated, makes it +2).
        for _ in 0..querymt_agent_kernel::agent::messages::MAX_EVENT_STREAM_CHUNK_EVENTS + 1 {
            config
                .emit_event_persisted(
                    &resp.session_id,
                    querymt_agent_core::events::AgentEventKind::Cancelled,
                )
                .await
                .expect("persist chunk event");
        }

        // Stop the live actor so the session is no longer in-memory.
        nm_ref
            .ask(StopRemoteSessionRuntime {
                session_id: resp.session_id.clone(),
            })
            .mailbox_timeout(control_timeout)
            .reply_timeout(control_timeout)
            .send()
            .await
            .unwrap_or_else(|err| panic!("stop timed out after {control_timeout:?}: {err}"));

        // Resume rematerializes from SQLite and exports a remote ref. kameo
        // reply_timeout does not cancel the DelegatedReply task, so bound
        // the wait with an outer timeout.
        let resumed = tokio::time::timeout(
            control_timeout,
            nm_ref
                .ask(ResumeRemoteSession {
                    session_id: resp.session_id.clone(),
                })
                .mailbox_timeout(control_timeout)
                .reply_timeout(control_timeout)
                .send(),
        )
        .await
        .unwrap_or_else(|_| panic!("resume outer timeout after {control_timeout:?}"))
        .unwrap_or_else(|err| panic!("resume timed out after {control_timeout:?}: {err}"));

        let session_ref = match resumed.handoff {
            SessionHandoff::DirectRemote { session_ref } => session_ref,
            other => panic!("expected DirectRemote handoff, got {other:?}"),
        };

        let paged = crate::test_helpers::fixtures::with_test_mesh(std::sync::Arc::new(
            crate::RemoteSession::new(session_ref, "test-peer".into(), resp.session_id.clone()),
        ))
        .await
        .get_event_stream()
        .await
        .expect("chunked remote history");
        let events = paged;
        assert!(
            events.len() > querymt_agent_kernel::agent::messages::MAX_EVENT_STREAM_CHUNK_EVENTS
        );
        assert!(events.windows(2).all(|pair| pair[0].seq < pair[1].seq));
        assert!(
            events.iter().all(|e| e.session_id == resp.session_id),
            "events should belong to the resumed session"
        );
        // Every event persisted before the stop is returned, the first one included.
        let owner_seqs: Vec<i64> = config
            .event_sink
            .journal()
            .load_session_stream(&resp.session_id, None, None)
            .await
            .unwrap()
            .into_iter()
            .map(|event| event.stream_seq)
            .collect();
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), owner_seqs);
    }

    /// Sequential resume of the same session must reuse the existing actor
    /// instead of spawning a duplicate.
    #[tokio::test]
    async fn test_resume_same_session_reuses_actor() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let resp = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create");

        let first_handoff = nm_ref
            .ask(ResumeRemoteSession {
                session_id: resp.session_id.clone(),
            })
            .await
            .expect("first resume");

        let first_id = match first_handoff.handoff {
            SessionHandoff::DirectRemote { session_ref } => session_ref.id().sequence_id(),
            other => panic!("expected DirectRemote, got {other:?}"),
        };

        let second_handoff = nm_ref
            .ask(ResumeRemoteSession {
                session_id: resp.session_id.clone(),
            })
            .await
            .expect("second resume");

        let second_id = match second_handoff.handoff {
            SessionHandoff::DirectRemote { session_ref } => session_ref.id().sequence_id(),
            other => panic!("expected DirectRemote, got {other:?}"),
        };

        assert_eq!(
            first_id, second_id,
            "second resume must return the same actor as the first"
        );

        // Only one entry in the session list.
        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;
        let count = sessions
            .iter()
            .filter(|s| s.session_id == resp.session_id)
            .count();
        assert_eq!(count, 1, "session should appear exactly once in the list");
    }

    /// Resuming two different sessions concurrently should succeed for both.
    #[tokio::test]
    async fn test_resume_different_sessions_both_succeed() {
        let (nm_ref, _config, _td) = spawn_test_node_manager_with_mesh().await;

        let s1 = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create s1");

        let s2 = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create s2");

        // Resume both concurrently — neither should block the other.
        let (r1, r2) = tokio::join!(
            nm_ref.ask(ResumeRemoteSession {
                session_id: s1.session_id.clone()
            }),
            nm_ref.ask(ResumeRemoteSession {
                session_id: s2.session_id.clone()
            }),
        );

        let h1 = r1.expect("resume s1");
        let h2 = r2.expect("resume s2");

        let id1 = match h1.handoff {
            SessionHandoff::DirectRemote { session_ref } => session_ref.id().sequence_id(),
            other => panic!("s1: expected DirectRemote, got {other:?}"),
        };
        let id2 = match h2.handoff {
            SessionHandoff::DirectRemote { session_ref } => session_ref.id().sequence_id(),
            other => panic!("s2: expected DirectRemote, got {other:?}"),
        };

        assert_ne!(id1, id2, "different sessions must have different actors");
    }

    #[tokio::test]
    async fn test_fork_remote_session_returns_live_child_ref() {
        let (nm_ref, config, _td) = spawn_test_node_manager_with_mesh().await;

        let parent = nm_ref
            .ask(CreateRemoteSession { cwd: None })
            .await
            .expect("create parent");

        let message_id = Uuid::new_v4().to_string();
        config
            .provider
            .history_store()
            .add_message(
                &parent.session_id,
                AgentMessage {
                    id: message_id.clone(),
                    session_id: parent.session_id.clone(),
                    role: ChatRole::User,
                    parts: vec![MessagePart::Text {
                        content: "fork here".to_string(),
                    }],
                    created_at: time::OffsetDateTime::now_utc().unix_timestamp(),
                    parent_message_id: None,
                    source_provider: None,
                    source_model: None,
                },
            )
            .await
            .expect("insert parent message");

        let resp = nm_ref
            .ask(ForkRemoteSession {
                source_session_id: parent.session_id.clone(),
                message_id: Some(message_id),
                cursor_id: None,
            })
            .await
            .expect("fork child");

        assert_ne!(resp.session_id, parent.session_id);
        let session_ref = match resp.handoff {
            SessionHandoff::DirectRemote { session_ref } => session_ref,
            SessionHandoff::LookupOnly => panic!("expected direct handoff in mesh test"),
            SessionHandoff::NoAttachPath => panic!("expected attachable handoff in mesh test"),
        };
        assert!(
            crate::test_helpers::fixtures::with_test_mesh(std::sync::Arc::new(
                crate::RemoteSession::new(session_ref, "test-peer".into(), resp.session_id.clone(),)
            ))
            .await
            .get_mode()
            .await
            .is_ok()
        );

        let sessions = nm_ref
            .ask(ListRemoteSessions {
                offset: None,
                limit: None,
            })
            .await
            .expect("list")
            .sessions;
        assert!(sessions.iter().any(|s| s.session_id == resp.session_id));
    }
}

// ═══════════════════════════════════════════════════════════════════════════
//  Arc<dyn SessionEndpoint> identification edge cases
// ═══════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_from_actor_ref_into_local() {
    let (config, _td) = test_agent_config().await;
    let runtime = SessionRuntime::new(
        None,
        HashMap::new(),
        querymt_agent_kernel::agent::core::McpToolState::empty(),
    );
    let actor = SessionActor::new(config.clone(), "from-test".to_string(), runtime);
    let actor_ref = SessionActor::spawn(actor);
    actor_ref.wait_for_startup().await;

    // Test the From<ActorRef<SessionActor>> conversion
    let session_ref: Arc<dyn SessionEndpoint> =
        querymt_agent_kernel::agent::local_endpoint::test_endpoint(actor_ref, &config);
    assert!(!session_ref.is_remote());
    assert_eq!(session_ref.node_label(), "local");
}

#[tokio::test]
async fn test_session_actor_ref_clone() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config, "clone-test").await;
    let cloned = session_ref.clone();

    // Both should work independently
    let m1 = session_ref.get_mode().await.expect("get_mode original");
    let m2 = cloned.get_mode().await.expect("get_mode clone");
    assert_eq!(m1, m2);
}

// ═══════════════════════════════════════════════════════════════════════════
//  SessionRegistry — interaction with Arc<dyn SessionEndpoint>
// ═══════════════════════════════════════════════════════════════════════════

#[tokio::test]
async fn test_registry_get_returns_working_ref() {
    let (config, _td) = test_agent_config().await;
    let session_ref = spawn_test_session(config.clone(), "reg-work-1").await;

    let mut registry = SessionRegistry::new(config);
    registry.insert("reg-work-1".to_string(), session_ref);

    // Get the ref from registry and use it
    let stored_ref = registry.get("reg-work-1").expect("should exist");
    let mode = stored_ref
        .get_mode()
        .await
        .expect("get_mode via registry ref");
    assert_eq!(mode, AgentMode::Build);
}

#[tokio::test]
async fn test_registry_insert_via_actor_ref() {
    let (config, _td) = test_agent_config().await;
    let runtime = SessionRuntime::new(
        None,
        HashMap::new(),
        querymt_agent_kernel::agent::core::McpToolState::empty(),
    );
    let actor = SessionActor::new(config.clone(), "raw-actor".to_string(), runtime);
    let actor_ref = SessionActor::spawn(actor);
    actor_ref.wait_for_startup().await;

    let mut registry = SessionRegistry::new(config.clone());
    registry.insert(
        "raw-actor".to_string(),
        querymt_agent_kernel::agent::local_endpoint::test_endpoint(actor_ref, &config),
    );

    let stored = registry.get("raw-actor").expect("should exist");
    assert!(!stored.is_remote());
}
