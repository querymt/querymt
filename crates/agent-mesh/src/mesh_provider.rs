//! The mesh's half of the provider build: the state of the mesh that a
//! `SessionProvider` shares with its clones, the [`ProviderRoute`] port that
//! reads it (design D6), and the remote contract of a `ProviderSnapshot`.

use crate::{MeshHandle, NodeId};
use async_trait::async_trait;
use querymt::error::LLMError;
use querymt_agent_kernel::extension::ProviderRoute;
use querymt_agent_kernel::session::error::{SessionError, SessionResult};
use querymt_agent_kernel::session::provider::{ProviderRequest, ProviderSnapshot, SessionProvider};
use querymt_agent_services::model_heuristics::OutputCaps;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use tokio::sync::watch;

/// Keep accepting the documented node selector on existing requests and rows.
pub(crate) const LOCAL_PROVIDER_NODE: &str = "local";

/// The mesh state of a provider: the handle, when this node participates in a
/// mesh, and whether a provider missing locally may be looked up on it.
///
/// A watch lets deferred peer work wake when the mesh becomes available.
pub(crate) struct MeshState {
    pub(crate) mesh: watch::Sender<Option<Arc<MeshHandle>>>,
    /// Whether to scan the mesh when a provider is missing locally and
    /// `provider_node_id` is not explicitly set. Defaults to false.
    allow_fallback: AtomicBool,
}

impl Default for MeshState {
    fn default() -> Self {
        Self {
            mesh: watch::Sender::new(None),
            allow_fallback: AtomicBool::new(false),
        }
    }
}

impl MeshState {
    /// The mesh handle, when this node participates in a mesh now.
    pub(crate) fn handle(&self) -> Option<Arc<MeshHandle>> {
        self.mesh.borrow().clone()
    }
}

/// The mesh as the provider of the [`ProviderRoute`] port.
struct MeshRoute {
    state: Arc<MeshState>,
}

pub trait SessionProviderMeshExt {
    /// Attach a mesh handle at construction time (consuming builder).
    ///
    /// Use this when the mesh is available before the `SessionProvider` is
    /// wrapped in an `Arc`. For late injection (mesh bootstrapped after
    /// `Arc<SessionProvider>` is shared), use `set_mesh` instead.
    fn with_mesh(self, mesh: Option<MeshHandle>) -> Self
    where
        Self: Sized;
    /// Inject or replace the mesh handle after construction.
    ///
    /// Called by `AgentHandle::set_mesh` so that sessions created by a
    /// `RemoteNodeManager` (which holds `Arc<KernelContext>` with this provider)
    /// can route LLM calls through the mesh even though the mesh was bootstrapped
    /// after the config was built.
    fn set_mesh(&self, mesh: Option<MeshHandle>);
    /// Enable/disable automatic mesh fallback when `provider_node_id` is not set.
    ///
    /// When disabled (default), `provider_node_id = None` means local-only lookup.
    /// When enabled, unresolved providers may be discovered on mesh peers.
    fn set_mesh_fallback(&self, enabled: bool);
    /// Attach mesh fallback policy at construction time (consuming builder).
    fn with_mesh_fallback(self, enabled: bool) -> Self
    where
        Self: Sized;
}

impl SessionProviderMeshExt for SessionProvider {
    fn with_mesh(self, mesh: Option<MeshHandle>) -> Self {
        self.set_mesh(mesh);
        self
    }

    fn set_mesh(&self, mesh: Option<MeshHandle>) {
        self.mesh_state().mesh.send_replace(mesh.map(Arc::new));
    }

    fn set_mesh_fallback(&self, enabled: bool) {
        self.mesh_state()
            .allow_fallback
            .store(enabled, Ordering::Relaxed);
    }

    fn with_mesh_fallback(self, enabled: bool) -> Self {
        self.set_mesh_fallback(enabled);
        self
    }
}

pub(crate) trait SessionProviderMeshInternalExt {
    /// The mesh state shared by this provider and its clones. The first call
    /// installs the mesh's [`ProviderRoute`].
    fn mesh_state(&self) -> Arc<MeshState>;
}

