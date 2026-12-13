//! Kernel routing that reaches a delegate's state through the members' port,
//! which the delegation extension provides: the planner finds a delegate's
//! pending elicitations, and the ACP elicitation answer reaches the delegate's
//! map. Moved from `elicitation.rs` and `acp/shared.rs` (task 8.3).

mod elicitation_tests {
    use crate::test_utils::DelegateTestFixture;
    use querymt_agent_runtime::elicitation::*;
    use tokio::sync::oneshot;

    #[tokio::test]
    async fn recovered_elicitation_routes_to_delegate() {
        let fixture = DelegateTestFixture::new().await.unwrap();
        let elicitation_id = "delegate-recovery-42";
        let (tx, rx) = oneshot::channel();
        register_pending_elicitation(
            &fixture.delegate.pending_elicitations(),
            elicitation_id.to_string(),
            PendingElicitationRegistration {
                session_id: "delegate-session".to_string(),
                form: PendingElicitationForm {
                    message: "Choose".to_string(),
                    requested_schema: serde_json::json!({
                        "type": "object",
                        "properties": {"selection": {"type": "string"}},
                        "required": ["selection"]
                    }),
                    source: "delegate:question".to_string(),
                },
                owner_authority: Some("delegate-authority".to_string()),
                run_id: Some("delegate-run".to_string()),
                tool_call_id: Some("delegate-tool".to_string()),
            },
            tx,
        )
        .await;

        let claim = claim_pending_elicitation_deliveries(
            fixture.planner.as_ref(),
            "delegate-session",
            None,
            "delegate-authority",
            "replacement",
        )
        .await
        .pop()
        .expect("delegate waiter should be discoverable from primary agent");
        assert_eq!(claim.elicitation_id, elicitation_id);
        assert_eq!(
            resolve_claimed_elicitation(
                fixture.planner.as_ref(),
                "delegate-session",
                elicitation_id,
                "replacement",
                claim.delivery_generation,
                ElicitationResponse {
                    action: ElicitationAction::Accept,
                    content: Some(serde_json::json!({"selection": "delegate"})),
                },
            )
            .await
            .unwrap(),
            ElicitationResolution::Resolved
        );
        assert_eq!(
            rx.await.unwrap().content,
            Some(serde_json::json!({"selection": "delegate"}))
        );
    }

    #[tokio::test]
    async fn take_sender_resolves_delegate_pending_elicitation() {
        let fixture = DelegateTestFixture::new().await.unwrap();

        let elicitation_id = "delegate-elicitation-1".to_string();
        let (tx, rx) = oneshot::channel();
        fixture.delegate.pending_elicitations().lock().await.insert(
            elicitation_id.clone(),
            PendingElicitation::for_test("delegate-session", tx),
        );

        let sender = take_pending_elicitation_sender(fixture.planner.as_ref(), &elicitation_id)
            .await
            .expect("delegate pending elicitation should be resolved");

        sender
            .send(ElicitationResponse {
                action: ElicitationAction::Accept,
                content: Some(serde_json::json!({"selection": "allow_once"})),
            })
            .unwrap();

        let response = rx.await.unwrap();
        assert_eq!(response.action, ElicitationAction::Accept);
        assert_eq!(
            response.content,
            Some(serde_json::json!({"selection": "allow_once"}))
        );
    }
}

mod acp_shared_tests {
    use crate::test_utils::DelegateTestFixture;
    use querymt_agent_runtime::acp::shared::*;
    use querymt_agent_runtime::elicitation::ElicitationAction;
    use std::collections::HashMap;
    use std::sync::Arc;
    use tokio::sync::{Mutex, oneshot};

    #[tokio::test]
    async fn lifecycle_extensions_do_not_load_or_attach_sessions() {
        let fixture = DelegateTestFixture::new()
            .await
            .expect("create agent fixture");
        let store = fixture.planner.config.provider.history_store();
        let session = store
            .create_session(None, None, None, None)
            .await
            .expect("create stored session");
        let session_id = session.public_id;
        let session_owners = SessionOwnerMap::default();
        let pending_elicitations: PendingElicitationMap = Arc::new(Mutex::new(HashMap::new()));

        for (method, params) in [
            (
                "querymt/session/getLifecycle",
                serde_json::json!({ "session_id": session_id }),
            ),
            (
                "querymt/session/setLifecycle",
                serde_json::json!({ "session_id": session_id, "resolved": true }),
            ),
        ] {
            let output = handle_rpc_message(
                fixture.planner.as_ref(),
                &session_owners,
                &pending_elicitations,
                "conn-lifecycle",
                RpcMessage {
                    jsonrpc: "2.0".to_string(),
                    method: method.to_string(),
                    params,
                    id: Some(serde_json::json!(1)),
                },
            )
            .await;
            assert!(
                output.response.expect("extension response").error.is_none(),
                "{method} should succeed without attaching"
            );
        }

        assert!(!session_owners.lock().await.contains_key(&session_id));
        assert!(
            fixture
                .planner
                .registry
                .lock()
                .await
                .get(&session_id)
                .is_none()
        );
    }

    #[tokio::test]
    async fn elicitation_result_routes_to_delegate_pending_map() {
        let fixture = DelegateTestFixture::new().await.unwrap();

        let elicitation_id = "delegate-elicitation-rpc".to_string();
        let (tx, rx) = oneshot::channel();
        fixture.delegate.pending_elicitations().lock().await.insert(
            elicitation_id.clone(),
            querymt_agent_runtime::elicitation::PendingElicitation::for_test(
                "delegate-session",
                tx,
            ),
        );

        let session_owners = SessionOwnerMap::default();
        let pending_elicitations = fixture.planner.pending_elicitations();

        let output = handle_rpc_message(
            fixture.planner.as_ref(),
            &session_owners,
            &pending_elicitations,
            "conn-1",
            RpcMessage {
                jsonrpc: "2.0".to_string(),
                method: "elicitation_result".to_string(),
                params: serde_json::json!({
                    "elicitation_id": elicitation_id,
                    "action": "accept",
                    "content": {"selection": "allow_once"}
                }),
                id: Some(serde_json::json!(1)),
            },
        )
        .await;
        let response = output.response.expect("request should produce response");

        assert!(
            response.error.is_none(),
            "rpc should succeed: {:?}",
            response.error
        );
        let delivered = rx
            .await
            .expect("delegate elicitation should receive response");
        assert_eq!(delivered.action, ElicitationAction::Accept);
        assert_eq!(
            delivered.content,
            Some(serde_json::json!({"selection": "allow_once"}))
        );
    }
}
