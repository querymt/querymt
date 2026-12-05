//! Extension requests as the stdio server receives them: ACP keeps the leading
//! `_` of an extension method, the agent's handler matches the bare name.

use super::*;
use crate::acp::stdio::call_ext_method;

fn wire_request(method: &str, params: serde_json::Value) -> crate::acp::protocol::ExtRequest {
    crate::acp::protocol::ExtRequest::new(method, raw_params(&params.to_string()))
}

#[tokio::test]
async fn stdio_serves_underscore_prefixed_querymt_methods() {
    let f = HandleFixture::new().await;

    let capabilities = call_ext_method(
        &f.handle,
        wire_request("_querymt/capabilities", serde_json::json!({})),
    )
    .await
    .expect("_querymt/capabilities must reach the agent handler");
    assert_eq!(capabilities["transport"]["stdio"], true);

    let models = call_ext_method(
        &f.handle,
        wire_request("_querymt/models", serde_json::json!({})),
    )
    .await
    .expect("_querymt/models must reach the agent handler");
    assert!(models.is_object(), "unexpected models payload: {models}");
}

#[tokio::test]
async fn invalid_title_mutation_does_not_change_state() {
    use agent_client_protocol::ErrorCode;
    use serde_json::json;

    let f = crate::test_utils::TestAgent::new().await;
    let id = f.create_session().await;
    let store = f.config.provider.history_store();
    let previous = store
        .set_manual_session_title(&id, Some("Original title".into()))
        .await
        .unwrap()
        .state;
    let mut events = f.handle.subscribe_events();
    for params in [
        json!({"sessionId": id}),
        json!({"sessionId": id, "title": "   "}),
        json!({"sessionId": id, "title": "two\nlines"}),
        json!({"sessionId": id, "title": "a".repeat(81)}),
    ] {
        let err = call_ext_method(
            f.handle.as_ref(),
            wire_request("_querymt/session/setTitle", params),
        )
        .await
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::INVALID_PARAMS, "{err:?}");
    }
    let err = call_ext_method(
        f.handle.as_ref(),
        wire_request(
            "_querymt/session/setTitle",
            json!({"sessionId": "missing", "title": "Valid title"}),
        ),
    )
    .await
    .unwrap_err();
    assert_eq!(i32::from(err.code), -32002, "{err:?}");
    assert_eq!(
        store.get_session_title_state(&id).await.unwrap(),
        Some(previous)
    );
    assert!(events.try_recv().is_err());
}

#[tokio::test]
async fn stdio_still_serves_bare_querymt_methods() {
    let f = HandleFixture::new().await;

    let capabilities = call_ext_method(
        &f.handle,
        wire_request("querymt/capabilities", serde_json::json!({})),
    )
    .await
    .expect("querymt/capabilities");

    assert_eq!(capabilities["transport"]["stdio"], true);
}

#[tokio::test]
async fn stdio_unknown_querymt_method_is_method_not_found() {
    let f = HandleFixture::new().await;

    let err = call_ext_method(
        &f.handle,
        wire_request("_querymt/does/not/exist", serde_json::json!({})),
    )
    .await
    .expect_err("unknown method");

    assert_eq!(err.code, agent_client_protocol::ErrorCode::METHOD_NOT_FOUND);
}

#[tokio::test]
async fn stdio_denies_question_recovery_instead_of_reporting_method_not_found() {
    let f = HandleFixture::new().await;

    for method in [
        "_querymt/elicitation/listPendingSessions",
        "_querymt/elicitation/attachSession",
    ] {
        let err = call_ext_method(&f.handle, wire_request(method, serde_json::json!({})))
            .await
            .expect_err("recovery needs the WebSocket connection registry");

        assert_eq!(
            i32::from(err.code),
            crate::control::elicitation_recovery::ELICITATION_RECOVERY_DENIED_CODE,
            "{method}: {err:?}"
        );
    }
}
