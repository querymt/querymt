//! The models of the peers of a mesh, listed for the model registry.

use crate::MeshHandle;
use querymt_agent_kernel::extension::RemoteModelEnumerator;
use querymt_agent_protocol_types::models::{ModelEntry, RecipeSummary, RecipeVariantRef};
use querymt_remote::ProviderCatalogSnapshot;

// ── Remote enumerator ─────────────────────────────────────────────────────────

/// `ModelEntry::source` of a peer's recipe row.
const RECIPE_SOURCE: &str = "recipe";

/// The catalog `peer_id` offers in `scope`, asked now, or `None` when it cannot be reached.
async fn peer_catalog(
    mesh: &MeshHandle,
    scope: &querymt_remote::MeshScopeId,
    peer_id: libp2p::PeerId,
) -> Option<ProviderCatalogSnapshot> {
    use querymt_remote::request_timeout::ask;
    use querymt_remote::{GetProviderCatalog, ProviderCatalogActor, scoped_provider_catalog};

    let catalog_name = scoped_provider_catalog(scope, &peer_id);
    let Ok(Some(catalog_ref)) = mesh
        .lookup_actor::<ProviderCatalogActor>(catalog_name)
        .await
    else {
        return None;
    };
    if catalog_ref.id().peer_id() != Some(&peer_id) {
        return None;
    }
    match ask::<_, _, ProviderCatalogSnapshot, String>(
        mesh,
        &catalog_ref,
        &GetProviderCatalog,
        std::time::Duration::from_secs(10),
        std::time::Duration::from_secs(10),
    )
    .await
    {
        Ok(snapshot) => Some(snapshot),
        Err(e) => {
            log::warn!("GetProviderCatalog failed for '{peer_id}': {e}");
            None
        }
    }
}

/// The catalog of the node `node` (a node id), asked afresh. `None`: not a node id, or the
/// node does not answer.
pub(crate) async fn fresh_peer_catalog(
    mesh: &MeshHandle,
    node: &str,
) -> Option<ProviderCatalogSnapshot> {
    let peer_id = *querymt_remote::NodeId::parse(node).ok()?.as_peer_id();
    for scope in mesh.active_scopes() {
        if let Some(snapshot) = peer_catalog(mesh, &scope, peer_id).await {
            return Some(snapshot);
        }
    }
    None
}

/// The model list rows of a peer's catalog, under the peer's id and name. A recipe entry
/// is a recipe row, with one row more for each variant it lists, as a local recipe is listed;
/// its state, fit and support are what the peer sent. A peer that sends no recipe entries
/// gives plain model rows only.
pub(crate) fn entries_of_snapshot(
    snapshot: ProviderCatalogSnapshot,
    node_id: &str,
) -> Vec<ModelEntry> {
    let node_label = snapshot.node.node_label.clone();
    let mut rows = Vec::new();
    for m in snapshot.providers {
        let model = m.model.unwrap_or_else(|| "*".to_string());
        let provider = m.provider;
        let row =
            |id: String, model: String, label: String, recipe: Option<RecipeSummary>| ModelEntry {
                id,
                label,
                source: if recipe.is_some() {
                    RECIPE_SOURCE
                } else {
                    "catalog"
                }
                .to_string(),
                provider: provider.clone(),
                model,
                node_id: Some(node_id.to_string()),
                node_label: node_label.clone(),
                family: m.family.clone(),
                quant: m.quant.clone(),
                recipe,
                default_recipe: None,
                takes_recipes: false,
            };
        let Some(recipe) = m.recipe else {
            rows.push(row(
                format!("{provider}/{model}"),
                model.clone(),
                m.label.unwrap_or_else(|| {
                    if model == "*" {
                        format!("{provider} (all models)")
                    } else {
                        model.clone()
                    }
                }),
                None,
            ));
            continue;
        };
        let id = model.strip_prefix("recipe:").unwrap_or(&model).to_string();
        let summary = |variant: Option<&querymt_remote::PeerRecipeVariant>| RecipeSummary {
            id: id.clone(),
            title: recipe.title.clone(),
            status: recipe.status.clone(),
            origin: "peer".to_string(),
            fit: recipe.fit.clone(),
            fit_reason: recipe.fit_reason.clone(),
            state: if recipe.ready { "ready" } else { "missing" }.to_string(),
            size_bytes: None,
            caveat_count: 0,
            provider_type: recipe.provider_type.clone(),
            support: recipe.support.clone(),
            support_reason: recipe.support_reason.clone(),
            pin: None,
            model_file: String::new(),
            model_repo: String::new(),
            variant: variant.map(|v| RecipeVariantRef {
                id: v.id.clone(),
                name: v.name.clone(),
            }),
            download: None,
        };
        rows.push(row(
            format!("{provider}/{model}"),
            model.clone(),
            recipe.title.clone(),
            Some(summary(None)),
        ));
        for variant in &recipe.variants {
            let selector = format!("{model}@{}", variant.id);
            rows.push(row(
                format!("{provider}/{selector}"),
                selector,
                format!("{} ({})", recipe.title, variant.name),
                Some(summary(Some(variant))),
            ));
        }
    }
    rows
}

