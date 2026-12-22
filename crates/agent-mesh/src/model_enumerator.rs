//! The models of the peers of a mesh, listed for the model registry.

use crate::MeshHandle;
use querymt_agent_kernel::extension::RemoteModelEnumerator;
use querymt_agent_protocol_types::models::{ModelEntry, RecipeSummary, RecipeVariantRef};
use querymt_remote::{PeerRecipe, ProviderCatalogEntry, ProviderCatalogSnapshot};

// ── Remote enumerator ─────────────────────────────────────────────────────────

/// `ModelEntry::source` of a peer's recipe row.
const RECIPE_SOURCE: &str = "recipe";

/// How long the catalog of one peer may take to arrive.
const PEER_CATALOG_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);

/// What the catalog actor `catalog` of `peer_id` offers this node, asked now, or `None` when it
/// does not answer.
async fn ask_catalog(
    mesh: &MeshHandle,
    catalog: &kameo::actor::RemoteActorRef<querymt_remote::ProviderCatalogActor>,
    peer_id: libp2p::PeerId,
) -> Option<ProviderCatalogSnapshot> {
    use querymt_remote::GetProviderCatalog;
    use querymt_remote::request_timeout::ask;

    if catalog.id().peer_id() != Some(&peer_id) {
        return None;
    }
    match ask::<_, _, ProviderCatalogSnapshot, String>(
        mesh,
        catalog,
        &GetProviderCatalog,
        PEER_CATALOG_TIMEOUT,
        PEER_CATALOG_TIMEOUT,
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

/// The catalog of `node`, asked afresh. `None`: the node does not answer. The scope of the best
/// route is tried first and no lookup is repeated, so that a caller with a deadline of its own
/// does not spend it on a scope the node is not in.
pub(crate) async fn fresh_peer_catalog(
    mesh: &MeshHandle,
    node: &querymt_remote::NodeId,
) -> Option<ProviderCatalogSnapshot> {
    use querymt_remote::{ProviderCatalogActor, scoped_provider_catalog};

    let peer_id = *node.as_peer_id();
    let asked = async {
        for scope in crate::handle::remote_nodes::peer_scopes(mesh, &peer_id) {
            let name = scoped_provider_catalog(&scope, &peer_id);
            if let Ok(Some(catalog)) = mesh
                .lookup_actor_no_retry::<ProviderCatalogActor>(name)
                .await
                && let Some(snapshot) = ask_catalog(mesh, &catalog, peer_id).await
            {
                return Some(snapshot);
            }
        }
        None
    };
    tokio::time::timeout(PEER_CATALOG_TIMEOUT, asked)
        .await
        .ok()
        .flatten()
}

/// The most variants of one peer recipe that are listed, and the longest text of a recipe entry.
/// Every variant row repeats the recipe's fields, so without a limit a peer's message grows with
/// their product.
const MAX_PEER_RECIPE_VARIANTS: usize = 64;
const MAX_PEER_RECIPE_TEXT_CHARS: usize = 256;

/// Whether `text` is longer than a recipe entry's text may be.
fn too_long(text: &str) -> bool {
    text.chars().nth(MAX_PEER_RECIPE_TEXT_CHARS).is_some()
}

fn shorten(text: &mut String) {
    if let Some((end, _)) = text.char_indices().nth(MAX_PEER_RECIPE_TEXT_CHARS) {
        text.truncate(end);
    }
}

/// Bounds what the rows of `entry`, a recipe, repeat. Text is shortened; a name that selects
/// something cannot be, so a variant with one that is too long is left out.
fn bound_recipe(entry: &mut ProviderCatalogEntry, recipe: &mut PeerRecipe, node_id: &str) {
    for text in [
        &mut recipe.title,
        &mut recipe.status,
        &mut recipe.provider_type,
        &mut recipe.fit,
        &mut recipe.support,
    ] {
        shorten(text);
    }
    for text in [
        &mut recipe.fit_reason,
        &mut recipe.support_reason,
        &mut entry.family,
        &mut entry.quant,
    ] {
        text.iter_mut().for_each(shorten);
    }
    let listed = recipe.variants.len();
    recipe.variants.retain(|variant| !too_long(&variant.id));
    recipe.variants.truncate(MAX_PEER_RECIPE_VARIANTS);
    if recipe.variants.len() < listed {
        log::warn!(
            "node '{node_id}' lists {listed} variants of a recipe; showing {}",
            recipe.variants.len()
        );
    }
    for variant in &mut recipe.variants {
        shorten(&mut variant.name);
        shorten(&mut variant.support);
        variant.support_reason.iter_mut().for_each(shorten);
    }
}

/// The model list rows of a peer's catalog, under the peer's id and name. A recipe entry
/// is a recipe row, with one row more for each variant it lists, as a local recipe is listed;
/// its state, fit and support are what the peer sent. A peer that sends no recipe entries
/// gives plain model rows only.
pub(crate) fn entries_of_snapshot(
    snapshot: ProviderCatalogSnapshot,
    node_id: &str,
) -> Vec<ModelEntry> {
    let mut node_label = snapshot.node.node_label;
    node_label.iter_mut().for_each(shorten);
    let mut rows = Vec::new();
    for mut m in snapshot.providers {
        let mut recipe = m.recipe.take();
        if let Some(recipe) = &mut recipe {
            if too_long(&m.provider) || m.model.as_deref().is_some_and(too_long) {
                log::warn!("node '{node_id}' lists a recipe whose name is too long; left out");
                continue;
            }
            bound_recipe(&mut m, recipe, node_id);
        }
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
        let Some(recipe) = recipe else {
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
        let id = querymt_remote::parse_recipe_model(&model)
            .map_or(model.as_str(), |(id, _)| id)
            .to_string();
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
            support: variant.map_or(&recipe.support, |v| &v.support).clone(),
            support_reason: variant
                .map_or(&recipe.support_reason, |v| &v.support_reason)
                .clone(),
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
            let name = querymt_remote::scoped_provider_catalog(&scope, &peer_id);
            let Ok(Some(catalog)) = mesh
                .lookup_actor::<querymt_remote::ProviderCatalogActor>(name)
                .await
            else {
                continue;
            };
            let Some(snapshot) = ask_catalog(mesh, &catalog, peer_id).await else {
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
    use querymt_remote::{PeerRecipeVariant, ProviderCatalogNodeInfo};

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
                support: "unsupported".into(),
                support_reason: Some("dspark_window".into()),
                unsupported_option: Some("dspark_window".into()),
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
        assert_eq!(recipe.support, "supported");
        let variant = rows[2].recipe.as_ref().unwrap();
        assert_eq!(variant.support, "unsupported");
        assert_eq!(variant.support_reason.as_deref(), Some("dspark_window"));
        assert!(rows[0].recipe.is_none() && rows[0].source == "catalog");
    }

    #[test]
    fn a_peers_recipe_text_and_variants_are_bounded() {
        let mut entry = plain("recipe:big");
        entry.recipe = Some(PeerRecipe {
            title: "\u{e9}".repeat(MAX_PEER_RECIPE_TEXT_CHARS + 10),
            fit_reason: Some("x".repeat(MAX_PEER_RECIPE_TEXT_CHARS + 10)),
            variants: (0..MAX_PEER_RECIPE_VARIANTS + 10)
                .map(|i| PeerRecipeVariant {
                    id: format!("v{i}"),
                    ..Default::default()
                })
                .collect(),
            ..Default::default()
        });
        let rows = entries_of_snapshot(snapshot(vec![entry]), "peer-b");
        assert_eq!(rows.len(), 1 + MAX_PEER_RECIPE_VARIANTS);
        let recipe = rows[0].recipe.as_ref().unwrap();
        for text in [&recipe.title, recipe.fit_reason.as_ref().unwrap()] {
            assert_eq!(text.chars().count(), MAX_PEER_RECIPE_TEXT_CHARS);
        }
    }

    #[test]
    fn an_older_peer_without_recipe_entries_lists_plain_models() {
        let rows = entries_of_snapshot(snapshot(vec![plain("hf:o/r:m.gguf")]), "peer");
        assert_eq!(rows.len(), 1);
        assert!(rows[0].recipe.is_none());
    }
}
