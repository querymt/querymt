//! The models of the peers of a mesh, listed for the model registry.

use crate::MeshHandle;
use querymt_agent_protocol_types::models::ModelEntry;
use querymt_agent_runtime::extension::RemoteModelEnumerator;

// ── Remote enumerator ─────────────────────────────────────────────────────────

/// Shared remote enumerator used by UI + ACP.
pub(crate) async fn enumerate_remote_models(mesh: &MeshHandle) -> Vec<ModelEntry> {
    use querymt_remote::request_timeout::ask;
    use querymt_remote::{GetProviderCatalog, ProviderCatalogActor, scoped_provider_catalog};

    let mut all_remote = Vec::new();
    let mut seen_peers = std::collections::HashSet::new();

    for scope in mesh.active_scopes() {
        for peer_id in mesh.route_peer_ids() {
            if !seen_peers.insert(peer_id) {
                continue;
            }

            let catalog_name = scoped_provider_catalog(&scope, &peer_id);
            let Ok(Some(catalog_ref)) = mesh
                .lookup_actor::<ProviderCatalogActor>(catalog_name)
                .await
            else {
                continue;
            };

            if catalog_ref.id().peer_id() != Some(&peer_id) {
                continue;
            }
            let snapshot = match ask::<_, _, querymt_remote::ProviderCatalogSnapshot, String>(
                mesh,
                &catalog_ref,
                &GetProviderCatalog,
                std::time::Duration::from_secs(10),
                std::time::Duration::from_secs(10),
            )
            .await
            {
                Ok(snapshot) => snapshot,
                Err(e) => {
                    log::warn!(
                        "enumerate_remote_models: GetProviderCatalog failed for '{}': {}",
                        peer_id,
                        e
                    );
                    continue;
                }
            };

            let node_id = peer_id.to_string();

            log::debug!(
                "enumerate_remote_models: got {} models from node '{}' ({})",
                snapshot.providers.len(),
                snapshot.node.node_label.as_deref().unwrap_or("unknown"),
                node_id
            );

            for m in snapshot.providers {
                let model = m.model.unwrap_or_else(|| "*".to_string());
                let provider = m.provider;
                all_remote.push(ModelEntry {
                    id: format!("{}/{}", provider, model),
                    label: m.label.unwrap_or_else(|| {
                        if model == "*" {
                            format!("{} (all models)", provider)
                        } else {
                            model.clone()
                        }
                    }),
                    source: "catalog".to_string(),
                    provider,
                    model,
                    node_id: Some(node_id.clone()),
                    node_label: snapshot.node.node_label.clone(),
                    family: m.family,
                    quant: m.quant,
                    recipe: None,
                    default_recipe: None,
                    takes_recipes: false,
                });
            }
        }
    }

    all_remote
}

#[async_trait::async_trait]
impl RemoteModelEnumerator for crate::peer_routing::MeshMembers {
    async fn enumerate(&self) -> Vec<ModelEntry> {
        enumerate_remote_models(&self.0).await
    }
}
