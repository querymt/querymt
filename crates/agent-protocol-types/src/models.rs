//! Model list and provider account wire types (task 11.4): what the model
//! inventory lists and what a provider's account query reports. Plain data; the
//! runtime and the mesh both name them, so they sit below both.

use querymt::plugin::ProviderAccount;
use serde::{Deserialize, Serialize};
use typeshare::typeshare;

/// Cached model list entry with canonical identity.
#[typeshare]
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
pub struct ModelEntry {
    /// Canonical internal identifier (e.g., "hf:repo:file.gguf", "file:/path/to/model.gguf", or provider-specific ID)
    pub id: String,
    /// Human-readable display label
    pub label: String,
    /// Model source: "preset", "cached", "custom", "catalog"
    pub source: String,
    /// Provider name
    pub provider: String,
    /// Original model identifier (for backwards compatibility)
    pub model: String,
    /// Stable node id where this provider lives. `None` = local node.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_id: Option<String>,
    /// Human-readable node label for display purposes.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_label: Option<String>,
    /// Model family/repo for grouping (e.g., "Qwen2.5-Coder-32B-Instruct")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub family: Option<String>,
    /// Quantization level (e.g., "Q8_0", "Q6_K", "unknown")
    #[serde(skip_serializing_if = "Option::is_none")]
    pub quant: Option<String>,
    /// Set when `source` is `"recipe"`: what the recipe is and its state on this machine.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub recipe: Option<RecipeSummary>,
    /// Set on a cached file that a ready recipe covers: the model id of its default recipe.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_recipe: Option<String>,
    /// Set on a cached file whose provider's type has a base recipes are defined for.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub takes_recipes: bool,
}

impl ModelEntry {
    /// A model of this node, as a catalog lists it.
    #[must_use]
    pub fn catalog(provider: impl Into<String>, model: impl Into<String>) -> Self {
        let provider = provider.into();
        let model = model.into();
        Self {
            id: format!("{provider}/{model}"),
            label: model.clone(),
            source: "catalog".to_string(),
            provider,
            model,
            ..Self::default()
        }
    }
}

/// A recipe as a model list entry carries it.
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeSummary {
    pub id: String,
    pub title: String,
    /// `production`, `caveats` or `experimental`.
    pub status: String,
    /// `saved` or `catalog:<name>`.
    pub origin: String,
    /// `yes`, `no` or `unknown`.
    pub fit: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fit_reason: Option<String>,
    /// `ready`, `missing` or `downloading`.
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub size_bytes: Option<u64>,
    pub caveat_count: u32,
    /// The recipe's provider type (`provider.factory`).
    #[serde(default)]
    pub provider_type: String,
    /// `supported`, `unsupported` or `unknown`: whether this entry's provider accepts the
    /// recipe's options.
    #[serde(default)]
    pub support: String,
    /// Which option the provider does not accept, when `support` is `unsupported`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub support_reason: Option<String>,
    /// Set on an entry under a host-added provider: the pinned artifact and whether it is
    /// trusted.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pin: Option<RecipePin>,
    /// The file name of `model.ref`.
    pub model_file: String,
    /// The Hugging Face repository of `model.ref`, so clients can search by it.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub model_repo: String,
    /// Set on the entry of a variant.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variant: Option<RecipeVariantRef>,
    /// Set while the recipe downloads.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub download: Option<RecipeDownloadState>,
}

/// A recipe this node offers to its mesh peers on one provider: what the node says of the
/// recipe, computed on this node. Plain data for the mesh, which turns it into a catalog
/// entry; it is not a model list entry and is not sent to clients as is.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecipeOffer {
    /// The provider that runs the recipe.
    pub provider: String,
    /// The recipe itself, not one of its variants.
    pub summary: RecipeSummary,
    /// The variants, selectable as `recipe:<id>@<variant>`.
    pub variants: Vec<RecipeOfferVariant>,
    /// The first option of the recipe the provider does not accept.
    pub unsupported_option: Option<String>,
    /// The model the recipe runs: what a peer's grant is judged against.
    pub resolves_to: String,
    /// The context window the recipe sets, when it sets one.
    pub context_tokens: Option<u32>,
    /// Model family, for display.
    pub family: Option<String>,
    /// Quantization, for display.
    pub quant: Option<String>,
}

/// A variant of a [`RecipeOffer`]. Its options differ from the recipe's, so its support does too.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct RecipeOfferVariant {
    pub id: String,
    pub name: String,
    /// As [`RecipeSummary::support`], for the variant's own options.
    pub support: String,
    pub support_reason: Option<String>,
    /// As [`RecipeOffer::unsupported_option`], for the variant's own options.
    pub unsupported_option: Option<String>,
}

/// The pinned provider build of a recipe entry under a host-added provider.
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipePin {
    pub artifact: String,
    /// The signer the recipe names, if any.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub signer: Option<String>,
    pub trusted: bool,
}

/// The variant a recipe entry stands for.
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeVariantRef {
    pub id: String,
    pub name: String,
}

/// How far a recipe's download is.
#[typeshare]
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RecipeDownloadState {
    #[typeshare(serialized_as = "number")]
    pub bytes_done: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[typeshare(serialized_as = "Option<number>")]
    pub bytes_total: Option<u64>,
}

/// Outcome of one provider's account query.
#[typeshare]
#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum ProviderAccountState {
    /// The provider reported a snapshot.
    Ok,
    /// This provider, or its credential, has no account data.
    Unsupported,
    /// No usable credential.
    Unauthenticated,
    /// The query failed; `error` says why.
    Error,
}

/// Account entry for one provider in the `querymt/auth/account` response.
#[typeshare]
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct ProviderAccountStatus {
    pub provider: String,
    pub status: ProviderAccountState,
    /// The snapshot; present only for `ok`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub account: Option<ProviderAccount>,
    /// Unix seconds of the underlying fetch; present for `ok` and `unsupported`.
    #[typeshare(serialized_as = "Option<number>")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fetched_at: Option<i64>,
    /// Why the query failed or the credential is unusable. Never contains the
    /// credential, the request path or query, or the response body.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}
