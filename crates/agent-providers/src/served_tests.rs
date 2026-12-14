//! The served methods of the providers extensions, checked through a runtime that installs
//! them. They sat in the kernel's `ext_methods` and `capabilities` tests and moved here with
//! the extensions they name (task 8.7); the assertions are unchanged.

use std::sync::Arc;

use querymt_agent_runtime::acp::protocol::{Error, ExtRequest};
use querymt_agent_runtime::send_agent::SendAgent;
use querymt_agent_runtime::test_utils::TestAgent;
use serde_json::value::RawValue;

async fn call(agent: &TestAgent, method: &str) -> Result<serde_json::Value, Error> {
    let params = RawValue::from_string("{}".into()).unwrap();
    agent
        .handle
        .ext_method(ExtRequest::new(method, Arc::from(params)))
        .await
        .map(|response| serde_json::from_str(response.0.get()).unwrap())
}

/// The methods `ext_method_handler` matched and `get_capabilities` does
/// not list are registered (`router_lists_what_the_report_lists` covers
/// the listed ones), with a sample of the others.
#[tokio::test]
async fn every_served_method_is_registered() {
    let agent = TestAgent::new()
        .await
        .with_extensions(crate::extensions());
    for name in [
        "querymt/capabilities",
        "querymt/updatePlugins",
        "querymt/auth/account",
        "querymt/recipes/trustProvider",
        "querymt/session/undoStack",
    ] {
        // Registered, whether or not listed: the call reaches a handler
        // (here a handler's own answer, never method-not-found).
        if let Err(error) = call(&agent, name).await {
            assert_ne!(i32::from(error.code), -32601, "{name}");
        }
    }
}

/// The invalid-params answer of every method whose state moved behind its
/// extension (task 3.2) is the one its handler gave before: invalid-params
/// with `{"error": <serde message>}`, except `querymt/modelInfo`, which
/// answers the serialization error, and `querymt/auth/status`, which
/// never rejected its parameters.
#[tokio::test]
async fn moved_methods_keep_their_invalid_params_answer() {
    let agent = TestAgent::new()
        .await
        .with_extensions(crate::extensions());
    let send = |method: &'static str, params: &'static str| {
        let agent = &agent;
        async move {
            agent
                .handle
                .ext_method(ExtRequest::new(
                    method,
                    Arc::from(RawValue::from_string(params.into()).unwrap()),
                ))
                .await
        }
    };

    // A number is valid JSON and fits no parameter struct. The message
    // names the struct, so each keeps the name it had in its handler.
    for (method, name) in [
        ("querymt/auth/start", "StartReq"),
        ("querymt/auth/complete", "CompleteReq"),
        ("querymt/auth/logout", "LogoutReq"),
        ("querymt/auth/setApiToken", "SetApiTokenReq"),
        ("querymt/auth/clearApiToken", "ClearApiTokenReq"),
        ("querymt/auth/setMethod", "SetMethodReq"),
        ("querymt/auth/account", "AccountReq"),
        ("querymt/refreshModels", "RefreshReq"),
        ("querymt/recipes/preview", "ReferenceParams"),
        ("querymt/recipes/add", "AddParams"),
        ("querymt/recipes/trustProvider", "TrustParams"),
        ("querymt/recipes/get", "IdParams"),
        ("querymt/recipes/remove", "IdParams"),
        ("querymt/recipes/download", "IdParams"),
        ("querymt/recipes/cancelDownload", "IdParams"),
    ] {
        let error = send(method, "5").await.expect_err(method);
        assert_eq!(error.code, Error::invalid_params().code, "{method}");
        let data = error.data.as_ref().expect(method);
        assert_eq!(
            data["error"],
            format!("invalid type: integer `5`, expected struct {name} at line 1 column 1"),
            "{method}"
        );
        assert_eq!(data.as_object().unwrap().len(), 1, "{method}: {data}");
    }

    let error = send("querymt/modelInfo", "5").await.expect_err("modelInfo");
    let expected = Error::from(querymt_agent_runtime::error::AgentError::Serialization(
        "invalid type: integer `5`, expected struct ModelInfoRequest at line 1 column 1".into(),
    ));
    assert_eq!(error.code, expected.code);
    assert_eq!(error.message, expected.message);

    // `status` reads its parameters leniently: any that do not fit mean
    // "no filter".
    for params in ["5", "[1]", r#"{"provider": 5}"#, "null", "{}"] {
        send("querymt/auth/status", params)
            .await
            .unwrap_or_else(|error| panic!("status with {params}: {error:?}"));
    }
}

/// Covers model-recipe-sessions / Capabilities list the recipe methods.
#[tokio::test]
async fn capabilities_list_the_recipe_methods() {
    let agent = TestAgent::new()
        .await
        .with_extensions(crate::extensions());
    let capabilities = querymt_agent_runtime::control::capabilities::get_capabilities(&agent.handle);
    for method in [
        "preview",
        "add",
        "remove",
        "get",
        "trustProvider",
        "download",
        "cancelDownload",
    ] {
        let name = format!("querymt/recipes/{method}");
        assert!(capabilities.methods.contains(&name), "{name}");
    }
    assert!(
        capabilities
            .notifications
            .contains(&"querymt/recipes/downloadProgress".to_string())
    );
}