impl SessionProviderMeshInternalExt for SessionProvider {
    fn mesh_state(&self) -> Arc<MeshState> {
        self.extension_state(|| {
            let state = Arc::new(MeshState::default());
            self.set_provider_route(Arc::new(MeshRoute {
                state: state.clone(),
            }));
            state
        })
    }
}

/// The request's parameters with the session the provider host serves it for.
fn remote_params(req: &ProviderRequest<'_>) -> Option<serde_json::Value> {
    req.params
        .cloned()
        .map(|mut p| {
            if let Some(obj) = p.as_object_mut() {
                obj.insert(
                    "_remote_session_id".to_string(),
                    serde_json::Value::String(req.session_id.to_string()),
                );
            }
            p
        })
        .or_else(|| Some(serde_json::json!({"_remote_session_id": req.session_id})))
}

#[async_trait]
impl ProviderRoute for MeshRoute {
    fn is_local_node(&self, node: Option<&str>) -> bool {
        node.is_some_and(|node| {
            node == LOCAL_PROVIDER_NODE
                || self
                    .state
                    .mesh
                    .borrow()
                    .as_deref()
                    .is_some_and(|mesh| mesh.peer_id().to_string() == node)
        })
    }

    fn has_mesh(&self) -> bool {
        self.state.mesh.borrow().is_some()
    }

    async fn build_on_node(
        &self,
        req: &ProviderRequest<'_>,
    ) -> Option<SessionResult<ProviderSnapshot>> {
        let node_id = req.provider_node_id?;
        let mesh = self.state.mesh.borrow().clone();
        let Some(mesh) = mesh else {
            return Some(Err(SessionError::InvalidOperation(format!(
                "provider_node_id='{}' specified but no mesh handle available",
                node_id
            ))));
        };
        let node_id = match NodeId::parse(node_id) {
            Ok(node_id) => node_id,
            Err(error) => return Some(Err(SessionError::InvalidOperation(error))),
        };
        log::debug!(
            "build_provider: routing {}/{} to mesh node '{}'",
            req.provider_name,
            req.model,
            node_id
        );
        // Only this peer's own turn carries its pass, and only to the node it names.
        let pass = req
            .route_extras
            .as_ref()
            .and_then(|extras| extras.get::<querymt_remote::ModelPass>())
            .cloned();
        Some(
            ProviderSnapshot::remote(
                querymt_remote::MeshChatProvider::from_node_id(
                    &mesh,
                    &node_id,
                    req.provider_name,
                    req.model,
                )
                .with_params(remote_params(req))
                .with_pass(pass),
            )
            .await,
        )
    }

    async fn check_peer_recipe(
        &self,
        node: &str,
        provider: &str,
        model: &str,
    ) -> Result<(), querymt_agent_kernel::error::AgentError> {
        let mesh = self.state.mesh.borrow().clone();
        check_peer_recipe(mesh.as_deref(), node, provider, model).await
    }

    async fn fallback(
        &self,
        req: &ProviderRequest<'_>,
        _local_error: &LLMError,
    ) -> Option<SessionResult<ProviderSnapshot>> {
        if !self.state.allow_fallback.load(Ordering::Relaxed) {
            return None;
        }
        let mesh = self.state.mesh.borrow().clone()?;
        log::debug!(
            "build_provider: provider '{}' not found locally, searching mesh",
            req.provider_name
        );
        let node_id =
            querymt_remote::find_provider_on_mesh(&mesh, req.provider_name, req.model).await?;
        log::info!(
            "build_provider: found '{}' on mesh peer '{}', using MeshChatProvider",
            req.provider_name,
            node_id
        );
        Some(
            ProviderSnapshot::remote(
                querymt_remote::MeshChatProvider::from_node_id(
                    &mesh,
                    &node_id,
                    req.provider_name,
                    req.model,
                )
                .with_params(remote_params(req)),
            )
            .await,
        )
    }

    async fn stored_principal(
        &self,
        host: &str,
        peer: &str,
    ) -> Result<
        std::sync::Arc<dyn querymt_agent_kernel::extension::TurnPrincipal>,
        querymt_agent_kernel::error::AgentError,
    > {
        let mesh = self.state.handle();
        crate::peer_turn::stored_principal(host, peer, mesh.as_deref()).await
    }

