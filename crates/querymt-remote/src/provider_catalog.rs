#[cfg(feature = "kameo-mesh")]
use crate::scope::{MeshScopeId, scoped_provider_host};
#[cfg(feature = "kameo-mesh")]
use kameo::Actor;
#[cfg(feature = "kameo-mesh")]
use kameo::message::{Context, Message};
use serde::{Deserialize, Serialize};
#[cfg(feature = "kameo-mesh")]
use std::sync::Arc;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderCatalogEntry {
    pub provider: String,
    pub model: Option<String>,
    pub label: Option<String>,
    pub family: Option<String>,
    pub quant: Option<String>,
    /// Set on the entry of a model recipe of the offering node. For such an
    /// entry `model` is `recipe:<id>`. Absent from the wire when `None`, and
    /// ignored by a node that predates it, which lists the entry as a model.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<PeerRecipe>,
}

/// What the offering node says about one of its recipes. State, fit and
/// support are the offering node's own. It carries no options, source or
/// document: the node that holds the recipe resolves it on each request.
#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerRecipe {
    pub title: String,
    /// `production`, `caveats` or `experimental`.
    pub status: String,
    /// The recipe's provider type (`provider.factory`).
    pub provider_type: String,
    /// The variants the recipe has, selectable as `recipe:<id>@<variant>`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub variants: Vec<PeerRecipeVariant>,
    /// The files of the recipe are in the offering node's cache.
    pub ready: bool,
    /// `yes`, `no` or `unknown`, for the offering node's machine.
    pub fit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit_reason: Option<String>,
    /// `supported`, `unsupported` or `unknown`: whether the provider accepts
    /// the recipe's options.
    pub support: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_reason: Option<String>,
    /// The first option of the recipe the provider does not accept. A node that
    /// predates it says so in `support_reason` only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_option: Option<String>,
    /// The model the recipe runs. A grant is judged by it, not by the recipe id.
    pub resolves_to: String,
    /// The context window the recipe sets, when it sets one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u32>,
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq, Eq)]
pub struct PeerRecipeVariant {
    pub id: String,
    pub name: String,
    /// As [`PeerRecipe::support`], for the variant's own options.
    pub support: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_reason: Option<String>,
    /// As [`PeerRecipe::unsupported_option`], for the variant's own options.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsupported_option: Option<String>,
}

/// The model name of a recipe in a catalog or a request starts with this.
pub const RECIPE_MODEL_PREFIX: &str = "recipe:";

/// The id and variant of the recipe `model` (`recipe:<id>[@<variant>]`) names;
/// `None` when it is not a recipe.
pub fn parse_recipe_model(model: &str) -> Option<(&str, Option<&str>)> {
    let selector = model.strip_prefix(RECIPE_MODEL_PREFIX)?;
    Some(match selector.split_once('@') {
        Some((id, variant)) => (id, Some(variant)),
        None => (selector, None),
    })
}