/// Shared remote enumerator used by UI + ACP.
pub(crate) async fn enumerate_remote_models(mesh: &MeshHandle) -> Vec<ModelEntry> {
    let mut all_remote = Vec::new();
    let mut seen_peers = std::collections::HashSet::new();

    for scope in mesh.active_scopes() {
        for peer_id in mesh.route_peer_ids() {
            if !seen_peers.insert(peer_id) {
                continue;
            }
            let Some(snapshot) = peer_catalog(mesh, &scope, peer_id).await else {
                continue;
            };
            let node_id = peer_id.to_string();
            log::debug!(
                "enumerate_remote_models: got {} models from node '{}' ({})",
                snapshot.providers.len(),
                snapshot.node.node_label.as_deref().unwrap_or("unknown"),
                node_id
            );
            all_remote.extend(entries_of_snapshot(snapshot, &node_id));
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

#[cfg(test)]
mod tests {
    use super::*;
    use querymt_remote::{
        PeerRecipe, PeerRecipeVariant, ProviderCatalogEntry, ProviderCatalogNodeInfo,
    };

    fn plain(model: &str) -> ProviderCatalogEntry {
        ProviderCatalogEntry {
            provider: "llama_cpp".into(),
            model: Some(model.into()),
            label: None,
            family: None,
            quant: None,
            recipe: None,
        }
    }

    fn snapshot(providers: Vec<ProviderCatalogEntry>) -> ProviderCatalogSnapshot {
        ProviderCatalogSnapshot {
            node: ProviderCatalogNodeInfo {
                node_id: "peer".into(),
                node_label: Some("workstation".into()),
                capabilities: vec![],
            },
            providers,
        }
    }

    #[test]
    fn a_peers_recipe_is_listed_with_its_variants_and_the_peers_state() {
        let mut entry = plain("recipe:qwen4");
        entry.recipe = Some(PeerRecipe {
            title: "Qwen 4".into(),
            status: "production".into(),
            provider_type: "llama_cpp".into(),
            variants: vec![PeerRecipeVariant {
                id: "fast".into(),
                name: "Fast".into(),
            }],
            ready: false,
            fit: "no".into(),
            fit_reason: Some("needs 48 GB".into()),
            support: "supported".into(),
            resolves_to: "hf:o/r:m.gguf".into(),
            ..Default::default()
        });
        let rows = entries_of_snapshot(snapshot(vec![plain("hf:o/r:m.gguf"), entry]), "peer");
        let ids: Vec<_> = rows.iter().map(|r| r.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "llama_cpp/hf:o/r:m.gguf",
                "llama_cpp/recipe:qwen4",
                "llama_cpp/recipe:qwen4@fast"
            ]
        );
        assert!(rows.iter().all(|r| r.node_id.as_deref() == Some("peer")));
        assert!(
            rows.iter()
                .all(|r| r.node_label.as_deref() == Some("workstation"))
        );
        let recipe = rows[1].recipe.as_ref().unwrap();
        assert_eq!(
            (recipe.state.as_str(), recipe.fit.as_str()),
            ("missing", "no")
        );
        assert_eq!(recipe.fit_reason.as_deref(), Some("needs 48 GB"));
        assert_eq!(rows[1].source, "recipe");
        assert_eq!(
            rows[2]
                .recipe
                .as_ref()
                .unwrap()
                .variant
                .as_ref()
                .unwrap()
                .id,
            "fast"
        );
        assert_eq!(rows[2].label, "Qwen 4 (Fast)");
        assert!(rows[0].recipe.is_none() && rows[0].source == "catalog");
    }

    #[test]
    fn an_older_peer_without_recipe_entries_lists_plain_models() {
        let rows = entries_of_snapshot(snapshot(vec![plain("hf:o/r:m.gguf")]), "peer");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].recipe.is_none());
    }
}