    async fn release_session_streams(&self, session_id: &str) {
        if let Some(mesh) = self.state.handle() {
            querymt_remote::release_session_stream_receivers(&mesh, session_id).await;
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ProviderQuotaInputs {
    initial_max_tokens: Option<u32>,
    options: querymt::chat::GenerationOptionSupport,
    /// The window the built provider reports.
    context_window: Option<std::num::NonZeroU64>,
    context_fallback: Option<usize>,
    system_tokens: usize,
}

impl ProviderQuotaInputs {
    pub(crate) fn estimate(
        self,
        provider: &str,
        model: &str,
        call: &querymt::chat::ChatCall<'_>,
    ) -> querymt_remote::peer_access::quota::QuotaEstimate {
        let output_cap = self
            .options
            .retain_supported(call.options)
            .max_tokens
            .or(self.initial_max_tokens);
        querymt_remote::peer_access::quota::QuotaEstimate::for_chat(
            provider,
            model,
            call,
            output_cap,
            self.context_window,
            self.context_fallback,
            self.system_tokens,
        )
    }
}

pub(crate) trait ProviderSnapshotMeshInternalExt {
    fn quota_inputs(&self, context_fallback: Option<usize>) -> ProviderQuotaInputs;
    async fn remote(provider: querymt_remote::MeshChatProvider) -> SessionResult<Self>
    where
        Self: Sized;
    fn from_remote_contract(
        provider: Arc<dyn querymt::LLMProvider>,
        info: &querymt_remote::ProviderContractInfo,
    ) -> Self
    where
        Self: Sized;
    fn contract_info(&self) -> querymt_remote::ProviderContractInfo;
}

impl ProviderSnapshotMeshInternalExt for ProviderSnapshot {
    fn quota_inputs(&self, context_fallback: Option<usize>) -> ProviderQuotaInputs {
        let capabilities = self.provider.capabilities();
        let system = self
            .system_prompt
            .as_ref()
            .map(|system| serde_json::json!({ "system": system }));
        ProviderQuotaInputs {
            initial_max_tokens: self.output_caps.map(|caps| caps.initial),
            options: capabilities.options,
            context_window: capabilities.context_window,
            context_fallback,
            system_tokens: querymt_remote::provider_backend::configured_system_tokens(
                system.as_ref(),
            ),
        }
    }

    async fn remote(provider: querymt_remote::MeshChatProvider) -> SessionResult<Self> {
        let info = provider.negotiate_contract().await?;
        Ok(Self::from_remote_contract(Arc::new(provider), &info))
    }

    fn from_remote_contract(
        provider: Arc<dyn querymt::LLMProvider>,
        info: &querymt_remote::ProviderContractInfo,
    ) -> Self {
        Self {
            provider,
            settings: Default::default(),
            output_caps: info
                .generation
                .initial_max_tokens
                .zip(info.generation.output_ceiling)
                .map(|(initial, ceiling)| OutputCaps { initial, ceiling }),
            reasoning_effort: info.generation.reasoning_effort,
            system_prompt: None,
        }
    }

    fn contract_info(&self) -> querymt_remote::ProviderContractInfo {
        querymt_remote::ProviderContractInfo {
            item_aware_chat_version: Some(querymt_remote::ITEM_AWARE_CHAT_CONTRACT_VERSION),
            protocol_version: Some(querymt_remote::provider_protocol::MESH_PROTOCOL_VERSION),
            capabilities: self.provider.capabilities(),
            generation: querymt_remote::provider_protocol::ProviderGenerationProfile {
                initial_max_tokens: self.output_caps.map(|caps| caps.initial),
                output_ceiling: self.output_caps.map(|caps| caps.ceiling),
                reasoning_effort: self.reasoning_effort,
            },
            charged_peer: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use querymt::LLMParams;
    use querymt::plugin::host::PluginRegistry;
    use querymt_agent_kernel::session::provider::fixtures::{InvalidConfigFactory, MockProvider};

    fn snapshot_of(provider: MockProvider) -> ProviderSnapshot {
        ProviderSnapshot {
            provider: Arc::new(provider),
            settings: Default::default(),
            output_caps: None,
            reasoning_effort: None,
            system_prompt: None,
        }
    }

    #[test]
    fn quota_inputs_read_the_reported_window() {
        use querymt::chat::{ChatCall, ChatMessage};
        let messages = [ChatMessage::user().text("a".repeat(24_000)).build()];
        let call = ChatCall::new(&messages);
        // The provider name is an alias: only the reported window counts.
        for provider_name in ["llama_cpp", "my-local-alias"] {
            let snapshot = snapshot_of(MockProvider::new().with_context_window(8_192));
            let estimate = snapshot
                .quota_inputs(None)
                .estimate(provider_name, "model", &call);
            assert!(estimate.prompt_tokens > 5_000);
            assert_eq!(estimate.reserved_tokens, 8_192, "{provider_name}");
        }
    }

    #[test]
    fn remote_llama_cpp_window_reaches_the_client() {
        let host = snapshot_of(MockProvider::new().with_context_window(24_576));

        // The contract crosses the mesh as JSON.
        let wire = serde_json::to_string(&host.contract_info()).unwrap();
        let contract: querymt_remote::ProviderContractInfo = serde_json::from_str(&wire).unwrap();

        // The client-side provider reports the negotiated contract's
        // capabilities, which the run copies onto its profile.
        let profile = querymt_agent_kernel::middleware::ModelProfile {
            capabilities: contract.capabilities,
            ..Default::default()
        };
        assert_eq!(
            profile.context_window("llama_cpp", "local-model"),
            std::num::NonZeroU64::new(24_576)
        );
    }

    #[test]
    fn peer_without_the_window_falls_back_to_the_catalog() {
        // A contract from a peer built before the field existed.
        let wire = r#"{"capabilities":{"streaming":true}}"#;
        let contract: querymt_remote::ProviderContractInfo = serde_json::from_str(wire).unwrap();
        assert_eq!(contract.capabilities.context_window, None);

        // No window on the contract: the catalog's limit is the window.
        let window = querymt_agent_kernel::middleware::state::first_known_window(
            contract.capabilities.context_window,
            || Some(200_000),
        );
        assert_eq!(window, std::num::NonZeroU64::new(200_000));
    }

    #[test]
    fn remote_snapshot_preserves_host_resolved_caps_and_effort() {
        for caps in [
            OutputCaps {
                initial: 32_000,
                ceiling: 128_000,
            },
            OutputCaps {
                initial: 20_000,
                ceiling: 20_000,
            },
        ] {
            let host = ProviderSnapshot {
                provider: Arc::new(MockProvider::new()),
                settings: Default::default(),
                output_caps: Some(caps),
                reasoning_effort: Some(querymt::chat::ReasoningEffort::High),
                system_prompt: None,
            };
            assert_eq!(
                host.quota_inputs(None).initial_max_tokens,
                Some(caps.initial)
            );
            let contract = host.contract_info();
            let remote = ProviderSnapshot::from_remote_contract(host.provider.clone(), &contract);
            assert_eq!(remote.output_caps, Some(caps));
            assert_eq!(remote.reasoning_effort, host.reasoning_effort);
            assert_eq!(contract.capabilities, host.provider.capabilities());
        }
    }

    #[tokio::test]
    async fn explicit_owner_node_uses_local_factory_not_mesh() {
        use querymt_agent_kernel::session::sqlite_storage::SqliteStorage;
        let mesh = crate::test_helpers::fixtures::get_test_mesh().await;
        let registry = Arc::new(PluginRegistry::empty());
        registry.register_static(Arc::new(InvalidConfigFactory));
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let provider =
            SessionProvider::new(registry, storage, LLMParams::new()).with_mesh(Some(mesh.clone()));
        let local_node = mesh.peer_id().to_string();
        let result = provider
            .build_provider(
                ProviderRequest::new("invalid-config", "test-model")
                    .with_provider_node_id(Some(&local_node)),
            )
            .await;
        assert!(matches!(
            result,
            Err(SessionError::ProviderError(LLMError::InvalidRequest(_)))
        ));
        let other_node = libp2p::identity::Keypair::generate_ed25519()
            .public()
            .to_peer_id()
            .to_string();
        let remote_error = provider
            .build_provider(
                ProviderRequest::new("invalid-config", "test-model")
                    .with_provider_node_id(Some(&other_node)),
            )
            .await
            .err()
            .expect("an unavailable remote host fails during negotiation");
        assert!(
            remote_error.to_string().contains("provider_host::"),
            "a different node must use mesh negotiation, not the local factory: {remote_error}"
        );
    }
}

/// A recipe selection refused, with the node named in the message and the data.
fn recipe_rejection(
    code: &str,
    message: String,
    mut data: serde_json::Value,
    node: &str,
    node_label: Option<&str>,
) -> querymt_agent_kernel::error::AgentError {
    data["error"] = code.into();
    data["node"] = node.into();
    if let Some(label) = node_label {
        data["node_label"] = label.into();
    }
    querymt_agent_kernel::error::AgentError::ModelSelectionRejected { message, data }
}

/// Whether `node` offers this node the recipe `model` on `provider` as one that can run now.
/// The node's catalog is asked afresh.
pub(crate) async fn check_peer_recipe(
    mesh: Option<&querymt_remote::MeshHandle>,
    node: &str,
    provider: &str,
    model: &str,
) -> Result<(), querymt_agent_kernel::error::AgentError> {
    let snapshot = match (mesh, NodeId::parse(node)) {
        (Some(mesh), Ok(id)) => crate::model_enumerator::fresh_peer_catalog(mesh, &id).await,
        _ => None,
    };
    match snapshot {
        Some(snapshot) => check_recipe_entry(&snapshot, node, provider, model),
        None => Err(recipe_rejection(
            "node_unreachable",
            format!("node `{node}` did not answer; its recipe `{model}` cannot be checked"),
            serde_json::json!({"recipe": model.strip_prefix("recipe:").unwrap_or(model)}),
            node,
            None,
        )),
    }
}

/// Whether [`check_peer_recipe`] refused a recipe this node does not see. Another node, with
/// another grant, may see it. The other refusals are about the recipe itself and hold for
/// every node.
pub(crate) fn recipe_not_seen(error: &querymt_agent_kernel::error::AgentError) -> bool {
    use querymt_agent_kernel::error::AgentError::ModelSelectionRejected;
    match error {
        ModelSelectionRejected { data, .. } => matches!(
            data["error"].as_str(),
            Some("node_unreachable" | "recipe_unknown")
        ),
        _ => true,
    }
}

/// The recipe that `model` (`recipe:<id>[@<variant>]`) names on `provider`, in the catalog
/// `snapshot`. The variant is not looked at. `None` too for a plain model entry of that name,
/// which a node that predates peer recipes may list.
pub(crate) fn recipe_entry<'s>(
    snapshot: &'s querymt_remote::ProviderCatalogSnapshot,
    provider: &str,
    model: &str,
) -> Option<&'s querymt_remote::PeerRecipe> {
    let (id, _) = querymt_remote::parse_recipe_model(model)?;
    snapshot.providers.iter().find_map(|entry| {
        let (listed, _) = querymt_remote::parse_recipe_model(entry.model.as_deref()?)?;
        (entry.provider == provider && listed == id)
            .then_some(entry.recipe.as_ref())
            .flatten()
    })
}

/// Whether the catalog `snapshot` of `node` offers the recipe `model` (`recipe:<id>[@<variant>]`)
/// on `provider` as one that can run now. The peer's entry decides: nothing is computed here.
pub(crate) fn check_recipe_entry(
    snapshot: &querymt_remote::ProviderCatalogSnapshot,
    node: &str,
    provider: &str,
    model: &str,
) -> Result<(), querymt_agent_kernel::error::AgentError> {
    let (id, variant) = querymt_remote::parse_recipe_model(model).unwrap_or((model, None));
    let label = snapshot.node.node_label.as_deref();
    let name = label.unwrap_or(node);
    let reject = |code: &str, message: String, data: serde_json::Value| {
        recipe_rejection(code, message, data, node, label)
    };
    let Some(recipe) = recipe_entry(snapshot, provider, model) else {
        return Err(reject(
            "recipe_unknown",
            format!("no recipe with the id `{id}` on {name}"),
            serde_json::json!({"recipe": id}),
        ));
    };
    let found = variant.and_then(|variant| recipe.variants.iter().find(|v| v.id == variant));
    if let Some(variant) = variant
        && found.is_none()
    {
        let variants: Vec<_> = recipe.variants.iter().map(|v| v.id.clone()).collect();
        return Err(reject(
            "recipe_variant_unknown",
            format!("recipe `{id}` on {name} has no variant `{variant}`"),
            serde_json::json!({"recipe": id, "variants": variants}),
        ));
    }
    // A variant is judged by its own options, which may differ in what the provider supports.
    let (support, reason, option) = found.map_or(
        (
            &recipe.support,
            &recipe.support_reason,
            &recipe.unsupported_option,
        ),
        |v| (&v.support, &v.support_reason, &v.unsupported_option),
    );
    if support == "unsupported" {
        let reason = reason.as_deref().unwrap_or_default();
        let mut data = serde_json::json!({"recipe": id});
        // A peer that predates the field names the option in its reason only.
        if let Some(option) = option {
            data["option"] = option.as_str().into();
        }
        return Err(reject(
            "recipe_not_supported",
            format!("the provider on {name} does not support recipe `{id}`: {reason}"),
            data,
        ));
    }
    if !recipe.ready {
        return Err(reject(
            "recipe_not_downloaded",
            format!("the files of recipe `{id}` are not downloaded on {name}"),
            serde_json::json!({"recipe": id}),
        ));
    }
    Ok(())
}

#[cfg(test)]
mod peer_recipe_tests {
    use super::*;
    use querymt_remote::{
        PeerRecipe, PeerRecipeVariant, ProviderCatalogEntry, ProviderCatalogNodeInfo,
        ProviderCatalogSnapshot,
    };

    const REASON: &str = "this provider has no option `dspark_window`";

    fn snapshot(ready: bool, support: &str) -> ProviderCatalogSnapshot {
        ProviderCatalogSnapshot {
            node: ProviderCatalogNodeInfo {
                node_id: "n".into(),
                node_label: Some("workstation".into()),
                capabilities: vec![],
            },
            providers: vec![ProviderCatalogEntry {
                provider: "llama_cpp".into(),
                model: Some("recipe:r".into()),
                label: None,
                family: None,
                quant: None,
                recipe: Some(PeerRecipe {
                    title: "R".into(),
                    ready,
                    support: support.into(),
                    support_reason: (support == "unsupported").then(|| REASON.into()),
                    unsupported_option: (support == "unsupported").then(|| "dspark_window".into()),
                    variants: vec![PeerRecipeVariant {
                        id: "fast".into(),
                        name: "Fast".into(),
                        support: support.into(),
                        support_reason: (support == "unsupported").then(|| REASON.into()),
                        unsupported_option: (support == "unsupported")
                            .then(|| "dspark_window".into()),
                    }],
                    ..Default::default()
                }),
            }],
        }
    }

    fn data(result: Result<(), querymt_agent_kernel::error::AgentError>) -> serde_json::Value {
        match result {
            Err(querymt_agent_kernel::error::AgentError::ModelSelectionRejected {
                data, ..
            }) => data,
            other => panic!("expected a rejection, got {other:?}"),
        }
    }

    #[test]
    fn a_ready_recipe_and_its_variant_are_accepted() {
        let s = snapshot(true, "supported");
        check_recipe_entry(&s, "n", "llama_cpp", "recipe:r").unwrap();
        check_recipe_entry(&s, "n", "llama_cpp", "recipe:r@fast").unwrap();
    }

    /// What decides whether a prompter gets a pass: the recipe is listed for it, whatever its
    /// state and variant.
    #[test]
    fn a_recipe_is_found_by_provider_and_id() {
        let mut s = snapshot(false, "unsupported");
        for model in ["recipe:r", "recipe:r@fast", "recipe:r@gone"] {
            assert!(recipe_entry(&s, "llama_cpp", model).is_some(), "{model}");
        }
        assert!(recipe_entry(&s, "other", "recipe:r").is_none());
        assert!(recipe_entry(&s, "llama_cpp", "recipe:q").is_none());
        assert!(recipe_entry(&s, "llama_cpp", "r").is_none(), "not a recipe");
        // A node without peer recipes may list a model of that name.
        s.providers[0].recipe = None;
        assert!(recipe_entry(&s, "llama_cpp", "recipe:r").is_none());
    }

    /// Another node may see a recipe this one does not; what is wrong with a recipe that is
    /// seen holds for both.
    #[test]
    fn only_a_recipe_that_is_not_seen_is_left_to_another_node() {
        let ready = snapshot(true, "supported");
        let refused = |s: &ProviderCatalogSnapshot, model: &str| {
            check_recipe_entry(s, "n", "llama_cpp", model).unwrap_err()
        };
        assert!(recipe_not_seen(&refused(&ready, "recipe:gone")));
        assert!(!recipe_not_seen(&refused(&ready, "recipe:r@slow")));
        assert!(!recipe_not_seen(&refused(
            &snapshot(false, "supported"),
            "recipe:r"
        )));
        assert!(!recipe_not_seen(&refused(
            &snapshot(true, "unsupported"),
            "recipe:r"
        )));
    }

    #[tokio::test]
    async fn a_node_that_cannot_be_asked_is_not_seen() {
        let error = check_peer_recipe(None, "n", "llama_cpp", "recipe:r")
            .await
            .unwrap_err();
        assert!(recipe_not_seen(&error));
        assert_eq!(data(Err(error))["error"], "node_unreachable");
    }

    #[test]
    fn a_recipe_that_is_not_ready_on_the_peer_names_the_peer() {
        let d = data(check_recipe_entry(
            &snapshot(false, "supported"),
            "n",
            "llama_cpp",
            "recipe:r",
        ));
        assert_eq!(d["error"], "recipe_not_downloaded");
        assert_eq!(d["node"], "n");
        assert_eq!(d["node_label"], "workstation");
    }

    #[test]
    fn a_recipe_the_peer_no_longer_has_is_unknown_there() {
        let s = snapshot(true, "supported");
        let d = data(check_recipe_entry(&s, "n", "llama_cpp", "recipe:gone"));
        assert_eq!(d["error"], "recipe_unknown");
        assert_eq!(d["recipe"], "gone");
        assert_eq!(d["node"], "n");
        // Under another provider it is another entry.
        assert_eq!(
            data(check_recipe_entry(&s, "n", "other", "recipe:r"))["error"],
            "recipe_unknown"
        );
    }

    #[test]
    fn a_variant_the_peer_lacks_and_an_unsupported_recipe_are_refused() {
        let d = data(check_recipe_entry(
            &snapshot(true, "supported"),
            "n",
            "llama_cpp",
            "recipe:r@slow",
        ));
        assert_eq!(d["error"], "recipe_variant_unknown");
        assert_eq!(d["variants"], serde_json::json!(["fast"]));
        let d = data(check_recipe_entry(
            &snapshot(true, "unsupported"),
            "n",
            "llama_cpp",
            "recipe:r",
        ));
        assert_eq!(d["error"], "recipe_not_supported");
        assert_eq!(d["option"], "dspark_window");
    }

    #[test]
    fn a_variant_is_judged_by_its_own_support() {
        let mut only_base = snapshot(true, "supported");
        let variant = &mut only_base.providers[0].recipe.as_mut().unwrap().variants[0];
        variant.support = "unsupported".into();
        variant.unsupported_option = Some("speculative".into());
        assert!(check_recipe_entry(&only_base, "n", "llama_cpp", "recipe:r").is_ok());
        let d = data(check_recipe_entry(
            &only_base,
            "n",
            "llama_cpp",
            "recipe:r@fast",
        ));
        assert_eq!(d["error"], "recipe_not_supported");
        assert_eq!(d["option"], "speculative");

        let mut only_variant = snapshot(true, "unsupported");
        only_variant.providers[0].recipe.as_mut().unwrap().variants[0].support = "supported".into();
        assert!(check_recipe_entry(&only_variant, "n", "llama_cpp", "recipe:r@fast").is_ok());
    }
}
