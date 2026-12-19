use async_trait::async_trait;
use std::collections::BTreeMap;
use std::time::Duration;

use querymt_agent_protocol_types::models::ModelEntry;

/// Latest catalog reachability of a node, not its provider credentials or
/// inference health.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "snake_case")]
pub enum RemoteModelAvailability {
    /// The node answered its catalog query.
    Available,
    /// The node was queried and did not answer, or no longer shows up.
    Unavailable,
    /// The last pass was incomplete, so nothing is known of the node.
    Unknown,
}

/// A model that a session can be offered by a source other than this node's
/// own providers.
///
/// The fields are the ones of a model list entry; the model package maps the
/// entry to its list type.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SourcedModel {
    /// The identifier the source gives the model.
    pub id: String,
    /// Human-readable display label.
    pub label: String,
    /// What kind of entry it is (a mesh catalog gives `"catalog"`).
    pub source: String,
    /// The provider the model runs under.
    pub provider: String,
    /// The model name within the provider.
    pub model: String,
    /// The node the model runs on, when it is not this one.
    pub node_id: Option<String>,
    /// A label for the node, for display.
    pub node_label: Option<String>,
    /// Model family or repository, for grouping.
    pub family: Option<String>,
    /// Quantization level.
    pub quant: Option<String>,
}

impl SourcedModel {
    /// A model of this node.
    #[must_use]
    pub fn local(provider: impl Into<String>, model: impl Into<String>) -> Self {
        let provider = provider.into();
        let model = model.into();
        Self {
            id: format!("{provider}/{model}"),
            label: model.clone(),
            source: "catalog".to_string(),
            provider,
            model,
            node_id: None,
            node_label: None,
            family: None,
            quant: None,
        }
    }
}

/// What one refresh pass of a source may spend (design D6). The model package
/// owns these settings; the source applies them to its own queries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RefreshBudget {
    /// The longest one node may take to answer.
    pub node_timeout: Duration,
    /// The longest the whole pass may take.
    pub total_timeout: Duration,
    /// The most nodes asked at the same time.
    pub concurrency: usize,
}

/// The result of one refresh pass of a source.
#[derive(Debug, Clone)]
#[non_exhaustive]
pub struct SourceRefresh {
    /// The models the source offers after this pass, from every node it
    /// knows: a node that did not answer in time keeps its last good models
    /// for a bounded grace period.
    pub models: Vec<SourcedModel>,
    /// The reachability of each node (by node id), as of this pass.
    pub availability: BTreeMap<String, RemoteModelAvailability>,
    /// Queries, discovery included, that timed out in this pass.
    pub timeout_count: usize,
    /// Nodes the pass found.
    pub node_count: usize,
    /// Every node was heard, so the result is not stale for want of an
    /// answer. A pass that ends incomplete leaves the model list stale and is
    /// repeated.
    pub complete: bool,
    /// The epoch the pass started under (`ModelSource::epoch`).
    pub epoch: u64,
}

impl SourceRefresh {
    /// A pass that found nothing and heard everyone, started under `epoch`.
    #[must_use]
    pub fn empty(epoch: u64) -> Self {
        Self {
            models: Vec::new(),
            availability: BTreeMap::new(),
            timeout_count: 0,
            node_count: 0,
            complete: true,
            epoch,
        }
    }

    /// A pass that found `models` and heard everyone, started under `epoch`.
    #[must_use]
    pub fn of(epoch: u64, models: Vec<SourcedModel>) -> Self {
        Self {
            models,
            ..Self::empty(epoch)
        }
    }

    /// Sets the counters and completeness of the pass.
    #[must_use]
    pub fn counted(mut self, timeout_count: usize, node_count: usize, complete: bool) -> Self {
        self.timeout_count = timeout_count;
        self.node_count = node_count;
        self.complete = complete;
        self
    }

    /// Sets the reachability of each node.
    #[must_use]
    pub fn with_availability(
        mut self,
        availability: BTreeMap<String, RemoteModelAvailability>,
    ) -> Self {
        self.availability = availability;
        self
    }
}

/// Contributes models to the model list (design D6). A list port: the model
/// package builds its own list and appends each source in contribution order.
///
/// The mesh contributes the models of its peers. The source owns what it
/// knows of its nodes (the per-node catalog cache, the scopes it asks in,
/// the time it waits for each node, the passes shared between runtimes); the
/// model package keeps the snapshot, the staleness rule and the
/// notifications.
///
/// **The epoch contract.** `epoch` changes whenever what a pass reads
/// changes (a mesh was joined, replaced or left). A pass that finds the epoch
/// changed before it ended answers `None` and the model package drops it. A
/// source moves its epoch before it counts a withdrawal, so a withdrawal the
/// model package reads before its epoch check is one that check sees. The
/// model package reads `withdrawals` before it publishes and on each read:
/// when it changed, the models of this source are dropped at once and the
/// next pass rebuilds them, where an epoch change alone keeps the last
/// published models visible until the next pass replaces them.
///
/// **After its provider stopped**, a source answers with no models and does
/// not wait.
#[async_trait]
pub trait ModelSource: Send + Sync {
    /// The epoch of what a pass reads now.
    fn epoch(&self) -> u64;

    /// How many times the models this source published became invalid (the
    /// mesh was left, or replaced by another node's).
    fn withdrawals(&self) -> u64;

    /// Forces the next pass to ask again: results the source shares between
    /// runtimes or cached from before this call are not reused, even if a
    /// pass is in flight.
    fn force_refresh(&self);

    /// One pass over the source's nodes within `budget`. `None`: the epoch
    /// changed during the pass, so the pass is no answer.
    async fn refresh(&self, budget: RefreshBudget) -> Option<SourceRefresh>;
}

/// The models of the peers of a mesh, listed by the mesh (design D2).
#[async_trait::async_trait]
pub trait RemoteModelEnumerator: Send + Sync {
    /// The models that the peers offer now.
    async fn enumerate(&self) -> Vec<ModelEntry>;
}
