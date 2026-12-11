//! Delegation's provider-node choice against the mesh's endpoints (task 6.6).

use querymt_agent_runtime::delegation::resolve_delegate_provider_node;

fn random_provider_node_id() -> String {
    crate::NodeId::from_peer_id(
        libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id(),
    )
    .to_string()
}

fn test_endpoints() -> crate::endpoints::MeshEndpoints {
    crate::endpoints::MeshEndpoints::new(tokio::sync::watch::channel(None).0)
}

#[test]
fn model_override_preserves_routed_provider_node_when_unspecified() {
    let routed_node_id = random_provider_node_id();

    assert_eq!(
        resolve_delegate_provider_node(&test_endpoints(), None, Some(routed_node_id.clone())),
        Ok(Some(routed_node_id))
    );
}

#[test]
fn model_override_prefers_explicit_provider_node_over_route() {
    let explicit_node_id = random_provider_node_id();
    let routed_node_id = random_provider_node_id();

    assert_eq!(
        resolve_delegate_provider_node(
            &test_endpoints(),
            Some(explicit_node_id.as_str()),
            Some(routed_node_id),
        ),
        Ok(Some(explicit_node_id))
    );
}

#[test]
fn model_override_rejects_invalid_explicit_provider_node() {
    let error = resolve_delegate_provider_node(
        &test_endpoints(),
        Some("not-a-provider-node"),
        Some(random_provider_node_id()),
    )
    .expect_err("invalid explicit provider node must fail");

    assert!(error.contains("Invalid provider node 'not-a-provider-node'"));
}
