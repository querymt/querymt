use crate::error::AgentError;
use async_trait::async_trait;
use querymt::LLMParams;
use querymt::plugin::host::PluginRegistry;
use std::sync::Arc;

/// A model id that a client asked for, split as the kernel splits it.
#[derive(Clone)]
#[non_exhaustive]
pub struct ModelSelectionRequest {
    /// The provider named in the id.
    pub provider: String,
    /// The model part of the id.
    pub model: String,
    /// The node that runs the model, when the id names one.
    pub provider_node_id: Option<String>,
    /// Whether the pair is the session's current binding or the agent's own configured model.
    pub is_current_or_profile_model: bool,
    /// Whether the node is this one.
    pub is_local_node: bool,
    /// Whether the asking node found that the recipe the id names on another node can run.
    pub peer_recipe_checked: bool,
    /// The providers that can be loaded.
    pub plugin_registry: Arc<PluginRegistry>,
}

/// The id a session reports for `binding` when the port owns its model.
pub(crate) fn reported_model_id<'a>(
    selection: Option<&Arc<dyn ModelSelection>>,
    binding: &'a querymt_agent_core::session_control::SessionModelBinding,
) -> Option<&'a str> {
    let (provider, model) = binding.model_id.split_once('/')?;
    (provider == binding.provider && selection?.owns(model)).then_some(binding.model_id.as_str())
}

/// The parameters a selection binds the session to.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct ModelBinding {
    /// The model id the session reports.
    #[cfg(any(test, feature = "test-support"))]
    pub model_id: String,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) model_id: String,
    /// The parameters the session's model runs with. The kernel adds the
    /// system prompt and the reasoning effort.
    #[cfg(any(test, feature = "test-support"))]
    pub params: LLMParams,
    #[cfg(not(any(test, feature = "test-support")))]
    pub(crate) params: LLMParams,
}

impl ModelBinding {
    /// A binding with the model id it reports and its parameters.
    #[must_use]
    pub fn new(model_id: impl Into<String>, params: LLMParams) -> Self {
        Self {
            model_id: model_id.into(),
            params,
        }
    }
}

/// Why a selection was refused. The kernel reports it as the error of the
/// request.
#[derive(Debug)]
#[non_exhaustive]
pub struct SelectionRejection {
    /// The error the request fails with.
    pub(crate) error: AgentError,
}

impl SelectionRejection {
    /// A rejection that fails the request with `error`.
    #[must_use]
    pub fn new(error: AgentError) -> Self {
        Self { error }
    }
}

/// The answer to one model selection.
#[derive(Debug)]
#[must_use]
#[non_exhaustive]
pub enum SelectionAnswer {
    /// The id is a plain `<provider>/<model>`; the kernel handles it.
    NotMine,
    /// Bind the session to this model.
    Bind(ModelBinding),
    /// Refuse the selection.
    Reject(SelectionRejection),
}

/// Handles model ids that are not a plain `<provider>/<model>` (design D6). A
/// single port: recipes are the case.
///
/// The kernel asks once, before its current-binding shortcut, and gets one
/// answer. With no provider every id is handled as `<provider>/<model>`.
///
/// **After its provider stopped**, `select` answers `NotMine` and `owns`
/// answers `false`. Neither waits.
#[async_trait]
pub trait ModelSelection: Send + Sync {
    /// Decides a selection.
    async fn select(&self, request: &ModelSelectionRequest) -> SelectionAnswer;

    /// Whether `model`, the model part of a reported id, is one this port
    /// handles (the `recipe:` prefix test of `reported_model_id` today).
    fn owns(&self, model: &str) -> bool;

    /// The pinned artifact that the host-added provider name `provider`
    /// stands for, when this port added it. The kernel names it when the
    /// provider no longer resolves, and keeps the mesh fallback away from it.
    fn pinned_artifact_of(&self, _provider: &str) -> Option<String> {
        None
    }
}

/// What the tests of the packages that implement the port need (`pub` under `test-support`
/// only): the request is `#[non_exhaustive]`.
#[cfg(any(test, feature = "test-support"))]
mod test_access {
    use super::*;

    impl ModelSelectionRequest {
        /// A request for the tests of the packages that implement the port.
        #[must_use]
        pub fn new(
            provider: impl Into<String>,
            model: impl Into<String>,
            provider_node_id: Option<String>,
            is_local_node: bool,
            plugin_registry: Arc<PluginRegistry>,
        ) -> Self {
            Self {
                provider: provider.into(),
                model: model.into(),
                provider_node_id,
                is_current_or_profile_model: false,
                is_local_node,
                peer_recipe_checked: false,
                plugin_registry,
            }
        }
    }
}