impl ProviderCatalogEntry {
    /// The model a grant is judged against: what a recipe resolves to, else
    /// the entry's own model.
    pub fn grant_model(&self) -> Option<&str> {
        match &self.recipe {
            Some(recipe) => Some(recipe.resolves_to.as_str()),
            None => self.model.as_deref(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderCatalogNodeInfo {
    pub node_id: String,
    pub node_label: Option<String>,
    pub capabilities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ProviderCatalogSnapshot {
    pub node: ProviderCatalogNodeInfo,
    pub providers: Vec<ProviderCatalogEntry>,
}

#[cfg(feature = "kameo-mesh")]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct GetProviderCatalog;

pub trait ProviderCatalogBackend: Send + Sync {
    fn snapshot(&self) -> ProviderCatalogSnapshot;
}

#[cfg(feature = "kameo-mesh")]
#[derive(Actor)]
pub struct ProviderCatalogActor {
    backend: Arc<dyn ProviderCatalogBackend>,
}

#[cfg(feature = "kameo-mesh")]
impl ProviderCatalogActor {
    pub fn new(backend: Arc<dyn ProviderCatalogBackend>) -> Self {
        Self { backend }
    }
}

#[cfg(feature = "kameo-mesh")]
impl Message<GetProviderCatalog> for ProviderCatalogActor {
    type Reply = Result<ProviderCatalogSnapshot, String>;

    async fn handle(
        &mut self,
        _msg: GetProviderCatalog,
        _ctx: &mut Context<Self, Self::Reply>,
    ) -> Self::Reply {
        Ok(self.backend.snapshot())
    }
}

#[cfg(feature = "kameo-mesh")]
impl kameo::remote::RemoteActor for ProviderCatalogActor {
    const REMOTE_ID: &'static str = "querymt::ProviderCatalogActor";
}

#[cfg(feature = "kameo-mesh")]
impl kameo::remote::RemoteMessage<GetProviderCatalog> for ProviderCatalogActor {
    const REMOTE_ID: &'static str = "querymt::GetProviderCatalog";
}

#[cfg(feature = "kameo-mesh")]
pub fn fallback_provider_host_catalog(
    scope: &MeshScopeId,
    peer_id: &(impl std::fmt::Display + ?Sized),
) -> String {
    scoped_provider_host(scope, peer_id)
}

#[cfg(all(test, feature = "kameo-mesh"))]
mod tests {
    use super::*;
    use kameo::actor::Spawn;

    struct StaticCatalogBackend {
        snapshot: ProviderCatalogSnapshot,
    }

    impl ProviderCatalogBackend for StaticCatalogBackend {
        fn snapshot(&self) -> ProviderCatalogSnapshot {
            self.snapshot.clone()
        }
    }

    fn sample_snapshot() -> ProviderCatalogSnapshot {
        ProviderCatalogSnapshot {
            node: ProviderCatalogNodeInfo {
                node_id: "12D3KooWcatalog".to_string(),
                node_label: Some("catalog-node".to_string()),
                capabilities: vec!["shell".to_string(), "filesystem".to_string()],
            },
            providers: vec![ProviderCatalogEntry {
                provider: "mock".to_string(),
                model: Some("mock-model".to_string()),
                label: Some("Mock Model".to_string()),
                family: Some("mock-family".to_string()),
                quant: Some("Q4_K_M".to_string()),
                recipe: None,
            }],
        }
    }

    #[tokio::test]
    async fn actor_returns_backend_snapshot() {
        let actor = ProviderCatalogActor::new(Arc::new(StaticCatalogBackend {
            snapshot: sample_snapshot(),
        }));
        let actor_ref = ProviderCatalogActor::spawn(actor);

        let snapshot = actor_ref
            .ask(GetProviderCatalog)
            .await
            .expect("actor message should succeed");

        assert_eq!(snapshot.node.node_id, "12D3KooWcatalog");
        assert_eq!(snapshot.providers.len(), 1);
        assert_eq!(snapshot.providers[0].model.as_deref(), Some("mock-model"));
        assert_eq!(snapshot.providers[0].label.as_deref(), Some("Mock Model"));
        assert_eq!(snapshot.providers[0].family.as_deref(), Some("mock-family"));
        assert_eq!(snapshot.providers[0].quant.as_deref(), Some("Q4_K_M"));
    }

    #[test]
    fn fallback_provider_host_catalog_matches_provider_host_scope_name() {
        let scope = MeshScopeId::lan_default();
        let name = fallback_provider_host_catalog(&scope, "peer-123");
        assert_eq!(name, "scope::lan::default::provider_host::peer::peer-123");
    }

    fn recipe_entry() -> ProviderCatalogEntry {
        ProviderCatalogEntry {
            provider: "llama_cpp".to_string(),
            model: Some("recipe:qwen4".to_string()),
            label: Some("Qwen 4".to_string()),
            family: None,
            quant: None,
            recipe: Some(PeerRecipe {
                title: "Qwen 4".into(),
                status: "production".into(),
                provider_type: "llama_cpp".into(),
                variants: vec![PeerRecipeVariant {
                    id: "fast".into(),
                    name: "Fast".into(),
                    support: "supported".into(),
                    support_reason: None,
                    unsupported_option: None,
                }],
                ready: true,
                fit: "no".into(),
                fit_reason: Some("needs 48 GB".into()),
                support: "supported".into(),
                support_reason: None,
                unsupported_option: None,
                resolves_to: "hf:o/r:m.gguf".into(),
                context_tokens: Some(65536),
            }),
        }
    }

    /// What a node that predates `recipe` reads and writes: the same entry without it.
    #[derive(Debug, Serialize, Deserialize, PartialEq)]
    struct OldEntry {
        provider: String,
        model: Option<String>,
        label: Option<String>,
        family: Option<String>,
        quant: Option<String>,
    }

    #[test]
    fn recipe_entry_round_trips_through_the_named_msgpack_codec() {
        let entry = recipe_entry();
        let bytes = rmp_serde::to_vec_named(&entry).unwrap();
        let decoded: ProviderCatalogEntry = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded, entry);
        assert_eq!(decoded.grant_model(), Some("hf:o/r:m.gguf"));
    }

    #[test]
    fn an_entry_encoded_without_the_key_decodes_with_no_recipe() {
        let old = OldEntry {
            provider: "p".into(),
            model: Some("m".into()),
            label: None,
            family: None,
            quant: None,
        };
        let bytes = rmp_serde::to_vec_named(&old).unwrap();
        let decoded: ProviderCatalogEntry = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(decoded.recipe, None);
        assert_eq!(decoded.grant_model(), Some("m"));
    }

    #[test]
    fn an_entry_without_a_recipe_does_not_write_the_key() {
        let mut entry = recipe_entry();
        entry.recipe = None;
        let value: serde_json::Value = serde_json::to_value(&entry).unwrap();
        assert!(value.get("recipe").is_none());
    }

    #[test]
    fn an_old_node_reads_a_new_entry_as_a_plain_model() {
        let bytes = rmp_serde::to_vec_named(&recipe_entry()).unwrap();
        let old: OldEntry = rmp_serde::from_slice(&bytes).unwrap();
        assert_eq!(old.model.as_deref(), Some("recipe:qwen4"));
    }

    #[test]
    fn snapshot_round_trips_rich_metadata() {
        let snapshot = sample_snapshot();
        let json = serde_json::to_string(&snapshot).expect("serialize snapshot");
        let decoded: ProviderCatalogSnapshot =
            serde_json::from_str(&json).expect("deserialize snapshot");

        assert_eq!(decoded, snapshot);
    }
}
