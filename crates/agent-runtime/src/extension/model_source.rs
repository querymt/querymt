use async_trait::async_trait;

/// A model that a session can be offered.
///
/// The fields are the ones of a model list entry; the model package maps the
/// entry to its list type.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct SourcedModel {
    /// The provider the model runs under.
    pub provider: String,
    /// The model name within the provider.
    pub model: String,
    /// The node the model runs on, when it is not this one.
    pub node_id: Option<String>,
    /// A label for the node, for display.
    pub node_label: Option<String>,
}

impl SourcedModel {
    /// A model of this node.
    #[must_use]
    pub fn local(provider: impl Into<String>, model: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            model: model.into(),
            node_id: None,
            node_label: None,
        }
    }
}

/// Contributes models to the model list (design D6). A list port: the model
/// package builds its own list and appends each source in contribution order.
///
/// The mesh contributes the models of its peers.
///
/// **After its provider stopped**, a source answers with no models and does
/// not wait.
#[async_trait]
pub trait ModelSource: Send + Sync {
    /// The models this source offers now.
    async fn models(&self) -> Vec<SourcedModel>;
}
