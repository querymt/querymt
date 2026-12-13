//! Delegation's provider-node choice against the mesh's endpoints (task 6.6).

use std::sync::Arc;

use querymt_agent_mesh::extension::handle_with_mesh;
use querymt_agent_mesh::test_helpers::fixtures::AgentConfigFixture;
use querymt_agent_runtime::delegation::resolve_delegate_provider_node;
use querymt_agent_runtime::extension::EndpointResolver;

fn random_provider_node_id() -> String {
    querymt_agent_mesh::NodeId::from_peer_id(
        libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id(),
    )
    .to_string()
}

/// Sync on purpose: this helper starts its own current-thread runtime to build a
/// handle with the mesh extension and take the resolver it installs. The three
/// tests below must therefore stay `#[test]`: under `#[tokio::test]` the nested
/// `block_on` would panic.
fn test_endpoints() -> Arc<dyn EndpointResolver> {
    tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .expect("build a runtime")
        .block_on(async {
            let fixture = AgentConfigFixture::new().await;
            let handle = handle_with_mesh(fixture.config.clone());
            handle
                .ports()
                .endpoint_resolver()
                .cloned()
                .expect("the mesh extension installs the endpoint resolver")
        })
}

#[test]
fn model_override_preserves_routed_provider_node_when_unspecified() {
    let routed_node_id = random_provider_node_id();

    assert_eq!(
        resolve_delegate_provider_node(&*test_endpoints(), None, Some(routed_node_id.clone())),
        Ok(Some(routed_node_id))
    );
}

#[test]
fn model_override_prefers_explicit_provider_node_over_route() {
    let explicit_node_id = random_provider_node_id();
    let routed_node_id = random_provider_node_id();

    assert_eq!(
        resolve_delegate_provider_node(
            &*test_endpoints(),
            Some(explicit_node_id.as_str()),
            Some(routed_node_id),
        ),
        Ok(Some(explicit_node_id))
    );
}

#[test]
fn model_override_rejects_invalid_explicit_provider_node() {
    let error = resolve_delegate_provider_node(
        &*test_endpoints(),
        Some("not-a-provider-node"),
        Some(random_provider_node_id()),
    )
    .expect_err("invalid explicit provider node must fail");

    assert!(error.contains("Invalid provider node 'not-a-provider-node'"));
}
