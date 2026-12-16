//! Mesh behaviour of the agent handle (task 6.6): a remote member added at
//! runtime. Moved from `querymt-agent-mesh` (DEV-104).

use std::sync::Arc;

use querymt_agent_core::protocol::{Error, ExtRequest};
use querymt_agent_delegation::root_fixtures::root_over_with_extensions;
use querymt_agent_mesh::handle::remote_mesh::RemoteMeshExt as _;
use querymt_agent_runtime::agent::AgentRuntime;
use querymt_agent_runtime::send_agent::SendAgent as _;
use querymt_agent_runtime::test_utils::MockLlmProvider;
use serde_json::{Value, json};

fn raw(value: &Value) -> Arc<serde_json::value::RawValue> {
    Arc::from(serde_json::value::RawValue::from_string(value.to_string()).unwrap())
}

async fn call(root: &AgentRuntime, method: &str, params: Value) -> Result<Value, Error> {
    let response = root
        .ext_method(ExtRequest::new(method, raw(&params)))
        .await?;
    Ok(serde_json::from_str(response.0.get()).expect("valid JSON"))
}

#[tokio::test]
async fn added_remote_member_is_listed() {
    let (root, _dir, _) = root_over_with_extensions(
        querymt_agent_mesh::extension::factories(),
        MockLlmProvider::new(),
        &[],
        None,
        vec![],
        false,
        crate::delegation_fixtures::middleware_parts(),
    )
    .await;
    root.set_mesh(
        querymt_agent_mesh::test_helpers::fixtures::get_test_mesh()
            .await
            .clone(),
    );
    let response = call(
        &root,
        "querymt/agents/add",
        json!({"agent": {"kind": "remote", "id": "gpu", "name": "GPU", "peer": "gpu-node"}}),
    )
    .await
    .unwrap();
    assert_eq!(response["generation"], 1);

    let list = call(&root, "querymt/agents/list", json!({})).await.unwrap();
    assert_eq!(list["agents"][0]["id"], "gpu");
    assert_eq!(list["agents"][0]["origin"], "runtime");
    assert_eq!(list["agents"][0]["location"], "remote");
    root.shutdown().await;
}
