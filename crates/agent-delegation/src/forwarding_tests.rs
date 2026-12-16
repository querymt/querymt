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
