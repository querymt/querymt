use super::super::*;

#[derive(Clone, Debug)]
pub struct Model {
    pub id: String,
    pub label: String,
    pub provider: String,
    /// Bare model name within the provider (`claude-opus-4`).
    pub model: String,
    /// Mesh node serving the model (`node_id`); `None`: the agent's own.
    pub node_id: Option<String>,
    /// Display name of that node: `node_label`, else the mesh node's label,
    /// else its short ID (`util::short_peer`).
    pub node: Option<String>,
    /// Context window in tokens (`_querymt/modelInfo`), when known.
    pub context: Option<u64>,
    /// Known input modalities (`text`, `image`, `pdf`, …); empty when unknown.
    pub modalities: Vec<String>,
    pub(crate) raw: Value,
}

/// Selection key of a model (desktop `getModelSelectionKey`): its id, or for
/// a model served by a mesh node, id and node, so the same model on several
/// machines stays distinct.
pub fn model_key(id: &str, node_id: Option<&str>) -> String {
    match node_id {
        Some(node) => format!("{REMOTE_MODEL_KEY}{}", json!([id, node])),
        None => id.to_string(),
    }
}

pub(in super::super) const REMOTE_MODEL_KEY: &str = "querymt:model:";

/// The model of `models` whose selection key is exactly `key`: a bare id
/// names the agent's own model only, never a mesh node's copy. For lists
/// written with selection keys (the mode histories, a session's memory).
pub fn find_model_exact<'a>(models: &'a [Model], key: &str) -> Option<&'a Model> {
    models.iter().find(|m| m.key() == key)
}

/// The model of `models` a selection key names (desktop
/// `findModelBySelectionKey`). A bare id saved before keys carried the node
/// prefers the agent's own model.
pub fn find_model<'a>(models: &'a [Model], key: &str) -> Option<&'a Model> {
    find_model_exact(models, key).or_else(|| {
        let mut same = models.iter().filter(|m| m.id == key);
        let first = same.next()?;
        Some(
            std::iter::once(first)
                .chain(same)
                .find(|m| m.node_id.is_none())
                .unwrap_or(first),
        )
    })
}

impl Model {
    pub fn key(&self) -> String {
        model_key(&self.id, self.node_id.as_deref())
    }

    /// `label from provider on node` (desktop `modelSelectionTooltip`).
    pub fn describe(&self) -> String {
        match &self.node {
            Some(node) => format!("{} from {} on {node}", self.label, self.provider),
            None => format!("{} from {}", self.label, self.provider),
        }
    }

    /// `1M` / `200K` style context size, or `UNK`.
    pub fn context_short(&self) -> String {
        match self.context {
            Some(t) if t >= 1_000_000 => format!("{}M", (t as f64 / 1_000_000.).round()),
            Some(t) if t >= 1_000 => format!("{}K", (t as f64 / 1_000.).round()),
            Some(t) => t.to_string(),
            None => "UNK".into(),
        }
    }
}
