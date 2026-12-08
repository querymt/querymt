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
async fn invalid_title_requests_do_not_change_state() {
    use agent_client_protocol::ErrorCode;
    use serde_json::json;

    let f = crate::test_utils::TestAgent::new().await;
    let id = f.create_session().await;
    let store = f.config.provider.history_store();
    let previous = store
        .set_session_name_with_title(&id, Some("Original title".into()))
        .await
        .unwrap();
    let mut events = f.handle.subscribe_events();
    for params in [
        json!({"title": null}),
        json!({"sessionId": 12, "title": null}),
        json!({"sessionId": "  ", "title": null}),
        json!({"sessionId": id}),
        json!({"sessionId": id, "title": false}),
        json!({"sessionId": id, "title": "  "}),
        json!({"sessionId": id, "title": "two\nlines"}),
        json!({"sessionId": id, "title": "ends with newline\n"}),
        json!({"sessionId": id, "title": "\tstarts with tab"}),
        json!({"sessionId": id, "title": "line separator\u{2028}"}),
        json!({"sessionId": id, "title": "paragraph separator\u{2029}"}),
        json!({"sessionId": id, "title": "\u{754c}".repeat(81)}),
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
    let after = store.get_session_title(&id).await.unwrap().unwrap();
    assert_eq!(after.title, previous.title);
    assert_eq!(after.updated_at, previous.updated_at);
    assert!(events.try_recv().is_err());

    let max = "\u{754c}".repeat(80);
    for (input, expected) in [
        (json!(format!(" {max} ")), json!(max)),
        (json!(null), json!(null)),
    ] {
        let saved = call_ext_method(
            f.handle.as_ref(),
            wire_request(
                "_querymt/session/setTitle",
                json!({"sessionId": id, "title": input}),
            ),
        )
        .await
        .unwrap();
        let persisted = store.get_session_title(&id).await.unwrap().unwrap();
        assert_eq!(
            saved,
            json!({"title": expected, "updatedAt": persisted.updated_at})
        );
        assert_eq!(json!(persisted.title), expected);
        assert!(f.handle.registry.lock().await.get(&id).is_none());
    }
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
