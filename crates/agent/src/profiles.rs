//! Profile domain types and a local catalog MVP.
//!
//! Profiles are catalog entries that resolve through the existing config loader.
//! Remote/service catalogs are intentionally out of scope for this MVP.

use crate::api::{Agent, AgentInfra};
use crate::config::{Config, load_config};
pub use crate::profile_host::{
    ProfileCatalog, ProfileConfigKind, ProfileDocument, ProfileMetadata, ProfileProviderMode,
    ProfileProviderRequirement, ProfileRuntimeHost, ProfileRuntimeView, ProfileSource,
    ResolvedProfileProviderLock, ResolvedProviderLockEntry, SessionProfileBinding,
};
use anyhow::{Context, Result, anyhow};
use async_trait::async_trait;
use notify::{RecommendedWatcher, RecursiveMode, Watcher};
#[cfg(feature = "plugin-loaders")]
use querymt::dynamic::PluginRegistryDynamicExt;
use querymt::plugin::host::{PinnedReferenceError, PluginConfig, PluginRegistry, ProviderConfig};
use rust_embed::RustEmbed;
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, HashMap};
use std::hash::{Hash, Hasher};
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::sync::Mutex as StdMutex;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, UNIX_EPOCH};
use tokio::sync::{Mutex, OnceCell};
use tracing::{debug, info, warn};

/// Embedded profile key used for the qmtcode default single-agent profile.
pub const DEFAULT_EMBEDDED_PROFILE_KEY: &str = "default";
const DEFAULT_EMBEDDED_PROFILE_NAME: &str = "Default";
const DEFAULT_EMBEDDED_PROFILE_DESCRIPTION: &str = "Default single coder profile";
const DEFAULT_EMBEDDED_PROFILE_PATH: &str = concat!(
    env!("CARGO_MANIFEST_DIR"),
    "/examples/confs/single_coder.toml"
);
const STANDARD_SINGLE_CODER_CONFIG: &str = include_str!("../examples/confs/single_coder.toml");
const STANDARD_CODER_DELEGATE_CONFIG: &str = include_str!("../examples/confs/coder_delegate.toml");
const STANDARD_CODER_TEAM_CONFIG: &str = include_str!("../examples/confs/coder_team.toml");

#[derive(RustEmbed)]
#[folder = "examples/"]
#[include = "prompts/*"]
struct EmbeddedExampleAssets;

#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
pub struct ProfileFileMetadata {
    pub id: Option<String>,
    pub name: Option<String>,
    pub description: Option<String>,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default, rename = "provider_mode")]
    pub provider_mode: ProfileProviderMode,
    #[serde(default)]
    pub providers: BTreeMap<String, ProfileProviderRequirement>,
}

#[derive(Debug, Clone, Default, Deserialize, PartialEq, Eq)]
struct ProfileMetadataEnvelope {
    profile: Option<ProfileFileMetadata>,
}

/// Materialized runtime for a selected profile.
pub struct ProfileRuntime {
    pub metadata: ProfileMetadata,
    pub agent: Agent,
    pub provider_lock: Option<ResolvedProfileProviderLock>,
}

impl ProfileRuntime {
    /// Runtime-side view of this profile runtime (root handle plus delegates).
    pub fn view(&self) -> Arc<ProfileRuntimeView> {
        Arc::new(ProfileRuntimeView {
            metadata: self.metadata.clone(),
            handle: self.agent.handle(),
            provider_lock: self.provider_lock.clone(),
        })
    }

    pub fn profile_id(&self) -> &str {
        &self.metadata.id
    }

    pub fn agent(&self) -> &Agent {
        &self.agent
    }

    pub fn session_binding(&self) -> SessionProfileBinding {
        let mut binding = self.metadata.session_binding();
        if let Some(lock) = &self.provider_lock {
            binding.provider_lock_digest = Some(lock.digest.clone());
            binding.provider_locks_json = serde_json::to_string(lock).ok();
        }
        binding
    }

    pub fn session_handle(
        &self,
        agent_id: Option<&str>,
    ) -> Option<Arc<crate::agent::AgentRuntime>> {
        match agent_id {
            Some(agent_id) => self.agent.delegate(agent_id),
            None => Some(self.agent.handle()),
        }
    }
}

/// Builder for a local-only profile catalog.
#[derive(Debug, Clone)]
pub struct ProfileCatalogBuilder {
    include_embedded_default: bool,
    embedded_toml_profiles: BTreeMap<String, EmbeddedTomlProfile>,
    include_default_user_dir: bool,
    default_user_dir_override: Option<PathBuf>,
    local_dirs: Vec<PathBuf>,
}

#[derive(Debug, Clone)]
struct EmbeddedTomlProfile {
    name: String,
    description: Option<String>,
    tags: Vec<String>,
    toml: String,
    config_kind: Option<ProfileConfigKind>,
}

impl Default for ProfileCatalogBuilder {
    fn default() -> Self {
        Self::new()
    }
}

/// Build the standard qmtcode/mobile embedded profile catalog.
///
/// The returned builder contains the inlined `default` and `coder-delegate`
/// TOML profiles without adding any user profile directories. Hosts that want
/// the `coder-team` profile add [`embedded_coder_team_profile_toml`] themselves
/// (qmtcode does; the mobile catalog does not).
pub fn standard_embedded_profile_catalog_builder() -> Result<ProfileCatalogBuilder> {
    let single_coder = embedded_profile_config("single_coder.toml", STANDARD_SINGLE_CODER_CONFIG)?;
    let coder_delegate =
        embedded_profile_config("coder_delegate.toml", STANDARD_CODER_DELEGATE_CONFIG)?;

    LocalProfileCatalog::builder()
        .include_embedded_default(false)
        .embedded_profile_toml(single_coder)?
        .embedded_profile_toml(coder_delegate)
}

/// The `coder-team` example profile (an orchestrator, an isolated coder, a
/// reviewer that takes over the coder's worktree, and a read-only explorer)
/// with its prompt files inlined, for
/// [`ProfileCatalogBuilder::embedded_profile_toml`]. Not part of
/// [`standard_embedded_profile_catalog_builder`]: it needs managed worktrees and
/// is only offered by hosts that choose to.
pub fn embedded_coder_team_profile_toml() -> Result<String> {
    embedded_profile_config("coder_team.toml", STANDARD_CODER_TEAM_CONFIG)
}

fn embedded_profile_config(config_name: &str, config: &str) -> Result<String> {
    let mut value: toml::Value = toml::from_str(config)
        .with_context(|| format!("Failed to parse embedded {config_name}"))?;
    inline_embedded_system_prompts(&mut value, config_name)?;
    toml::to_string(&value).with_context(|| format!("Failed to serialize embedded {config_name}"))
}

fn inline_embedded_system_prompts(value: &mut toml::Value, config_name: &str) -> Result<()> {
    let root = value
        .as_table_mut()
        .ok_or_else(|| anyhow!("Embedded {config_name} must be a TOML table"))?;

    if let Some(agent) = root.get_mut("agent").and_then(toml::Value::as_table_mut)
        && let Some(system) = agent.get_mut("system")
    {
        inline_system_prompt_value(system, config_name, "[agent].system")?;
    }

    if let Some(planner) = root.get_mut("planner").and_then(toml::Value::as_table_mut)
        && let Some(system) = planner.get_mut("system")
    {
        inline_system_prompt_value(system, config_name, "[planner].system")?;
    }

    if let Some(delegates) = root
        .get_mut("delegates")
        .and_then(toml::Value::as_array_mut)
    {
        for (index, delegate) in delegates.iter_mut().enumerate() {
            if let Some(system) = delegate
                .as_table_mut()
                .and_then(|delegate| delegate.get_mut("system"))
            {
                inline_system_prompt_value(
                    system,
                    config_name,
                    &format!("[[delegates]][{index}].system"),
                )?;
            }
        }
    }

    Ok(())
}

fn inline_system_prompt_value(
    system: &mut toml::Value,
    config_name: &str,
    path: &str,
) -> Result<()> {
    match system {
        toml::Value::String(_) => Ok(()),
        toml::Value::Array(parts) => {
            for part in parts {
                if let toml::Value::Table(table) = part
                    && let Some(file_ref) = table.get("file").and_then(toml::Value::as_str)
                {
                    let asset_key = embedded_prompt_asset_key(file_ref).ok_or_else(|| {
                        anyhow!("Unsupported embedded prompt path '{file_ref}' in {config_name}")
                    })?;

                    let embedded = EmbeddedExampleAssets::get(&asset_key).ok_or_else(|| {
                        anyhow!("Embedded prompt '{file_ref}' not found under examples")
                    })?;

                    let prompt =
                        String::from_utf8(embedded.data.into_owned()).with_context(|| {
                            format!("Embedded prompt '{file_ref}' is not valid UTF-8")
                        })?;

                    if table.contains_key("cache") {
                        table.remove("file");
                        table.insert("text".into(), toml::Value::String(prompt));
                    } else {
                        *part = toml::Value::String(prompt);
                    }
                }
            }
            Ok(())
        }
        _ => Err(anyhow!(
            "Embedded {config_name} has unsupported {path} format"
        )),
    }
}

fn embedded_prompt_asset_key(file_ref: &str) -> Option<String> {
    let joined = Path::new("confs").join(file_ref);
    let mut normalized_parts: Vec<String> = Vec::new();

    for component in joined.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                normalized_parts.pop()?;
            }
            Component::Normal(part) => {
                normalized_parts.push(part.to_string_lossy().into_owned());
            }
            Component::RootDir | Component::Prefix(_) => return None,
        }
    }

    let normalized = normalized_parts.join("/");
    normalized.starts_with("prompts/").then_some(normalized)
}

impl ProfileCatalogBuilder {
    pub fn new() -> Self {
        Self {
            include_embedded_default: true,
            embedded_toml_profiles: BTreeMap::new(),
            include_default_user_dir: false,
            default_user_dir_override: None,
            local_dirs: Vec::new(),
        }
    }

    pub fn include_embedded_default(mut self, include: bool) -> Self {
        self.include_embedded_default = include;
        self
    }

    pub fn include_default_user_dir(mut self, include: bool) -> Self {
        self.include_default_user_dir = include;
        self
    }

    pub fn default_user_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.default_user_dir_override = Some(path.into());
        self.include_default_user_dir = true;
        self
    }

    pub fn local_dir(mut self, path: impl Into<PathBuf>) -> Self {
        self.local_dirs.push(path.into());
        self
    }

    pub fn embedded_config_toml(
        mut self,
        key: impl Into<String>,
        name: impl Into<String>,
        description: Option<String>,
        toml: impl Into<String>,
    ) -> Self {
        let toml = toml.into();
        let config_kind = infer_config_kind_from_toml(&toml).ok().flatten();
        self.embedded_toml_profiles.insert(
            key.into(),
            EmbeddedTomlProfile {
                name: name.into(),
                description,
                tags: Vec::new(),
                toml,
                config_kind,
            },
        );
        self
    }

    pub fn embedded_profile_toml(mut self, toml: impl Into<String>) -> Result<Self> {
        let toml = toml.into();
        let metadata = parse_profile_file_metadata(&toml)?.ok_or_else(|| {
            anyhow!("Embedded TOML profile is missing required [profile] metadata")
        })?;
        let id = metadata
            .id
            .filter(|id| !id.trim().is_empty())
            .ok_or_else(|| anyhow!("Embedded TOML profile [profile] metadata requires id"))?;
        let name = metadata
            .name
            .filter(|name| !name.trim().is_empty())
            .ok_or_else(|| anyhow!("Embedded TOML profile [profile] metadata requires name"))?;
        let config_kind = infer_config_kind_from_toml(&toml)?;

        self.embedded_toml_profiles.insert(
            id,
            EmbeddedTomlProfile {
                name,
                description: metadata.description,
                tags: metadata.tags,
                toml,
                config_kind,
            },
        );
        Ok(self)
    }

    pub fn build(self) -> LocalProfileCatalog {
        LocalProfileCatalog {
            include_embedded_default: self.include_embedded_default,
            embedded_toml_profiles: self.embedded_toml_profiles,
            include_default_user_dir: self.include_default_user_dir,
            default_user_dir_override: self.default_user_dir_override,
            local_dirs: self.local_dirs,
            explicit_files: Vec::new(),
        }
    }
}

/// Catalog over the embedded default profile plus optional local TOML directories.
#[derive(Debug, Clone)]
pub struct LocalProfileCatalog {
    include_embedded_default: bool,
    embedded_toml_profiles: BTreeMap<String, EmbeddedTomlProfile>,
    include_default_user_dir: bool,
    default_user_dir_override: Option<PathBuf>,
    local_dirs: Vec<PathBuf>,
    /// Individual config files exposed under a caller-chosen profile id.
    /// The id wins over any `[profile].id` inside the file so an explicit
    /// config can never collide with an embedded profile.
    explicit_files: Vec<(String, PathBuf)>,
}

impl Default for LocalProfileCatalog {
    fn default() -> Self {
        ProfileCatalogBuilder::new().build()
    }
}

impl LocalProfileCatalog {
    pub fn builder() -> ProfileCatalogBuilder {
        ProfileCatalogBuilder::new()
    }

    pub fn new(local_dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        ProfileCatalogBuilder::new()
            .include_embedded_default(true)
            .with_local_dirs(local_dirs)
            .build()
    }

    /// Expose a single config file as a profile with the given id.
    ///
    /// Used when a config path is passed on the command line: the config
    /// becomes a regular profile, so sessions get a persisted profile binding
    /// and the other catalog profiles stay selectable.
    pub fn with_explicit_profile_file(
        mut self,
        id: impl Into<String>,
        path: impl Into<PathBuf>,
    ) -> Self {
        self.explicit_files.push((id.into(), path.into()));
        self
    }

    fn explicit_file_metadata(id: &str, path: &Path) -> Result<ProfileMetadata> {
        let content = std::fs::read_to_string(path)
            .with_context(|| format!("Failed to read config file '{}'", path.display()))?;
        let file_meta = parse_profile_file_metadata(&content)?.unwrap_or_default();
        let name = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .map(str::to_string)
            .or(file_meta.name)
            .unwrap_or_else(|| id.to_string());
        Ok(ProfileMetadata {
            id: id.to_string(),
            name,
            description: Some("Explicit config path".to_string()),
            tags: file_meta.tags,
            source: ProfileSource::LocalPath {
                path: path.to_path_buf(),
            },
            config_kind: infer_config_kind_from_toml(&content).ok().flatten(),
            fingerprint: Some(profile_file_fingerprint(path, &content)),
        })
    }

    fn embedded_default_metadata() -> Result<ProfileMetadata> {
        Ok(ProfileMetadata {
            id: DEFAULT_EMBEDDED_PROFILE_KEY.to_string(),
            name: DEFAULT_EMBEDDED_PROFILE_NAME.to_string(),
            description: Some(DEFAULT_EMBEDDED_PROFILE_DESCRIPTION.to_string()),
            tags: Vec::new(),
            source: ProfileSource::Embedded {
                key: DEFAULT_EMBEDDED_PROFILE_KEY.to_string(),
            },
            config_kind: Some(ProfileConfigKind::Single),
            fingerprint: None,
        })
    }

    async fn load_profile_file_metadata(
        &self,
        metadata: &ProfileMetadata,
    ) -> Result<ProfileFileMetadata> {
        let content = match &metadata.source {
            ProfileSource::Embedded { key } if key == DEFAULT_EMBEDDED_PROFILE_KEY => {
                tokio::fs::read_to_string(DEFAULT_EMBEDDED_PROFILE_PATH).await?
            }
            ProfileSource::EmbeddedToml { key } => self
                .embedded_toml_profiles
                .get(key)
                .ok_or_else(|| anyhow!("Unknown embedded TOML profile '{key}'"))?
                .toml
                .clone(),
            ProfileSource::LocalPath { path } => tokio::fs::read_to_string(path).await?,
            ProfileSource::Embedded { key } => {
                return Err(anyhow!("Unknown embedded profile '{key}'"));
            }
        };
        Ok(parse_profile_file_metadata(&content)?.unwrap_or_default())
    }

    async fn load_metadata_source(&self, metadata: &ProfileMetadata) -> Result<Config> {
        match &metadata.source {
            ProfileSource::Embedded { key } if key == DEFAULT_EMBEDDED_PROFILE_KEY => {
                // Use the checked-in file path so existing prompt file refs resolve normally.
                load_config(PathBuf::from(DEFAULT_EMBEDDED_PROFILE_PATH))
                    .await
                    .with_context(|| format!("Failed to load embedded profile '{key}'"))
            }
            ProfileSource::Embedded { key } => Err(anyhow!("Unknown embedded profile '{key}'")),
            ProfileSource::EmbeddedToml { key } => {
                let profile = self
                    .embedded_toml_profiles
                    .get(key)
                    .ok_or_else(|| anyhow!("Unknown embedded TOML profile '{key}'"))?;
                load_config(crate::config::ConfigSource::Toml(profile.toml.clone()))
                    .await
                    .with_context(|| format!("Failed to load embedded TOML profile '{key}'"))
            }
            ProfileSource::LocalPath { path } => load_config(path)
                .await
                .with_context(|| format!("Failed to load local profile '{}'", path.display())),
        }
    }
}

#[expect(
    clippy::multiple_inherent_impl,
    reason = "baseline debt; split, do not copy"
)]
impl ProfileCatalogBuilder {
    fn with_local_dirs(mut self, dirs: impl IntoIterator<Item = PathBuf>) -> Self {
        self.local_dirs.extend(dirs);
        self
    }
}

#[async_trait]
impl ProfileCatalog for LocalProfileCatalog {
    async fn list_profiles(&self) -> Result<Vec<ProfileMetadata>> {
        let mut profiles = Vec::new();
        if self.include_embedded_default {
            profiles.push(Self::embedded_default_metadata()?);
        }

        for (key, profile) in &self.embedded_toml_profiles {
            profiles.push(ProfileMetadata {
                id: key.clone(),
                name: profile.name.clone(),
                description: profile.description.clone(),
                tags: profile.tags.clone(),
                source: ProfileSource::EmbeddedToml { key: key.clone() },
                config_kind: profile.config_kind,
                fingerprint: None,
            });
        }

        if self.include_default_user_dir {
            let default_user_dir = self
                .default_user_dir_override
                .clone()
                .or_else(default_user_profiles_dir);
            if let Some(dir) = default_user_dir.as_ref() {
                let mut local = list_local_profiles(dir).with_context(|| {
                    format!("Failed to list local profiles in '{}'", dir.display())
                })?;
                profiles.append(&mut local);
            }
        }

        for dir in &self.local_dirs {
            let mut local = list_local_profiles(dir)
                .with_context(|| format!("Failed to list local profiles in '{}'", dir.display()))?;
            profiles.append(&mut local);
        }

        for (id, path) in &self.explicit_files {
            profiles.push(Self::explicit_file_metadata(id, path)?);
        }

        profiles.sort_by(|a, b| {
            a.id.cmp(&b.id)
                .then_with(|| source_sort_key(&a.source).cmp(&source_sort_key(&b.source)))
        });
        ensure_unique_profile_ids(&profiles)?;
        Ok(profiles)
    }

    fn watch_roots(&self) -> Vec<PathBuf> {
        let mut roots = Vec::new();
        if self.include_default_user_dir
            && let Some(dir) = self
                .default_user_dir_override
                .clone()
                .or_else(default_user_profiles_dir)
        {
            roots.push(dir);
        }
        roots.extend(self.local_dirs.iter().cloned());
        roots
    }

    async fn load_profile(&self, id: &str) -> Result<ProfileDocument> {
        let matches: Vec<_> = self
            .list_profiles()
            .await?
            .into_iter()
            .filter(|metadata| metadata.id == id)
            .collect();

        match matches.as_slice() {
            [] => Err(anyhow!("Profile '{id}' was not found")),
            [metadata] => {
                let profile_spec = self.load_profile_file_metadata(metadata).await?;
                let config = self.load_metadata_source(metadata).await?;
                validate_profile_provider_requirements(&metadata.id, &profile_spec.providers)?;
                let mut metadata = metadata.clone();
                metadata.config_kind = Some(profile_config_kind_of(&config));
                Ok(ProfileDocument {
                    metadata,
                    provider_mode: profile_spec.provider_mode,
                    providers: profile_spec.providers,
                    config,
                })
            }
            _ => Err(anyhow!(
                "Duplicate profile id '{id}' found; rename one [profile].id or local TOML filename"
            )),
        }
    }
}

/// Checks the shape of each declared provider requirement: a name and factory,
/// a digest-pinned `oci://` artifact and a supported kind. Whether the agent
/// only uses providers the profile provides is checked against the
/// provisioned registry when the runtime is built
/// ([`ensure_profile_providers_resolvable`]).
fn validate_profile_provider_requirements(
    profile_id: &str,
    providers: &BTreeMap<String, ProfileProviderRequirement>,
) -> Result<()> {
    for (logical_name, requirement) in providers {
        if logical_name.trim().is_empty() || requirement.factory.trim().is_empty() {
            return Err(anyhow!(
                "Profile '{profile_id}' has a provider requirement with an empty name or factory"
            ));
        }
        match ProviderConfig::parse_pinned_reference(&requirement.artifact) {
            Ok(_) => {}
            Err(PinnedReferenceError::NotOci) => {
                return Err(anyhow!(
                    "Profile '{profile_id}' provider '{logical_name}' must use an oci:// artifact"
                ));
            }
            Err(PinnedReferenceError::NoDigest) => {
                return Err(anyhow!(
                    "Profile '{profile_id}' provider '{logical_name}' must pin an immutable @sha256 digest"
                ));
            }
            Err(PinnedReferenceError::EmptyImage) => {
                return Err(anyhow!(
                    "Profile '{profile_id}' provider '{logical_name}' has an empty OCI image reference"
                ));
            }
            Err(PinnedReferenceError::InvalidDigest) => {
                return Err(anyhow!(
                    "Profile '{profile_id}' provider '{logical_name}' has an invalid SHA-256 digest"
                ));
            }
        }
        if !matches!(requirement.kind.as_str(), "native" | "wasm") {
            return Err(anyhow!(
                "Profile '{profile_id}' provider '{logical_name}' has unsupported kind '{}'",
                requirement.kind
            ));
        }
    }
    Ok(())
}

/// A profile with a provisioned registry whose providers are pinned resolves
/// every model only from that registry and never on the mesh (see
/// `SessionProvider::build_provider_snapshot_with_route`). Refuse such a
/// runtime before it starts, naming the setting, instead of failing at the
/// first delegation, compaction or summary.
///
/// The references come from the lowered builder, so every config shape and
/// every delegate is covered by the same check. `AgentBuilder::build` runs it
/// once the selected dotagents model preset is applied (see
/// `AgentBuilder::with_profile_provider_check`).
pub(crate) fn ensure_profile_providers_resolvable(
    profile_id: &str,
    mode: ProfileProviderMode,
    references: &[crate::api::ProviderReference],
    peer_delegates: &[String],
    registry: &PluginRegistry,
) -> Result<()> {
    use querymt::plugin::host::ProviderResolver;

    // A locked profile is checked even when it declares nothing (its registry
    // is then empty and would not disable mesh fallback); an overlay profile
    // only when a declared provider pinned its registry.
    let pinned = match mode {
        ProfileProviderMode::Legacy => false,
        ProfileProviderMode::Locked => true,
        ProfileProviderMode::Overlay => !registry.allows_remote_fallback(),
    };
    if !pinned {
        return Ok(());
    }
    let available = registry.list_provider_names();
    for reference in references {
        if available.contains(&reference.provider.as_str()) {
            continue;
        }
        let provider = &reference.provider;
        let field = &reference.field;
        return Err(match mode {
            ProfileProviderMode::Overlay => anyhow!(
                "Profile '{profile_id}' overlays its providers, but {field} refers to provider \
                 '{provider}', which is neither declared in [profile.providers] nor configured globally"
            ),
            _ => anyhow!(
                "Profile '{profile_id}' is locked, but {field} refers to undeclared provider '{provider}'"
            ),
        });
    }
    if let Some(delegate) = peer_delegates.first() {
        return Err(anyhow!(
            "Profile '{profile_id}' pins its providers, but delegate '{delegate}' routes its model \
             calls to a mesh peer (`peer`); pinned providers never run on the mesh"
        ));
    }
    Ok(())
}

fn profile_config_kind_of(config: &Config) -> ProfileConfigKind {
    match config {
        Config::Single(_) => ProfileConfigKind::Single,
        Config::Multi(_) => ProfileConfigKind::Quorum,
    }
}

/// Returns the conventional user-local profiles directory at `~/.qmt/profiles`.
///
/// Callers that enumerate this directory treat a missing path as an empty profile set.
pub fn default_user_profiles_dir() -> Option<PathBuf> {
    dirs::home_dir().map(|home| home.join(".qmt").join("profiles"))
}

/// Rejects duplicate profile ids so profile selection never silently chooses a source.
pub fn ensure_unique_profile_ids(profiles: &[ProfileMetadata]) -> Result<()> {
    let mut by_id: BTreeMap<&str, Vec<String>> = BTreeMap::new();
    for profile in profiles {
        by_id
            .entry(&profile.id)
            .or_default()
            .push(profile.source.storage_label());
    }

    let duplicates = by_id
        .into_iter()
        .filter(|(_, sources)| sources.len() > 1)
        .map(|(id, sources)| format!("'{id}' ({})", sources.join(", ")))
        .collect::<Vec<_>>();

    if duplicates.is_empty() {
        Ok(())
    } else {
        Err(anyhow!(
            "Duplicate profile id(s) found: {}; rename one [profile].id or local TOML filename",
            duplicates.join("; ")
        ))
    }
}

/// Lazily builds and caches profile runtimes keyed by profile id.
///
/// Session/profile bindings are cached in memory after successful persistence
/// to shared storage. Without shared storage they are memory-only.
pub struct ProfileRuntimeManager<C = Arc<dyn ProfileCatalog>> {
    catalog: C,
    shared_infra: AgentInfra,
    // NOTE: This is a server-wide default profile shared by all UI connections.
    // Per-connection profile selection would need to live in ConnectionState and be threaded into
    // profile resolution for new sessions; existing session bindings should remain authoritative.
    active_profile_id: Mutex<String>,
    runtimes: Mutex<HashMap<String, Arc<ProfileRuntime>>>,
    building_runtimes: Mutex<HashMap<String, Arc<OnceCell<Arc<ProfileRuntime>>>>>,
    runtime_fingerprints: Mutex<HashMap<String, Option<String>>>,
    session_bindings: Mutex<HashMap<String, SessionProfileBinding>>,
    shutdown: AtomicBool,
    generation: AtomicU64,
    lifecycle: Mutex<()>,
    /// Workspace used to derive the `<workspace>/.agents/` layer for profile
    /// runtimes. Protocol parsing stays out of the TOML profile catalog: this
    /// context is threaded into the normal runtime builders instead.
    dotagents_workspace: Option<PathBuf>,
    /// The OAuth MCP servers every profile declares, shared with each runtime
    /// built here so a session accepts a connector another profile declares
    /// (design D13 of `attach-session-mcp-servers`). Filled by
    /// [`Self::mcp_servers`] before the first runtime is built, and refreshed
    /// by every later call (every auth status and MCP sign-in makes one, and
    /// so does every catalog reload once it was filled).
    shared_oauth_servers: crate::agent::mcp::SharedOAuthServers,
    /// Whether [`Self::shared_oauth_servers`] was filled.
    oauth_servers_read: AtomicBool,
    /// The MCP declarations last read from each catalog profile, kept for a
    /// profile (or a whole catalog) that cannot be read the next time.
    catalog_mcp_servers: StdMutex<BTreeMap<String, Vec<(String, crate::config::McpServerConfig)>>>,
    /// Held for the whole of [`Self::mcp_servers`]: reads do not overlap, so
    /// an older read can neither put back a profile a newer one dropped nor
    /// publish its list over a newer one.
    mcp_read: Mutex<()>,
    mesh: StdMutex<Option<Arc<dyn querymt_agent_kernel::extension::MeshAttach>>>,
}

impl<C> ProfileRuntimeManager<C>
where
    C: ProfileCatalog + 'static,
{
    pub async fn with_default_infra(
        catalog: C,
        active_profile_id: impl Into<String>,
    ) -> Result<Self> {
        Ok(Self::with_infra(
            catalog,
            active_profile_id,
            AgentInfra::default_shared().await?,
        ))
    }

    pub fn with_infra(
        catalog: C,
        active_profile_id: impl Into<String>,
        shared_infra: AgentInfra,
    ) -> Self {
        let active_profile_id = active_profile_id.into();
        Self {
            catalog,
            shared_infra,
            active_profile_id: Mutex::new(active_profile_id),
            runtimes: Mutex::new(HashMap::new()),
            building_runtimes: Mutex::new(HashMap::new()),
            runtime_fingerprints: Mutex::new(HashMap::new()),
            session_bindings: Mutex::new(HashMap::new()),
            shutdown: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            lifecycle: Mutex::new(()),
            dotagents_workspace: None,
            shared_oauth_servers: Default::default(),
            oauth_servers_read: AtomicBool::new(false),
            catalog_mcp_servers: StdMutex::new(BTreeMap::new()),
            mcp_read: Mutex::new(()),
            mesh: StdMutex::new(None),
        }
    }

    /// The OAuth MCP servers of all profiles, as last read; shared with the
    /// runtimes built here.
    pub fn shared_oauth_servers(&self) -> &crate::agent::mcp::SharedOAuthServers {
        &self.shared_oauth_servers
    }

    pub async fn list_profiles(&self) -> Result<Vec<ProfileMetadata>> {
        self.catalog.list_profiles().await
    }

    pub async fn reload_profiles(&self) -> Result<Vec<ProfileMetadata>> {
        let profiles = self.catalog.list_profiles().await?;
        let lifecycle = self.lifecycle.lock().await;
        self.generation.fetch_add(1, Ordering::AcqRel);
        let profile_fingerprints = profiles
            .iter()
            .map(|profile| (profile.id.clone(), profile.fingerprint.clone()))
            .collect::<HashMap<_, _>>();
        if !profile_fingerprints.contains_key(self.active_profile_id.lock().await.as_str()) {
            let fallback = profiles
                .first()
                .map(|profile| profile.id.clone())
                .unwrap_or_else(|| DEFAULT_EMBEDDED_PROFILE_KEY.to_string());
            *self.active_profile_id.lock().await = fallback;
        }

        let mut runtime_fingerprints = self.runtime_fingerprints.lock().await;
        let mut runtimes = self.runtimes.lock().await;
        let stale_profile_ids = runtimes
            .keys()
            .filter(|profile_id| {
                profile_fingerprints.get(*profile_id) != runtime_fingerprints.get(*profile_id)
            })
            .cloned()
            .collect::<Vec<_>>();
        let stale_runtimes = stale_profile_ids
            .iter()
            .filter_map(|profile_id| {
                runtime_fingerprints.remove(profile_id);
                runtimes.remove(profile_id)
            })
            .collect::<Vec<_>>();
        drop(runtimes);
        drop(runtime_fingerprints);
        self.building_runtimes.lock().await.clear();
        drop(lifecycle);
        for runtime in stale_runtimes {
            runtime.agent.handle().shutdown().await;
        }
        // The declarations may have changed: a resume validates the OAuth
        // servers a client brings against the current ones, not those of
        // the last auth status.
        if self.oauth_servers_read.load(Ordering::Acquire) {
            self.mcp_servers().await;
        }
        Ok(profiles)
    }

    pub async fn reload_profiles_logged(&self) {
        match self.reload_profiles().await {
            Ok(profiles) => info!(profile_count = profiles.len(), "profile catalog reloaded"),
            Err(err) => {
                warn!(error = %err, "failed to reload profile catalog; keeping cached runtimes")
            }
        }
    }

    pub async fn active_profile_id(&self) -> String {
        self.active_profile_id.lock().await.clone()
    }

    pub async fn set_active_profile(&self, profile_id: impl Into<String>) -> Result<()> {
        let profile_id = profile_id.into();
        self.catalog.load_profile(&profile_id).await?;
        *self.active_profile_id.lock().await = profile_id;
        Ok(())
    }

    pub async fn active_runtime(&self) -> Result<Arc<ProfileRuntime>> {
        let profile_id = self.active_profile_id().await;
        self.runtime_for_profile(&profile_id).await
    }

    pub async fn runtime_for_profile(&self, profile_id: &str) -> Result<Arc<ProfileRuntime>> {
        loop {
            if self.shutdown.load(Ordering::Acquire) {
                return Err(anyhow!("profile runtime manager is shut down"));
            }
            // A session may be resumed with a connector of another profile
            // before any client asked for the auth status: the shared list is
            // filled before any runtime is returned or built.
            if !self.oauth_servers_read.load(Ordering::Acquire) {
                self.mcp_servers().await;
            }
            if let Some(runtime) = self.runtimes.lock().await.get(profile_id).cloned() {
                return Ok(runtime);
            }

            // Runtime startup stays outside the cache lock; the per-generation cell coalesces
            // concurrent lookups without blocking unrelated cached profiles.
            let generation = self.generation.load(Ordering::Acquire);
            let cell = self
                .building_runtimes
                .lock()
                .await
                .entry(profile_id.to_string())
                .or_default()
                .clone();
            let runtime = cell
                .get_or_try_init(|| async {
                    let document = self.catalog.load_profile(profile_id).await?;
                    let runtime = Arc::new(
                        build_profile_runtime(
                            document,
                            self.shared_infra.clone(),
                            self.dotagents_workspace.clone(),
                            self.shared_oauth_servers.clone(),
                        )
                        .await?,
                    );
                    if let Some(mesh) = self.mesh_handle() {
                        mesh.attach(&runtime.agent().handle());
                    }
                    Ok::<_, anyhow::Error>(runtime)
                })
                .await?
                .clone();

            let lifecycle = self.lifecycle.lock().await;
            if self.shutdown.load(Ordering::Acquire) {
                drop(lifecycle);
                runtime.agent.handle().shutdown().await;
                return Err(anyhow!("profile runtime manager is shut down"));
            }
            if self.generation.load(Ordering::Acquire) != generation {
                drop(lifecycle);
                runtime.agent.handle().shutdown().await;
                continue;
            }

            self.runtime_fingerprints
                .lock()
                .await
                .insert(profile_id.to_string(), runtime.metadata.fingerprint.clone());
            self.runtimes
                .lock()
                .await
                .insert(profile_id.to_string(), runtime.clone());
            drop(lifecycle);
            return Ok(runtime);
        }
    }

    pub async fn bind_session_to_profile(
        &self,
        session_id: impl Into<String>,
        profile_id: &str,
    ) -> Result<SessionProfileBinding> {
        let runtime = self.runtime_for_profile(profile_id).await?;
        self.bind_session_to_runtime(session_id, &runtime).await
    }

    pub async fn bind_session_to_runtime(
        &self,
        session_id: impl Into<String>,
        runtime: &ProfileRuntime,
    ) -> Result<SessionProfileBinding> {
        let binding = runtime.session_binding();
        self.set_session_binding(session_id, binding.clone())
            .await?;
        Ok(binding)
    }

    pub async fn set_session_binding(
        &self,
        session_id: impl Into<String>,
        binding: SessionProfileBinding,
    ) -> Result<()> {
        let session_id = session_id.into();
        // Serialize persistence and cache publication so a failed write cannot
        // install a memory-only binding or race a successful write in this manager.
        let mut bindings = self.session_bindings.lock().await;
        if let Some(storage) = &self.shared_infra.storage {
            storage
                .session_store()
                .set_session_runtime_binding(
                    &session_id,
                    &binding.profile_id,
                    binding.agent_id.as_deref(),
                    binding.profile_fingerprint.as_deref(),
                    binding.provider_lock_digest.as_deref(),
                    binding.provider_locks_json.as_deref(),
                )
                .await
                .with_context(|| {
                    format!("Failed to persist profile binding for session '{session_id}'")
                })?;
        } else {
            warn!(session_id, profile_id = %binding.profile_id, "session profile binding is memory-only because shared storage is unavailable");
        }
        bindings.insert(session_id, binding);
        Ok(())
    }

    pub async fn session_binding(&self, session_id: &str) -> Option<SessionProfileBinding> {
        if let Some(binding) = self.session_bindings.lock().await.get(session_id).cloned() {
            return Some(binding);
        }

        let Some(storage) = &self.shared_infra.storage else {
            return None;
        };
        let route = match storage
            .session_store()
            .get_session_runtime_binding(session_id)
            .await
        {
            Ok(Some(route)) => route,
            Ok(None) => return None,
            Err(err) => {
                warn!(session_id, error = %err, "failed to read session profile binding");
                return None;
            }
        };
        let runtime = match self.runtime_for_profile(&route.profile_id).await {
            Ok(runtime) => runtime,
            Err(err) => {
                warn!(session_id, profile_id = route.profile_id, error = %err, "ignoring unavailable persisted session profile binding");
                return None;
            }
        };
        let mut binding = runtime.session_binding();
        if let Some(expected) = route.provider_lock_digest.as_deref()
            && binding.provider_lock_digest.as_deref() != Some(expected)
        {
            warn!(
                session_id,
                profile_id = route.profile_id,
                expected_provider_lock = expected,
                current_provider_lock = ?binding.provider_lock_digest,
                "refusing to resume session with a different profile provider lock"
            );
            return None;
        }
        binding.agent_id = route.agent_id;
        binding.profile_fingerprint = route.profile_fingerprint.or(binding.profile_fingerprint);
        binding.provider_locks_json = route.provider_locks_json.or(binding.provider_locks_json);
        self.session_bindings
            .lock()
            .await
            .insert(session_id.to_string(), binding.clone());
        Some(binding)
    }

    /// Give a locally stored session without a usable profile binding a binding.
    ///
    /// Sessions created before profiles existed (or by a config-file run of an
    /// older build) have no persisted binding, and sessions bound to a profile
    /// that no longer exists cannot be routed. Both are adopted by the embedded
    /// `default` profile when present, otherwise by the active profile.
    ///
    /// An existing binding to a profile that is still listed is never
    /// overwritten: if that profile merely fails to load, the error should
    /// surface instead of silently re-routing the session.
    pub async fn adopt_unbound_session(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionProfileBinding>> {
        if let Some(binding) = self.session_binding(session_id).await {
            return Ok(Some(binding));
        }
        let profiles = self.catalog.list_profiles().await?;
        if let Some(storage) = &self.shared_infra.storage
            && let Some(route) = storage
                .session_store()
                .get_session_runtime_binding(session_id)
                .await
                .map_err(|err| anyhow!("Failed to read session profile binding: {err}"))?
        {
            if profiles
                .iter()
                .any(|profile| profile.id == route.profile_id)
            {
                return Ok(None);
            }
            warn!(
                session_id,
                missing_profile = %route.profile_id,
                "session is bound to a profile that is not in the catalog; rebinding"
            );
        }
        let fallback = if profiles
            .iter()
            .any(|profile| profile.id == DEFAULT_EMBEDDED_PROFILE_KEY)
        {
            DEFAULT_EMBEDDED_PROFILE_KEY.to_string()
        } else {
            self.active_profile_id().await
        };
        info!(session_id, profile_id = %fallback, "binding unbound session to fallback profile");
        self.bind_session_to_profile(session_id, &fallback)
            .await
            .map(Some)
    }

    pub async fn materialized_runtimes(&self) -> Vec<Arc<ProfileRuntime>> {
        self.runtimes.lock().await.values().cloned().collect()
    }

    /// Every MCP server declaration across profiles, labelled with its source
    /// (`profile <id>` or `profile <id> (.agents)`). Also refreshes the OAuth
    /// servers shared with the runtimes ([`Self::shared_oauth_servers`]).
    ///
    /// Reads each catalog profile (its `[[mcp]]` entries and the MCP servers
    /// of its `.agents/` layers), so servers are known before a profile
    /// runtime exists, and the running profile runtimes, whose configuration
    /// carries the `.agents/` servers they were actually built with. A profile
    /// that fails to load keeps the declarations last read from it, with a
    /// warning; a catalog that cannot be listed keeps all of them, so one
    /// broken file does not take away the connectors of the others.
    pub async fn mcp_servers(&self) -> Vec<(String, crate::config::McpServerConfig)> {
        // One read at a time: the cache and the shared list are only ever
        // replaced by the read that started last.
        let _read = self.mcp_read.lock().await;
        let mut out = self.catalog_mcp_declarations().await;
        for runtime in self.materialized_runtimes().await {
            let source = querymt_agent_providers::auth::mcp_labels::profile_source(
                runtime.profile_id(),
                Some("running"),
            );
            out.extend(
                runtime
                    .agent()
                    .mcp_server_configs()
                    .into_iter()
                    .map(|server| (source.clone(), server)),
            );
        }
        self.shared_oauth_servers
            .set(out.iter().map(|(_, server)| server.clone()));
        self.oauth_servers_read.store(true, Ordering::Release);
        out
    }

    /// The MCP declarations of each catalog profile (see [`Self::mcp_servers`]).
    async fn catalog_mcp_declarations(&self) -> Vec<(String, crate::config::McpServerConfig)> {
        let cache = || {
            self.catalog_mcp_servers
                .lock()
                .unwrap_or_else(|error| error.into_inner())
        };
        let profiles = match self.catalog.list_profiles().await {
            Ok(profiles) => profiles,
            Err(error) => {
                warn!(
                    error = %format!("{error:#}"),
                    "cannot list profiles for MCP servers; keeping the servers last read"
                );
                return cache()
                    .values()
                    .flat_map(|servers| servers.iter().cloned())
                    .collect();
            }
        };
        // `None`: the profile could not be read; what the cache holds for it
        // when this read is published stands.
        let mut fresh = Vec::with_capacity(profiles.len());
        for metadata in profiles {
            let servers = match self.catalog.load_profile(&metadata.id).await {
                Ok(document) => Some(self.profile_mcp_servers(&metadata.id, &document.config)),
                Err(error) => {
                    warn!(
                        profile_id = %metadata.id,
                        error = %format!("{error:#}"),
                        "cannot load profile for MCP servers; keeping the servers last read"
                    );
                    None
                }
            };
            fresh.push((metadata.id, servers));
        }
        // Profiles no longer listed are dropped; one that failed to load
        // keeps what was last read from it.
        let mut cache = cache();
        let listed: std::collections::HashSet<&str> =
            fresh.iter().map(|(id, _)| id.as_str()).collect();
        cache.retain(|id, _| listed.contains(id.as_str()));
        let mut out = Vec::new();
        for (id, servers) in fresh {
            if let Some(servers) = servers {
                cache.insert(id.clone(), servers);
            }
            if let Some(servers) = cache.get(&id) {
                out.extend(servers.iter().cloned());
            }
        }
        out
    }

    /// Ids and settings of the listed profiles whose configuration enables
    /// managed worktrees, in catalog order. Reads the catalog only, so no
    /// runtime is built; a profile that fails to load is skipped with a
    /// warning.
    pub async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)> {
        let profiles = match self.catalog.list_profiles().await {
            Ok(profiles) => profiles,
            Err(error) => {
                warn!(error = %format!("{error:#}"), "cannot list profiles for workspace support");
                return Vec::new();
            }
        };
        let mut out = Vec::new();
        for metadata in profiles {
            match self.catalog.load_profile(&metadata.id).await {
                Ok(document) => {
                    let settings = document.config.workspace_settings();
                    if settings.enabled {
                        out.push((metadata.id, settings.clone()));
                    }
                }
                Err(error) => warn!(
                    profile_id = %metadata.id,
                    error = %format!("{error:#}"),
                    "skipping profile while collecting workspace support"
                ),
            }
        }
        out
    }

    /// `[[mcp]]` servers of a profile configuration plus its `.agents/` ones.
    fn profile_mcp_servers(
        &self,
        profile_id: &str,
        config: &Config,
    ) -> Vec<(String, crate::config::McpServerConfig)> {
        let source = querymt_agent_providers::auth::mcp_labels::profile_source(profile_id, None);
        let mut out: Vec<_> = config
            .mcp_servers()
            .map(|server| (source.clone(), server.clone()))
            .collect();
        let mut options = crate::dotagents::load_options(config.dotagents());
        if let Some(workspace) = config.cwd().or(self.dotagents_workspace.as_deref()) {
            options = options.with_workspace_fallback(workspace);
        }
        match crate::dotagents::resolve_for_builder(None, Some(options), None) {
            Ok(Some(manifest)) => {
                let dotagents_source = querymt_agent_providers::auth::mcp_labels::profile_source(
                    profile_id,
                    Some(".agents"),
                );
                out.extend(
                    crate::dotagents::DotagentsMcpPlan::from_manifest(&manifest)
                        .servers
                        .into_iter()
                        .map(|server| (dotagents_source.clone(), server)),
                );
            }
            Ok(None) => {}
            Err(error) => warn!(
                profile_id,
                error = %error,
                "skipping .agents MCP servers of profile"
            ),
        }
        out
    }

    /// Set the workspace used to derive `<workspace>/.agents/` for profile runtimes.
    ///
    /// This only supplies the protocol workspace context; the TOML profile
    /// catalog is never asked to parse protocol profiles. Profile settings that
    /// already select a `workspace` or `workspace_root` keep precedence.
    pub fn with_dotagents_workspace(mut self, workspace: impl Into<PathBuf>) -> Self {
        self.dotagents_workspace = Some(workspace.into());
        self
    }

    /// The protocol workspace threaded into profile runtime construction.
    pub fn dotagents_workspace(&self) -> Option<&Path> {
        self.dotagents_workspace.as_deref()
    }

    pub fn start_profile_watcher(self: &Arc<Self>) -> Option<RecommendedWatcher> {
        let roots = self.catalog.watch_roots();
        if roots.is_empty() {
            return None;
        }

        let manager = self.clone();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<notify::Result<notify::Event>>();
        let mut watcher = match notify::recommended_watcher(move |event| {
            let _ = tx.send(event);
        }) {
            Ok(watcher) => watcher,
            Err(err) => {
                warn!(error = %err, "failed to create profile watcher");
                return None;
            }
        };

        let mut watched_roots = 0usize;
        for root in roots {
            if let Err(err) = std::fs::create_dir_all(&root) {
                warn!(path = %root.display(), error = %err, "failed to create profile watch root");
                continue;
            }
            if let Err(err) = watcher.watch(&root, RecursiveMode::NonRecursive) {
                warn!(path = %root.display(), error = %err, "failed to watch profile directory");
                continue;
            }
            watched_roots += 1;
        }

        if watched_roots == 0 {
            return None;
        }

        tokio::spawn(async move {
            let debounce = Duration::from_millis(350);
            while let Some(event) = rx.recv().await {
                match event {
                    Ok(event) if should_reload_profiles(&event) => {
                        debug!(?event.kind, "profile file change detected");
                        while tokio::time::timeout(debounce, rx.recv()).await.is_ok() {}
                        manager.reload_profiles_logged().await;
                    }
                    Ok(_) => {}
                    Err(err) => warn!(error = %err, "profile watcher error"),
                }
            }
        });

        Some(watcher)
    }

    #[cfg(feature = "remote")]
    pub fn set_mesh_handle(&self, mesh: crate::agent::remote::MeshHandle) {
        self.set_mesh_attach(Arc::new(crate::agent::remote::peer_routing::MeshMembers(
            mesh,
        )));
    }

    #[cfg(feature = "remote")]
    fn set_mesh_attach(&self, mesh: Arc<dyn querymt_agent_kernel::extension::MeshAttach>) {
        *self.mesh.lock().expect("profile mesh mutex poisoned") = Some(mesh);
    }

    fn mesh_handle(&self) -> Option<Arc<dyn querymt_agent_kernel::extension::MeshAttach>> {
        self.mesh
            .lock()
            .expect("profile mesh mutex poisoned")
            .clone()
    }

    #[cfg(feature = "remote")]
    pub async fn set_mesh(&self, mesh: crate::agent::remote::MeshHandle) {
        self.set_mesh_attached(Arc::new(crate::agent::remote::peer_routing::MeshMembers(
            mesh,
        )))
        .await;
    }

    #[cfg(feature = "remote")]
    async fn set_mesh_attached(&self, mesh: Arc<dyn querymt_agent_kernel::extension::MeshAttach>) {
        self.set_mesh_attach(mesh.clone());
        for runtime in self.runtimes.lock().await.values() {
            mesh.attach(&runtime.agent().handle());
        }
    }

    pub async fn forget_session_binding(&self, session_id: &str) -> Option<SessionProfileBinding> {
        let removed = self.session_bindings.lock().await.remove(session_id);
        if let Some(storage) = &self.shared_infra.storage
            && let Err(err) = storage
                .session_store()
                .remove_profile_binding(session_id)
                .await
        {
            warn!(session_id, error = %err, "failed to remove session profile binding");
        }
        removed
    }

    pub async fn shutdown(&self) {
        let lifecycle = self.lifecycle.lock().await;
        self.shutdown.store(true, Ordering::Release);
        self.generation.fetch_add(1, Ordering::AcqRel);
        let runtimes = std::mem::take(&mut *self.runtimes.lock().await);
        drop(lifecycle);
        for runtime in runtimes.into_values() {
            runtime.agent.handle().shutdown().await;
        }
    }

    #[cfg(test)]
    async fn cached_runtime_count(&self) -> usize {
        self.runtimes.lock().await.len()
    }

    #[cfg(test)]
    async fn building_runtime_count(&self) -> usize {
        self.building_runtimes.lock().await.len()
    }
}

#[async_trait]
impl<C> ProfileRuntimeHost for ProfileRuntimeManager<C>
where
    C: ProfileCatalog + 'static,
{
    async fn list_profiles(&self) -> Result<Vec<ProfileMetadata>> {
        ProfileRuntimeManager::list_profiles(self).await
    }

    async fn active_profile_id(&self) -> String {
        ProfileRuntimeManager::active_profile_id(self).await
    }

    async fn set_active_profile(&self, profile_id: &str) -> Result<()> {
        ProfileRuntimeManager::set_active_profile(self, profile_id).await
    }

    async fn active_runtime(&self) -> Result<Arc<ProfileRuntimeView>> {
        Ok(ProfileRuntimeManager::active_runtime(self).await?.view())
    }

    async fn runtime_for_profile(&self, profile_id: &str) -> Result<Arc<ProfileRuntimeView>> {
        Ok(ProfileRuntimeManager::runtime_for_profile(self, profile_id)
            .await?
            .view())
    }

    async fn bind_session_to_runtime(
        &self,
        session_id: &str,
        runtime: &ProfileRuntimeView,
    ) -> Result<SessionProfileBinding> {
        let binding = runtime.session_binding();
        ProfileRuntimeManager::set_session_binding(self, session_id, binding.clone()).await?;
        Ok(binding)
    }

    async fn set_session_binding(
        &self,
        session_id: &str,
        binding: SessionProfileBinding,
    ) -> Result<()> {
        ProfileRuntimeManager::set_session_binding(self, session_id, binding).await
    }

    async fn session_binding(&self, session_id: &str) -> Option<SessionProfileBinding> {
        ProfileRuntimeManager::session_binding(self, session_id).await
    }

    async fn adopt_unbound_session(
        &self,
        session_id: &str,
    ) -> Result<Option<SessionProfileBinding>> {
        ProfileRuntimeManager::adopt_unbound_session(self, session_id).await
    }

    async fn materialized_runtimes(&self) -> Vec<Arc<ProfileRuntimeView>> {
        ProfileRuntimeManager::materialized_runtimes(self)
            .await
            .iter()
            .map(|runtime| runtime.view())
            .collect()
    }

    async fn mcp_servers(&self) -> Vec<(String, crate::config::McpServerConfig)> {
        ProfileRuntimeManager::mcp_servers(self).await
    }

    async fn workspace_profiles(&self) -> Vec<(String, crate::config::WorkspaceSettings)> {
        ProfileRuntimeManager::workspace_profiles(self).await
    }

    async fn forget_session_binding(&self, session_id: &str) -> Option<SessionProfileBinding> {
        ProfileRuntimeManager::forget_session_binding(self, session_id).await
    }

    async fn shutdown(&self) {
        ProfileRuntimeManager::shutdown(self).await
    }
}

impl ProfileRuntimeManager<Arc<dyn ProfileCatalog>> {
    pub async fn with_default_infra_boxed(
        catalog: Arc<dyn ProfileCatalog>,
        active_profile_id: impl Into<String>,
    ) -> Result<Self> {
        Ok(Self::with_infra_boxed(
            catalog,
            active_profile_id,
            AgentInfra::default_shared().await?,
        ))
    }

    pub fn with_infra_boxed(
        catalog: Arc<dyn ProfileCatalog>,
        active_profile_id: impl Into<String>,
        shared_infra: AgentInfra,
    ) -> Self {
        Self::with_infra(catalog, active_profile_id, shared_infra)
    }

    pub fn with_runtime(
        catalog: Arc<dyn ProfileCatalog>,
        shared_infra: AgentInfra,
        runtime: ProfileRuntime,
    ) -> Self {
        let profile_id = runtime.profile_id().to_string();
        let fingerprint = runtime.metadata.fingerprint.clone();
        // The prebuilt runtime's list becomes the shared one.
        let shared_oauth_servers = runtime.agent.handle().config.shared_oauth_servers.clone();
        Self {
            catalog,
            shared_infra,
            shared_oauth_servers,
            active_profile_id: Mutex::new(profile_id.clone()),
            runtimes: Mutex::new(HashMap::from([(profile_id.clone(), Arc::new(runtime))])),
            building_runtimes: Mutex::new(HashMap::new()),
            runtime_fingerprints: Mutex::new(HashMap::from([(profile_id, fingerprint)])),
            session_bindings: Mutex::new(HashMap::new()),
            shutdown: AtomicBool::new(false),
            generation: AtomicU64::new(0),
            lifecycle: Mutex::new(()),
            dotagents_workspace: None,
            oauth_servers_read: AtomicBool::new(false),
            catalog_mcp_servers: StdMutex::new(BTreeMap::new()),
            mcp_read: Mutex::new(()),
            mesh: StdMutex::new(None),
        }
    }
}

async fn build_profile_runtime(
    document: ProfileDocument,
    mut shared_infra: AgentInfra,
    dotagents_workspace: Option<PathBuf>,
    shared_oauth_servers: crate::agent::mcp::SharedOAuthServers,
) -> Result<ProfileRuntime> {
    let metadata = document.metadata;
    let provider_lock = if document.provider_mode == ProfileProviderMode::Legacy {
        None
    } else {
        let registry = provision_profile_registry(
            document.provider_mode,
            &document.providers,
            shared_infra.plugin_registry.clone(),
        )?;
        let lock = resolved_profile_provider_lock(document.provider_mode, &registry.config)?;
        shared_infra.plugin_registry = registry;
        lock
    };
    // Thread the protocol workspace through the normal builder so the runtime
    // picks up `<workspace>/.agents/` without the TOML profile catalog needing
    // to understand protocol profiles.
    let builder =
        Agent::builder_from_config_value(document.config, dotagents_workspace.as_deref())?;
    let agent = builder
        .with_profile_id(metadata.id.clone())
        .with_profile_provider_check(document.provider_mode)
        .with_shared_oauth_servers(shared_oauth_servers)
        .infra(shared_infra)
        .build()
        .await?;

    Ok(ProfileRuntime {
        metadata,
        agent,
        provider_lock,
    })
}

fn resolved_profile_provider_lock(
    mode: ProfileProviderMode,
    config: &PluginConfig,
) -> Result<Option<ResolvedProfileProviderLock>> {
    if mode == ProfileProviderMode::Legacy {
        return Ok(None);
    }
    let entries = config
        .providers
        .iter()
        .map(|provider| {
            (
                provider.name.clone(),
                ResolvedProviderLockEntry {
                    logical_name: provider.name.clone(),
                    factory: provider
                        .factory
                        .clone()
                        .unwrap_or_else(|| provider.name.clone()),
                    artifact: provider.path.clone(),
                    kind: provider.kind.clone().unwrap_or_default(),
                    plugin_api: provider.plugin_api,
                    features: provider.features.clone(),
                    signer: provider.signer.clone(),
                },
            )
        })
        .collect::<BTreeMap<_, _>>();
    let canonical = serde_json::to_vec(&entries)?;
    Ok(Some(ResolvedProfileProviderLock {
        digest: format!("sha256:{}", hex::encode(Sha256::digest(canonical))),
        providers: entries,
    }))
}

fn provision_profile_registry(
    mode: ProfileProviderMode,
    providers: &BTreeMap<String, ProfileProviderRequirement>,
    global: Arc<PluginRegistry>,
) -> Result<Arc<PluginRegistry>> {
    let mut entries = providers
        .iter()
        .map(|(logical_name, requirement)| ProviderConfig {
            name: logical_name.clone(),
            path: requirement.artifact.clone(),
            config: None,
            locked: true,
            factory: Some(requirement.factory.clone()),
            plugin_api: requirement.plugin_api,
            kind: Some(requirement.kind.clone()),
            features: requirement.features.clone(),
            signer: requirement.signer.clone(),
            signature_policy: Default::default(),
        })
        .collect::<Vec<_>>();
    if mode == ProfileProviderMode::Overlay {
        entries.extend(
            global
                .config
                .providers
                .iter()
                .filter(|entry| !providers.contains_key(&entry.name))
                .cloned(),
        );
    }
    let config = PluginConfig {
        providers: entries,
        #[cfg(feature = "plugin-loaders")]
        oci: global.config.oci.clone(),
    };
    let registry = PluginRegistry::from_config_with_cache_path(config, global.cache_path.clone())?;
    #[cfg(feature = "plugin-loaders")]
    let registry = registry.with_dynamic_loaders();
    Ok(Arc::new(registry))
}

fn should_reload_profiles(event: &notify::Event) -> bool {
    use notify::EventKind::{Create, Modify, Remove};
    use notify::event::{MetadataKind, ModifyKind};

    let mutates_profile = match event.kind {
        Create(_) | Remove(_) => true,
        Modify(ModifyKind::Metadata(MetadataKind::AccessTime)) => false,
        Modify(_) => true,
        _ => false,
    };
    mutates_profile && event.paths.iter().any(|path| is_profile_toml_path(path))
}

fn is_profile_toml_path(path: &Path) -> bool {
    path.extension().and_then(|ext| ext.to_str()) == Some("toml")
}

fn list_local_profiles(dir: &Path) -> Result<Vec<ProfileMetadata>> {
    if !dir.exists() {
        return Ok(Vec::new());
    }

    if !dir.is_dir() {
        return Err(anyhow!("local profile path is not a directory"));
    }

    let mut profiles = BTreeMap::new();
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|ext| ext.to_str()) != Some("toml") {
            continue;
        }

        let Some(stem) = path.file_stem().and_then(|stem| stem.to_str()) else {
            continue;
        };

        let content = std::fs::read_to_string(&path)?;
        let fingerprint = profile_file_fingerprint(&path, &content);
        let file_meta = parse_profile_file_metadata(&content)?.unwrap_or_default();
        let id = file_meta.id.unwrap_or_else(|| stem.to_string());
        let name = file_meta.name.unwrap_or_else(|| id.clone());
        let metadata = ProfileMetadata {
            id,
            name,
            description: file_meta.description,
            tags: file_meta.tags,
            source: ProfileSource::LocalPath { path: path.clone() },
            config_kind: infer_config_kind_from_toml(&content).ok().flatten(),
            fingerprint: Some(fingerprint),
        };
        profiles.insert(path, metadata);
    }

    Ok(profiles.into_values().collect())
}

fn profile_file_fingerprint(path: &Path, content: &str) -> String {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    content.hash(&mut hasher);
    if let Ok(metadata) = std::fs::metadata(path) {
        metadata.len().hash(&mut hasher);
        if let Ok(modified) = metadata.modified()
            && let Ok(duration) = modified.duration_since(UNIX_EPOCH)
        {
            duration.as_nanos().hash(&mut hasher);
        }
    }
    format!("{:016x}", hasher.finish())
}

fn parse_profile_file_metadata(content: &str) -> Result<Option<ProfileFileMetadata>> {
    let envelope: ProfileMetadataEnvelope = toml::from_str(content)?;
    Ok(envelope.profile)
}

fn infer_config_kind_from_toml(content: &str) -> Result<Option<ProfileConfigKind>> {
    let value: toml::Value = toml::from_str(content)?;
    if value.get("agent").is_some() {
        Ok(Some(ProfileConfigKind::Single))
    } else if value.get("quorum").is_some() || value.get("planner").is_some() {
        Ok(Some(ProfileConfigKind::Quorum))
    } else {
        Ok(None)
    }
}

fn source_sort_key(source: &ProfileSource) -> String {
    source.storage_label()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(feature = "remote")]
    use crate::agent::remote::test_helpers::fixtures::{get_test_mesh, random_node_id};
    use crate::session::sqlite_storage::SqliteStorage;
    use crate::test_utils::empty_plugin_registry;
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;
    use tokio::sync::Notify;

    #[cfg(feature = "remote")]
    use std::time::Duration;

    fn temp_profile_dir() -> tempfile::TempDir {
        tempfile::Builder::new()
            .prefix("querymt-profiles-")
            .tempdir()
            .expect("failed to create temp profile dir")
    }

    fn write_profile(dir: &Path, name: &str, content: &str) -> PathBuf {
        let path = dir.join(name);
        std::fs::write(&path, content).expect("failed to write temp profile");
        path
    }

    async fn test_infra() -> (AgentInfra, tempfile::TempDir) {
        let (registry, temp_dir) = empty_plugin_registry().expect("empty registry");
        let storage = Arc::new(
            SqliteStorage::connect(":memory:".into())
                .await
                .expect("in-memory storage"),
        );
        (
            AgentInfra {
                plugin_registry: Arc::new(registry),
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            },
            temp_dir,
        )
    }

    #[cfg(feature = "remote")]
    async fn remote_provider_call_error(runtime: &ProfileRuntime) -> String {
        let exec_config = crate::session::store::SessionExecutionConfig::default();
        let provider = &runtime.agent().handle().config.provider;
        let session_handle = provider
            .create_session(None, None, &exec_config)
            .await
            .expect("create session");
        let session_id = session_handle.session().public_id.clone();
        runtime
            .agent()
            .storage_backend()
            .session_store()
            .set_session_provider_node_id(&session_id, Some(&random_node_id()))
            .await
            .expect("set provider_node_id");

        // Remote providers negotiate their contract while being built, so an
        // unknown peer fails here rather than on the first chat call.
        let session_handle = provider
            .with_session(&session_id)
            .await
            .expect("load session");
        match session_handle.provider().await {
            Err(error) => error.to_string(),
            Ok(_) => panic!("expected mesh negotiation to fail for an unknown peer"),
        }
    }

    const PINNED_LLAMA: &str = r#"
[profile.providers.llama_cpp]
artifact = "oci://ghcr.io/querymt/llama-cpp@sha256:35b306b544905162426a5a6f23f6676a0fe2f846fd7bc82e394c5fa83f01b45f"
factory = "llama_cpp"
kind = "native"
features = ["cuda12.9"]
"#;

    /// Global registry for the provider checks: `global_providers` names
    /// entries of the host's `providers.toml` (never loaded).
    fn global_registry(global_providers: &[&str]) -> (Arc<PluginRegistry>, tempfile::TempDir) {
        let temp_dir = tempfile::TempDir::new().expect("temp dir");
        let mut content = String::from("providers = [\n");
        for name in global_providers {
            content.push_str(&format!(
                "  {{ name = \"{name}\", path = \"{name}.wasm\" }},\n"
            ));
        }
        content.push_str("]\n");
        let path = temp_dir.path().join("providers.toml");
        std::fs::write(&path, content).expect("providers.toml");
        let registry = PluginRegistry::from_path(&path).expect("global registry");
        (Arc::new(registry), temp_dir)
    }

    /// Runs the provider checks a profile goes through, from catalog load to
    /// runtime build, without starting the runtime.
    async fn check_profile_providers(content: &str, global_providers: &[&str]) -> Result<()> {
        let metadata = parse_profile_file_metadata(content)?.expect("[profile] table");
        let config =
            crate::config::load_config(crate::config::ConfigSource::Toml(content.to_string()))
                .await?;
        validate_profile_provider_requirements("p", &metadata.providers)?;
        let (global, _dir) = global_registry(global_providers);
        let registry = if metadata.provider_mode == ProfileProviderMode::Legacy {
            global
        } else {
            provision_profile_registry(metadata.provider_mode, &metadata.providers, global)?
        };
        let builder = Agent::builder_from_config_value(config, None)?;
        ensure_profile_providers_resolvable(
            "p",
            metadata.provider_mode,
            &builder.provider_references(),
            &builder.peer_delegate_ids(),
            &registry,
        )
    }

    /// A provider type with a build (`<base>+<build>`) works as the `factory` of a
    /// profile pin and of a provider lock (add-model-recipes 13.1).
    #[tokio::test]
    async fn provider_type_with_build_resolves_in_a_profile_lock() {
        let pinned =
            PINNED_LLAMA.replace("factory = \"llama_cpp\"", "factory = \"llama_cpp+probe\"");
        let content = format!(
            "[profile]\nid = \"locked\"\nprovider_mode = \"locked\"\n{pinned}\n\
             [agent]\nprovider = \"llama_cpp\"\nmodel = \"model.gguf\"\n"
        );
        check_profile_providers(&content, &[])
            .await
            .expect("a build type is a valid profile factory");

        let config = PluginConfig {
            providers: vec![ProviderConfig {
                name: "fubar".into(),
                path: "/tmp/libx.so".into(),
                config: None,
                locked: false,
                factory: Some("llama_cpp+probe".into()),
                plugin_api: None,
                kind: None,
                features: Vec::new(),
                signer: None,
                signature_policy: Default::default(),
            }],
            #[cfg(feature = "plugin-loaders")]
            oci: None,
        };
        let lock = resolved_profile_provider_lock(ProfileProviderMode::Locked, &config)
            .expect("lock")
            .expect("locked mode has a lock");
        assert_eq!(lock.providers["fubar"].factory, "llama_cpp+probe");
    }

    #[tokio::test]
    async fn locked_profile_requires_declared_digest_pinned_provider() {
        let content = format!(
            "[profile]\nid = \"locked\"\nprovider_mode = \"locked\"\n{PINNED_LLAMA}\n\
             [agent]\nprovider = \"llama_cpp\"\nmodel = \"model.gguf\"\n"
        );
        check_profile_providers(&content, &[])
            .await
            .expect("valid locked profile");
    }

    #[tokio::test]
    async fn locked_profile_rejects_undeclared_root_provider() {
        let content = "[profile]\nid = \"locked\"\nprovider_mode = \"locked\"\n\n\
                       [agent]\nprovider = \"llama_cpp\"\nmodel = \"model.gguf\"\n";
        let error = check_profile_providers(content, &["llama_cpp"])
            .await
            .expect_err("undeclared provider must be rejected");
        assert!(
            error
                .to_string()
                .contains("agent.provider refers to undeclared provider 'llama_cpp'"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn locked_single_agent_profile_checks_delegates_and_summary() {
        let profile =
            format!("[profile]\nid = \"locked\"\nprovider_mode = \"locked\"\n{PINNED_LLAMA}\n");
        let root = "[agent]\nprovider = \"llama_cpp\"\nmodel = \"model.gguf\"\n";
        let cases = [
            (
                "[[delegates]]\nid = \"coder\"\nprovider = \"openai\"\nmodel = \"gpt\"\n",
                "delegate 'coder' provider refers to undeclared provider 'openai'",
            ),
            (
                "[[delegates]]\nid = \"coder\"\nprovider = \"llama_cpp\"\nmodel = \"model.gguf\"\n\
                 [delegates.execution.compaction]\nprovider = \"openai\"\nmodel = \"gpt\"\n",
                "delegate 'coder' execution.compaction.provider refers to undeclared provider 'openai'",
            ),
            (
                "[agent.delegation.summary]\nprovider = \"openai\"\nmodel = \"gpt\"\n",
                "delegation summary provider refers to undeclared provider 'openai'",
            ),
        ];
        for (extra, expected) in cases {
            // `[agent.*]` sub-tables must follow `[agent]`; `[[delegates]]` may too.
            let content = format!("{profile}{root}{extra}");
            let error = check_profile_providers(&content, &["openai"])
                .await
                .expect_err(expected);
            assert!(error.to_string().contains(expected), "{error}");
        }

        // A disabled summarizer never resolves its provider.
        let content = format!(
            "{profile}{root}[agent.delegation.summary]\nprovider = \"openai\"\nmodel = \"gpt\"\nenabled = false\n"
        );
        check_profile_providers(&content, &[])
            .await
            .expect("a disabled summarizer is not a reference");

        // Every reference declared: accepted.
        let content = format!(
            "{profile}{root}[agent.delegation.summary]\nprovider = \"llama_cpp\"\nmodel = \"m\"\n\
             [[delegates]]\nid = \"coder\"\nprovider = \"llama_cpp\"\nmodel = \"m\"\n"
        );
        check_profile_providers(&content, &[])
            .await
            .expect("fully declared profile");
    }

    #[tokio::test]
    async fn locked_quorum_profile_checks_delegates() {
        let content = format!(
            "[profile]\nid = \"locked\"\nprovider_mode = \"locked\"\n{PINNED_LLAMA}\n\
             [quorum]\n\n[planner]\nprovider = \"llama_cpp\"\nmodel = \"m\"\n\n\
             [[delegates]]\nid = \"coder\"\nprovider = \"openai\"\nmodel = \"gpt\"\n"
        );
        let error = check_profile_providers(&content, &["openai"])
            .await
            .expect_err("undeclared delegate provider must be rejected");
        assert!(
            error
                .to_string()
                .contains("delegate 'coder' provider refers to undeclared provider 'openai'"),
            "{error}"
        );
    }

    #[tokio::test]
    async fn overlay_profile_accepts_global_and_rejects_unknown_providers() {
        let profile =
            format!("[profile]\nid = \"overlay\"\nprovider_mode = \"overlay\"\n{PINNED_LLAMA}\n");
        let content = format!(
            "{profile}[agent]\nprovider = \"llama_cpp\"\nmodel = \"m\"\n\n\
             [[delegates]]\nid = \"coder\"\nprovider = \"openai\"\nmodel = \"gpt\"\n"
        );
        check_profile_providers(&content, &["openai"])
            .await
            .expect("a global provider is available to an overlay profile");

        let error = check_profile_providers(&content, &[])
            .await
            .expect_err("an unknown provider must be rejected");
        assert!(
            error.to_string().contains(
                "delegate 'coder' provider refers to provider 'openai', which is neither declared"
            ),
            "{error}"
        );
    }

    #[tokio::test]
    async fn legacy_profile_skips_the_provider_check() {
        let content = "[profile]\nid = \"legacy\"\n\n[agent]\nprovider = \"anywhere\"\nmodel = \"m\"\n\n\
                       [[delegates]]\nid = \"coder\"\nprovider = \"on-the-mesh\"\nmodel = \"m\"\n";
        check_profile_providers(content, &[])
            .await
            .expect("legacy profiles resolve providers lazily, possibly on the mesh");
    }

    #[tokio::test]
    async fn locked_profile_ignores_summary_when_delegation_is_off() {
        let profile =
            format!("[profile]\nid = \"locked\"\nprovider_mode = \"locked\"\n{PINNED_LLAMA}\n");

        // `[quorum] delegation = false`: the summarizer is never built.
        let content = format!(
            "{profile}[quorum]\ndelegation = false\n\n\
             [quorum.delegation_summary]\nprovider = \"openai\"\nmodel = \"gpt\"\n\n\
             [planner]\nprovider = \"llama_cpp\"\nmodel = \"m\"\n"
        );
        check_profile_providers(&content, &[])
            .await
            .expect("an unused summarizer is not a reference");

        // A root tool selection without `delegate` turns delegation off too.
        let content = format!(
            "{profile}[agent]\nprovider = \"llama_cpp\"\nmodel = \"m\"\ntools = [\"read_tool\"]\n\n\
             [agent.delegation.summary]\nprovider = \"openai\"\nmodel = \"gpt\"\n"
        );
        check_profile_providers(&content, &[])
            .await
            .expect("an unused summarizer is not a reference");

        // With `delegate` admitted, the same summarizer is checked.
        let content = format!(
            "{profile}[agent]\nprovider = \"llama_cpp\"\nmodel = \"m\"\ntools = [\"delegate\"]\n\n\
             [agent.delegation.summary]\nprovider = \"openai\"\nmodel = \"gpt\"\n"
        );
        let error = check_profile_providers(&content, &[])
            .await
            .expect_err("an active summarizer must be declared");
        assert!(
            error
                .to_string()
                .contains("delegation summary provider refers to undeclared provider 'openai'"),
            "{error}"
        );
    }

    /// Builds an overlay profile runtime whose base root provider, `openai`,
    /// is unavailable and whose `.agents` preset `fast` selects `mock`.
    /// `mock` is registered only when `register_mock` is set.
    async fn build_overlay_profile_with_preset(register_mock: bool) -> Result<()> {
        let workspace = tempfile::TempDir::new()?;
        let agents = workspace.path().join(".agents");
        std::fs::create_dir_all(&agents)?;
        std::fs::write(
            agents.join("models.json"),
            r#"{ "models": { "fast": { "provider": "mock", "model": "m" } } }"#,
        )?;
        let content = format!(
            "[profile]\nid = \"overlay\"\nprovider_mode = \"overlay\"\n{PINNED_LLAMA}\n\
             [agent]\nprovider = \"openai\"\nmodel = \"gpt\"\n\n\
             [dotagents]\nenabled = true\nglobal_enabled = false\nselected_model_preset = \"fast\"\n"
        );
        let metadata = parse_profile_file_metadata(&content)?.expect("[profile] table");
        let config =
            crate::config::load_config(crate::config::ConfigSource::Toml(content.clone())).await?;
        let (global, _dir) = global_registry(&[]);
        let registry =
            provision_profile_registry(metadata.provider_mode, &metadata.providers, global)?;
        if register_mock {
            crate::test_utils::register_mock_provider(&registry);
        }
        let storage = Arc::new(
            crate::session::sqlite_storage::SqliteStorage::connect(":memory:".into()).await?,
        );
        let agent = Agent::builder_from_config_value(config, Some(workspace.path()))?
            .with_profile_id("overlay")
            .with_profile_provider_check(metadata.provider_mode)
            .infra(AgentInfra {
                plugin_registry: registry,
                storage: Some(storage),
                session_mcp_attachment_source: None,
                event_fanout: None,
            })
            .build()
            .await?;
        agent.shutdown().await;
        Ok(())
    }

    #[tokio::test]
    async fn overlay_profile_checks_the_root_model_after_the_preset() {
        build_overlay_profile_with_preset(true)
            .await
            .expect("an applied preset replaces the unavailable base provider");

        // The preset's provider is unavailable, so the base configuration
        // stays in effect (compatibility mode) and its provider is checked.
        let error = build_overlay_profile_with_preset(false)
            .await
            .expect_err("the base provider is unavailable");
        assert!(
            error
                .to_string()
                .contains("agent.provider refers to provider 'openai', which is neither declared"),
            "{error}"
        );
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn locked_profile_ignores_peer_delegates_when_delegation_is_off() {
        let content = format!(
            "[profile]\nid = \"locked\"\nprovider_mode = \"locked\"\n{PINNED_LLAMA}\n\
             [quorum]\ndelegation = false\n\n[planner]\nprovider = \"llama_cpp\"\nmodel = \"m\"\n\n\
             [mesh]\nenabled = true\n\n\
             [[delegates]]\nid = \"coder\"\nprovider = \"llama_cpp\"\nmodel = \"m\"\npeer = \"gpu-box\"\n"
        );
        check_profile_providers(&content, &[])
            .await
            .expect("peer routing is not set up when delegation is off");
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn locked_profile_rejects_peer_delegates() {
        let content = format!(
            "[profile]\nid = \"locked\"\nprovider_mode = \"locked\"\n{PINNED_LLAMA}\n\
             [agent]\nprovider = \"llama_cpp\"\nmodel = \"m\"\n\n[mesh]\nenabled = true\n\n\
             [[delegates]]\nid = \"coder\"\nprovider = \"llama_cpp\"\nmodel = \"m\"\npeer = \"gpu-box\"\n"
        );
        let error = check_profile_providers(&content, &[])
            .await
            .expect_err("a peer delegate cannot use pinned providers");
        assert!(
            error
                .to_string()
                .contains("delegate 'coder' routes its model calls to a mesh peer"),
            "{error}"
        );
    }

    #[test]
    fn profile_requirements_reject_mutable_tag_and_empty_image() {
        let mut providers = BTreeMap::new();
        providers.insert(
            "other".to_string(),
            ProfileProviderRequirement {
                artifact: "oci://ghcr.io/querymt/llama-cpp:latest".to_string(),
                factory: "llama_cpp".to_string(),
                kind: "native".to_string(),
                plugin_api: None,
                features: Vec::new(),
                signer: None,
            },
        );
        let error = validate_profile_provider_requirements("locked", &providers)
            .expect_err("tag must be rejected");
        assert!(error.to_string().contains("immutable @sha256"));

        providers.clear();
        providers.insert(
            "llama_cpp".to_string(),
            ProfileProviderRequirement {
                artifact: format!("oci://@sha256:{}", "a".repeat(64)),
                factory: "llama_cpp".to_string(),
                kind: "native".to_string(),
                plugin_api: None,
                features: Vec::new(),
                signer: None,
            },
        );
        let error = validate_profile_provider_requirements("locked", &providers)
            .expect_err("empty OCI image reference must be rejected");
        assert!(error.to_string().contains("empty OCI image reference"));
    }

    #[test]
    fn profile_metadata_builds_session_binding() {
        let metadata = ProfileMetadata {
            id: "alpha".to_string(),
            name: "Alpha".to_string(),
            description: None,
            tags: Vec::new(),
            source: ProfileSource::Embedded {
                key: "default".to_string(),
            },
            config_kind: Some(ProfileConfigKind::Single),
            fingerprint: Some("fp-1".to_string()),
        };

        let binding = metadata.session_binding();

        assert_eq!(binding.profile_id, "alpha");
        assert_eq!(binding.profile_fingerprint.as_deref(), Some("fp-1"));
        assert_eq!(binding.profile_source.as_deref(), Some("embedded:default"));
        assert_eq!(binding.profile_config_kind.as_deref(), Some("single"));
    }

    #[tokio::test]
    async fn embedded_default_lists_and_loads() {
        let catalog = LocalProfileCatalog::default();
        let profiles = catalog.list_profiles().await.expect("profiles should list");
        let default = profiles
            .iter()
            .find(|profile| profile.id == DEFAULT_EMBEDDED_PROFILE_KEY)
            .expect("default profile should be listed");
        assert_eq!(default.config_kind, Some(ProfileConfigKind::Single));
        assert!(matches!(default.source, ProfileSource::Embedded { .. }));

        let document = catalog
            .load_profile(DEFAULT_EMBEDDED_PROFILE_KEY)
            .await
            .expect("default profile should load through config loader");
        assert!(matches!(document.config, Config::Single(_)));
        assert_eq!(
            document.metadata.config_kind,
            Some(ProfileConfigKind::Single)
        );
    }

    #[tokio::test]
    async fn standard_embedded_profile_catalog_lists_and_loads_profiles() {
        let catalog = standard_embedded_profile_catalog_builder()
            .expect("standard catalog should build")
            .build();
        let profiles = catalog.list_profiles().await.expect("profiles should list");

        assert_eq!(profiles.len(), 2);
        let default = profiles
            .iter()
            .find(|profile| profile.id == DEFAULT_EMBEDDED_PROFILE_KEY)
            .expect("default profile should be listed");
        assert_eq!(default.name, "Default");
        assert_eq!(default.tags, vec!["coding", "single-agent"]);
        assert_eq!(default.config_kind, Some(ProfileConfigKind::Single));
        assert!(matches!(default.source, ProfileSource::EmbeddedToml { .. }));

        let coder_delegate = profiles
            .iter()
            .find(|profile| profile.id == "coder-delegate")
            .expect("coder delegate profile should be listed");
        assert_eq!(coder_delegate.name, "Coder Delegate");
        assert_eq!(coder_delegate.config_kind, Some(ProfileConfigKind::Single));
        assert!(matches!(
            coder_delegate.source,
            ProfileSource::EmbeddedToml { .. }
        ));

        let default_document = catalog
            .load_profile(DEFAULT_EMBEDDED_PROFILE_KEY)
            .await
            .expect("default profile should load");
        assert!(matches!(default_document.config, Config::Single(_)));

        let delegate_document = catalog
            .load_profile("coder-delegate")
            .await
            .expect("coder delegate profile should load");
        let delegate_config = match delegate_document.config {
            Config::Single(config) => config,
            Config::Multi(_) => panic!("expected coder delegate agent config"),
        };
        assert_eq!(delegate_config.delegates.len(), 2);
        crate::api::Agent::builder_from_config(*delegate_config)
            .expect("embedded coder delegate tools should validate");
    }

    #[tokio::test]
    async fn coder_team_profile_loads() {
        use crate::worktree::DelegationIsolation;

        // Offered by hosts that choose to, not by the standard catalog.
        let standard = standard_embedded_profile_catalog_builder()
            .expect("standard catalog should build")
            .build();
        assert!(
            !standard
                .list_profiles()
                .await
                .expect("profiles should list")
                .iter()
                .any(|profile| profile.id == "coder-team")
        );

        let catalog = standard_embedded_profile_catalog_builder()
            .expect("standard catalog should build")
            .embedded_profile_toml(
                embedded_coder_team_profile_toml().expect("coder-team config inlines"),
            )
            .expect("coder-team is a valid embedded profile")
            .build();
        let profiles = catalog.list_profiles().await.expect("profiles should list");
        let listed = profiles
            .iter()
            .find(|profile| profile.id == "coder-team")
            .expect("coder-team is listed as an embedded profile");
        assert_eq!(listed.name, "Coder Team");
        assert_eq!(listed.config_kind, Some(ProfileConfigKind::Single));
        assert!(matches!(listed.source, ProfileSource::EmbeddedToml { .. }));

        let document = catalog
            .load_profile("coder-team")
            .await
            .expect("coder-team profile should load");
        let config = match document.config {
            Config::Single(config) => config,
            Config::Multi(_) => panic!("expected a single agent config with delegates"),
        };

        // The roster: a coder and a reviewer that run isolated, a shared
        // arbiter and a shared explorer.
        let isolation: Vec<(&str, DelegationIsolation)> = config
            .delegates
            .iter()
            .map(|delegate| (delegate.id.as_str(), delegate.isolation))
            .collect();
        assert_eq!(
            isolation,
            [
                ("coder", DelegationIsolation::Isolated),
                ("reviewer", DelegationIsolation::Isolated),
                ("arbiter", DelegationIsolation::Shared),
                ("explorer", DelegationIsolation::Shared),
            ]
        );

        // Managed worktrees and `.agents` loading are on; delegates start from
        // the checkout's current edits.
        assert!(config.agent.workspace.enabled);
        assert_eq!(
            config.agent.workspace.baseline,
            crate::worktree::BaselineMode::CurrentWorkingTree
        );
        // Merged worktrees are cleaned up.
        assert_eq!(
            config.agent.workspace.after_accept,
            querymt_agent_core::config::workspace::AfterAccept::Remove
        );
        assert!(config.dotagents.enabled);

        // The planning-summary LLM call is configured but off: it delays every
        // delegation and the delegate already gets the objective it was given.
        let summary = config
            .agent
            .delegation
            .summary
            .as_ref()
            .expect("coder-team keeps the summary section for opting back in");
        assert!(!summary.enabled);

        // Merges ask the user (once per session; "Allow for this session" is
        // offered), not on every call.
        let ask = format!("{:?}", config.agent.permissions.ask);
        assert!(ask.contains("accept_delegation_result"), "{ask}");
        assert!(
            config.agent.permissions.always_ask.is_empty(),
            "{:?}",
            config.agent.permissions.always_ask
        );

        // The orchestrator can delegate and merge but never edits or runs commands.
        let tools: Vec<String> = config
            .agent
            .tools
            .iter()
            .map(|tool| format!("{tool:?}"))
            .collect();
        let has = |name: &str| {
            tools
                .iter()
                .any(|tool| tool.contains(&format!("\"{name}\"")))
        };
        assert!(has("delegate"), "{tools:?}");
        assert!(has("accept_delegation_result"), "{tools:?}");
        for forbidden in ["shell", "edit", "write_file", "multiedit", "replace_symbol"] {
            assert!(
                !has(forbidden),
                "the orchestrator must not have {forbidden}"
            );
        }

        // Repository knowledge is on for the runtime with no profile-level
        // delivery; only the explorer lists the tools and turns orientation on.
        let knowledge = &config.agent.repository_knowledge;
        assert!(knowledge.enabled);
        assert!(!knowledge.delivery.orientation && !knowledge.delivery.index_context);
        let repository_tools = |id: &str| -> Vec<String> {
            let delegate = config
                .delegates
                .iter()
                .find(|delegate| delegate.id == id)
                .unwrap_or_else(|| panic!("{id} is a delegate"));
            delegate
                .tools
                .iter()
                .filter_map(|tool| tool.as_builtin())
                .filter(|name| name.starts_with("repo_knowledge_"))
                .map(str::to_string)
                .collect()
        };
        assert_eq!(
            repository_tools("explorer"),
            [
                "repo_knowledge_query",
                "repo_knowledge_get",
                "repo_knowledge_list",
                "repo_knowledge_stats",
            ]
        );
        assert_eq!(
            repository_tools("arbiter"),
            repository_tools("explorer"),
            "the arbiter reads the repository knowledge too"
        );
        for id in ["coder", "reviewer"] {
            assert!(repository_tools(id).is_empty(), "{id}");
        }
        for delegate in &config.delegates {
            let delivery = &delegate.repository_knowledge.delivery;
            if delegate.id == "explorer" {
                assert_eq!(
                    *delivery,
                    crate::config::RepositoryKnowledgeDeliveryOverride {
                        orientation: Some(true),
                        ..Default::default()
                    }
                );
            } else {
                assert_eq!(
                    *delivery,
                    crate::config::RepositoryKnowledgeDeliveryOverride::default(),
                    "{}",
                    delegate.id
                );
            }
        }

        crate::api::Agent::builder_from_config(*config)
            .expect("embedded coder-team tools should validate");
    }

    // ── coder-team: roster, modes, settings, prompts and guards ──────────

    const EDITING_AND_SHELL_TOOLS: [&str; 6] = [
        "edit",
        "multiedit",
        "write_file",
        "replace_symbol",
        "delete_file",
        "shell",
    ];

    /// The embedded `coder-team` profile as the catalog loads it.
    async fn coder_team_config() -> crate::config::SingleAgentConfig {
        let catalog = standard_embedded_profile_catalog_builder()
            .expect("standard catalog should build")
            .embedded_profile_toml(
                embedded_coder_team_profile_toml().expect("coder-team config inlines"),
            )
            .expect("coder-team is a valid embedded profile")
            .build();
        let document = catalog
            .load_profile("coder-team")
            .await
            .expect("coder-team profile should load");
        match document.config {
            Config::Single(config) => *config,
            Config::Multi(_) => panic!("expected a single agent config with delegates"),
        }
    }

    fn team_delegate<'a>(
        config: &'a crate::config::SingleAgentConfig,
        id: &str,
    ) -> &'a crate::config::DelegateConfig {
        config
            .delegates
            .iter()
            .find(|delegate| delegate.id == id)
            .unwrap_or_else(|| panic!("{id} is a delegate"))
    }

    fn tool_names(tools: &[crate::config::ToolSpec]) -> Vec<String> {
        tools
            .iter()
            .filter_map(|tool| tool.as_builtin())
            .map(str::to_string)
            .collect()
    }

    /// The resolved text of a member's system prompt.
    fn prompt_text(parts: &[crate::config::SystemPart]) -> String {
        parts
            .iter()
            .filter_map(|part| part.resolved())
            .map(|text| text.text().to_string())
            .collect::<Vec<_>>()
            .join("\n")
    }

    /// `(warn_at_percent, compact_at_percent)` of a member's `context` middleware.
    fn context_thresholds(entries: &[crate::config::MiddlewareEntry]) -> (u64, u64) {
        let entry = entries
            .iter()
            .find(|entry| entry.middleware_type == "context")
            .expect("the member has a context middleware");
        let percent = |key: &str| {
            entry.config[key]
                .as_u64()
                .unwrap_or_else(|| panic!("{key} is a percentage"))
        };
        (percent("warn_at_percent"), percent("compact_at_percent"))
    }

    #[tokio::test]
    async fn coder_team_roster_and_isolation() {
        use crate::worktree::DelegationIsolation;

        let config = coder_team_config().await;
        let roster: Vec<(&str, DelegationIsolation)> = config
            .delegates
            .iter()
            .map(|delegate| (delegate.id.as_str(), delegate.isolation))
            .collect();
        assert_eq!(
            roster,
            [
                ("coder", DelegationIsolation::Isolated),
                ("reviewer", DelegationIsolation::Isolated),
                ("arbiter", DelegationIsolation::Shared),
                ("explorer", DelegationIsolation::Shared),
            ]
        );
    }

    #[tokio::test]
    async fn arbiter_has_no_editing_or_shell_tool() {
        let config = coder_team_config().await;
        for id in ["arbiter", "explorer"] {
            let tools = tool_names(&team_delegate(&config, id).tools);
            assert!(!tools.is_empty(), "{id} has tools");
            for forbidden in EDITING_AND_SHELL_TOOLS {
                assert!(
                    !tools.iter().any(|tool| tool == forbidden),
                    "{id} must not have {forbidden}: {tools:?}"
                );
            }
        }
        crate::api::Agent::builder_from_config(config)
            .expect("the profile builds into a runtime without a tool validation error");
    }

    #[tokio::test]
    async fn orchestrator_mode_and_tools() {
        let config = coder_team_config().await;
        assert_eq!(
            config.agent.mode,
            querymt_agent_core::agent_mode::AgentMode::Build
        );
        let tools = tool_names(&config.agent.tools);
        for needed in [
            "delegate",
            "accept_delegation_result",
            "question",
            "todowrite",
            "todoread",
        ] {
            assert!(
                tools.iter().any(|tool| tool == needed),
                "{needed}: {tools:?}"
            );
        }
        for forbidden in EDITING_AND_SHELL_TOOLS {
            assert!(
                !tools.iter().any(|tool| tool == forbidden),
                "the orchestrator must not have {forbidden}: {tools:?}"
            );
        }
        assert!(
            !config
                .middleware
                .iter()
                .any(|entry| entry.middleware_type == "agent_mode"),
            "the orchestrator's prompt carries its role in every mode"
        );
    }

    #[tokio::test]
    async fn thresholds_per_member() {
        let config = coder_team_config().await;
        assert_eq!(context_thresholds(&config.middleware), (25, 30));
        for (id, expected) in [
            ("coder", (15, 25)),
            ("reviewer", (15, 25)),
            ("arbiter", (30, 40)),
        ] {
            assert_eq!(
                context_thresholds(&team_delegate(&config, id).middleware),
                expected,
                "{id}"
            );
        }
    }

    #[tokio::test]
    async fn orchestrator_cache_lifetime() {
        let config = coder_team_config().await;
        assert_eq!(config.agent.execution.prompt_cache.ttl_secs, 3600);
        assert_eq!(config.agent.execution.max_stop_hook_continuations, 3);
    }

    #[tokio::test]
    async fn arbiter_prompt_states_its_authority_and_escalation() {
        let config = coder_team_config().await;
        let prompt = prompt_text(&team_delegate(&config, "arbiter").system);
        for line in ["RULING DEV-", "ESCALATE DEV-"] {
            assert!(prompt.contains(line), "the reply line {line}");
        }
        for escalated in [
            "requirement in the change's specs",
            "decision in `design.md`",
            "public API",
            "wire shape",
            "user-visible error text",
            "test's assertion",
            "test's name",
        ] {
            assert!(prompt.contains(escalated), "it escalates {escalated}");
        }
        assert!(prompt.contains("tasks.md"), "it may amend tasks.md");
    }

    #[tokio::test]
    async fn reviewer_prompt_names_the_verdict_lines() {
        let config = coder_team_config().await;
        let prompt = prompt_text(&team_delegate(&config, "reviewer").system);
        for line in [
            "VERDICT: PASS",
            "VERDICT: FAIL",
            "NEEDS-CODER:",
            "NEEDS-DECISION:",
        ] {
            assert!(prompt.contains(line), "{line}");
        }
        assert!(!prompt.contains("NEEDS-USER:"));
    }

    #[tokio::test]
    async fn ledger_format_in_the_prompts() {
        let config = coder_team_config().await;
        let coder = prompt_text(&team_delegate(&config, "coder").system);
        assert!(coder.contains("- Decision: reviewer | arbiter | user"));
        assert!(coder.contains("about 150 words"));
        assert!(coder.contains("from tool output"));
        assert!(!coder.contains("Contradicts a requirement"));
        let reviewer = prompt_text(&team_delegate(&config, "reviewer").system);
        assert!(reviewer.contains("deviations-archive.md"));
        assert!(reviewer.contains("from tool output"));
    }

    #[tokio::test]
    async fn orchestrator_prompt_routes_decisions_through_the_arbiter() {
        let config = coder_team_config().await;
        let prompt = prompt_text(&config.agent.system);
        assert!(
            prompt.contains("delegate every one of them to `arbiter`"),
            "NEEDS-DECISION entries go to the arbiter"
        );
        assert!(prompt.contains("`NEEDS-DECISION: DEV-<n> ...`"));
        assert!(
            prompt
                .contains("ask the user only about these,\n     in one `question` call per batch"),
            "only escalations reach the user, in one question call per batch"
        );
        assert!(prompt.contains("`ESCALATE` entries"));
        assert!(prompt.contains("a recommended option"));
        for status in ["STATUS: DONE", "STATUS: WAITING-USER", "STATUS: BLOCKED"] {
            assert!(prompt.contains(status), "{status}");
        }
        assert!(prompt.contains("todo list"), "run state lives in the todos");
    }

    #[tokio::test]
    async fn prompts_state_worktree_reuse_and_check_tiers() {
        let config = coder_team_config().await;
        let orchestrator = prompt_text(&config.agent.system);
        assert!(
            orchestrator.contains("Decisions go to the next delegate in the same worktree"),
            "decisions reuse the worktree"
        );
        assert!(orchestrator.contains("`handoff_from` = D1 (the worktree's delegation"));
        assert!(orchestrator.contains("Merge first only when a task group is done"));
        let coder = prompt_text(&team_delegate(&config, "coder").system);
        for tier in [
            "**While building**",
            "**End of your round**",
            "records-only round",
        ] {
            assert!(coder.contains(tier), "the coder's prompt names {tier}");
        }
        let reviewer = prompt_text(&team_delegate(&config, "reviewer").system);
        for tier in [
            "Check tiers",
            "**While building**",
            "**Review**",
            "records-only round",
        ] {
            assert!(
                reviewer.contains(tier),
                "the reviewer's prompt names {tier}"
            );
        }
    }

    // The guards run the hook commands of the loaded profile with `sh`, on
    // the inputs the hooks crate builds.

    /// The command of the first command hook of the matcher group `matcher`.
    fn hook_command(groups: &[crate::config::MatcherGroupConfig], matcher: Option<&str>) -> String {
        let group = groups
            .iter()
            .find(|group| group.matcher.as_deref() == matcher)
            .unwrap_or_else(|| panic!("a hook group with matcher {matcher:?}"));
        match &group.hooks[0] {
            crate::config::HookHandlerConfig::Command(command) => command.command.clone(),
            other => panic!("expected a command hook, got {other:?}"),
        }
    }

    /// Runs `command` with `sh -c`, `input` on stdin; the hook's JSON answer.
    fn run_hook(command: &str, input: &impl serde::Serialize) -> serde_json::Value {
        use std::io::Write as _;
        use std::process::Stdio;

        let mut child = std::process::Command::new("sh")
            .arg("-c")
            .arg(command)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .expect("sh runs");
        child
            .stdin
            .take()
            .expect("stdin")
            .write_all(serde_json::to_string(input).unwrap().as_bytes())
            .unwrap();
        let output = child.wait_with_output().unwrap();
        assert!(output.status.success(), "the hook exits 0");
        serde_json::from_slice(&output.stdout).expect("the hook prints JSON")
    }

    fn pre_tool_input(
        tool: &str,
        arguments: serde_json::Value,
    ) -> crate::hooks::schema::PreToolUseCommandInput {
        crate::hooks::schema::PreToolUseCommandInput {
            session_id: "s".into(),
            turn_id: "t".into(),
            transcript_path: crate::hooks::schema::NullableString::from_string(None),
            cwd: "/repo".into(),
            hook_event_name: "pre_tool_use".into(),
            model: "m".into(),
            permission_mode: "default".into(),
            mcp_server: None,
            tool_name: tool.into(),
            tool_input: arguments,
            tool_use_id: "u".into(),
        }
    }

    fn stop_input(reply: &str) -> crate::hooks::schema::StopCommandInput {
        crate::hooks::schema::StopCommandInput {
            session_id: "s".into(),
            turn_id: "t".into(),
            transcript_path: crate::hooks::schema::NullableString::from_string(None),
            cwd: "/repo".into(),
            hook_event_name: "stop".into(),
            model: "m".into(),
            permission_mode: "default".into(),
            stop_reason: "EndTurn".into(),
            last_assistant_message: reply.into(),
        }
    }

    fn is_blocked(answer: &serde_json::Value) -> bool {
        answer["decision"] == "block"
    }

    /// The shell guard of `id`, run on the shell call `arguments`.
    async fn shell_guard_answer(id: &str, arguments: serde_json::Value) -> serde_json::Value {
        let config = coder_team_config().await;
        let command = hook_command(
            &team_delegate(&config, id).hooks.pre_tool_use,
            Some("^shell$"),
        );
        run_hook(&command, &pre_tool_input("shell", arguments))
    }

    #[tokio::test]
    async fn sed_in_place_is_blocked() {
        for id in ["coder", "reviewer"] {
            for arguments in [
                serde_json::json!({"command": "sed -i '' 's/a/b/' src/lib.rs"}),
                serde_json::json!({"command": "sed", "args": ["-i", "", "s/a/b/", "src/lib.rs"]}),
                serde_json::json!({"command": "perl -pi -e 's/a/b/' src/lib.rs"}),
            ] {
                let answer = shell_guard_answer(id, arguments.clone()).await;
                assert!(is_blocked(&answer), "{id} {arguments}: {answer}");
                let reason = answer["reason"].as_str().unwrap();
                for tool in ["edit", "multiedit", "replace_symbol", "ast-grep"] {
                    assert!(reason.contains(tool), "the reason names {tool}: {reason}");
                }
            }
        }
    }

    #[tokio::test]
    async fn inline_python_file_write_is_blocked() {
        for arguments in [
            serde_json::json!({
                "command": "python3 -c \"from pathlib import Path; Path('a.rs').write_text('x')\""
            }),
            serde_json::json!({
                "command": "python3 - <<'EOF'\nopen('a.rs', 'w').write('x')\nEOF"
            }),
        ] {
            let answer = shell_guard_answer("reviewer", arguments.clone()).await;
            assert!(is_blocked(&answer), "{arguments}: {answer}");
            assert!(answer["reason"].as_str().unwrap().contains("multiedit"));
        }
    }

    #[tokio::test]
    async fn build_and_read_commands_run() {
        for arguments in [
            serde_json::json!({"command": "cargo check -p foo"}),
            serde_json::json!({"command": "sed -n '1,20p' src/lib.rs"}),
            serde_json::json!({"command": "git status"}),
            serde_json::json!({"command": "sed", "args": ["-n", "1,20p", "src/lib.rs"]}),
            serde_json::json!({"command": "python3 -c \"print(open('a.rs').read())\""}),
        ] {
            let answer = shell_guard_answer("coder", arguments.clone()).await;
            assert!(!is_blocked(&answer), "{arguments}: {answer}");
        }
    }

    /// Every member that has `search_text` or `glob` has the guard.
    fn search_guards(config: &crate::config::SingleAgentConfig) -> Vec<(String, String)> {
        let mut guards = Vec::new();
        let has_search = |tools: &[crate::config::ToolSpec]| {
            let names = tool_names(tools);
            names
                .iter()
                .any(|tool| tool == "search_text" || tool == "glob")
        };
        if has_search(&config.agent.tools) {
            guards.push((
                "orchestrator".to_string(),
                hook_command(
                    &config.agent.hooks.pre_tool_use,
                    Some("^(search_text|glob)$"),
                ),
            ));
        }
        for delegate in &config.delegates {
            if has_search(&delegate.tools) {
                guards.push((
                    delegate.id.clone(),
                    hook_command(&delegate.hooks.pre_tool_use, Some("^(search_text|glob)$")),
                ));
            }
        }
        guards
    }

    #[tokio::test]
    async fn search_from_the_root_is_blocked() {
        let config = coder_team_config().await;
        let guards = search_guards(&config);
        assert_eq!(
            guards.len(),
            5,
            "orchestrator, coder, reviewer, arbiter, explorer"
        );
        let home = std::env::var("HOME").unwrap_or_else(|_| "/nonexistent".into());
        for (member, command) in &guards {
            for tool in ["search_text", "glob"] {
                for path in ["/", "~", home.as_str()] {
                    let answer = run_hook(
                        command,
                        &pre_tool_input(tool, serde_json::json!({"pattern": "x", "path": path})),
                    );
                    assert!(is_blocked(&answer), "{member} {tool} {path}: {answer}");
                    assert!(
                        answer["reason"].as_str().unwrap().contains("checkout"),
                        "the reason tells it to search the checkout"
                    );
                }
            }
        }
    }

    #[tokio::test]
    async fn search_inside_the_checkout_runs() {
        let config = coder_team_config().await;
        for (member, command) in search_guards(&config) {
            for arguments in [
                serde_json::json!({"pattern": "x", "path": "crates"}),
                serde_json::json!({"pattern": "x"}),
            ] {
                let answer = run_hook(&command, &pre_tool_input("search_text", arguments.clone()));
                assert!(!is_blocked(&answer), "{member} {arguments}: {answer}");
            }
        }
    }

    async fn status_guard_answer(reply: &str) -> serde_json::Value {
        let config = coder_team_config().await;
        let command = hook_command(&config.agent.hooks.stop, None);
        run_hook(&command, &stop_input(reply))
    }

    #[tokio::test]
    async fn run_ends_without_a_status_line() {
        for reply in [
            "Merged 3.1.",
            "",
            "I will write STATUS: DONE when it is true",
        ] {
            let answer = status_guard_answer(reply).await;
            assert!(is_blocked(&answer), "{reply:?}: {answer}");
            assert!(answer["reason"].as_str().unwrap().contains("STATUS:"));
        }
    }

    #[tokio::test]
    async fn run_ends_with_a_status_line() {
        for reply in [
            "STATUS: WAITING-USER",
            "Merged 3.1.\nSTATUS: DONE",
            "Report\n\nSTATUS: BLOCKED review failed twice",
        ] {
            let answer = status_guard_answer(reply).await;
            assert!(!is_blocked(&answer), "{reply:?}: {answer}");
        }
    }

    #[test]
    fn embedded_single_coder_uses_todos_without_durable_task_tools() {
        let value: toml::Value = toml::from_str(STANDARD_SINGLE_CODER_CONFIG)
            .expect("embedded config should parse as TOML");
        let tools = value
            .get("agent")
            .and_then(toml::Value::as_table)
            .and_then(|agent| agent.get("tools"))
            .and_then(toml::Value::as_array)
            .expect("embedded config should contain [agent].tools");
        let tools: Vec<&str> = tools
            .iter()
            .map(|tool| tool.as_str().expect("tool name must be a string"))
            .collect();

        assert!(tools.contains(&"todowrite"));
        assert!(tools.contains(&"todoread"));
        for durable_tool in ["create_task", "read_task", "update_task", "complete_task"] {
            assert!(!tools.contains(&durable_tool));
        }
    }

    #[test]
    fn embedded_profile_inlining_preserves_instruction_cache_metadata() {
        let source = r#"[agent]
system = [{ file = "../prompts/default_system.txt", cache = { ephemeral = { ttl_seconds = 1800 } } }]
"#;
        let inlined = embedded_profile_config("hinted.toml", source).unwrap();
        let value: toml::Value = toml::from_str(&inlined).unwrap();
        let part = &value["agent"]["system"][0];
        assert_eq!(
            part["text"].as_str(),
            Some(include_str!("../examples/prompts/default_system.txt"))
        );
        assert_eq!(
            part["cache"]["ephemeral"]["ttl_seconds"].as_integer(),
            Some(1800)
        );
        assert!(part.get("file").is_none());
    }

    #[test]
    fn embedded_profile_config_inlines_standard_prompt_refs() {
        let config = embedded_profile_config("single_coder.toml", STANDARD_SINGLE_CODER_CONFIG)
            .expect("embedded config should load");
        let value: toml::Value =
            toml::from_str(&config).expect("embedded config should parse as TOML");
        let system = value
            .get("agent")
            .and_then(toml::Value::as_table)
            .and_then(|agent| agent.get("system"))
            .and_then(toml::Value::as_array)
            .expect("embedded config should contain [agent].system array");
        let inlined: Vec<&str> = system
            .iter()
            .map(|part| part.as_str().expect("system part must be an inline string"))
            .collect();

        assert_eq!(
            inlined,
            vec![
                include_str!("../examples/prompts/default_system.txt"),
                include_str!("../examples/prompts/code_meta.jinja2"),
            ]
        );
    }

    #[test]
    fn embedded_prompt_asset_key_resolves_standard_prompt_refs() {
        for file_ref in [
            "../prompts/default_system.txt",
            "../prompts/code_meta.jinja2",
        ] {
            let asset_key = embedded_prompt_asset_key(file_ref)
                .unwrap_or_else(|| panic!("{file_ref} should map to an embedded prompt asset"));
            assert!(
                EmbeddedExampleAssets::get(&asset_key).is_some(),
                "{file_ref} should resolve to an embedded prompt asset key '{asset_key}'"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn code_meta_prompt_validates_and_renders_shell_tools() {
        let tmpl = include_str!("../examples/prompts/code_meta.jinja2");
        crate::template::validate_template(tmpl, &[]).expect("code_meta must pass validation");

        let ctx = crate::template::SessionTemplateContext::builder()
            .provider("anthropic")
            .model("claude")
            .build();
        let out = ctx.render(tmpl).expect("code_meta must render");

        assert!(out.starts_with("You are powered by anthropic/claude."));
        // Which tools exist depends on the machine, so only assert structure:
        // no leaked template syntax, and the block is balanced when emitted.
        assert!(!out.contains("{%") && !out.contains("{{"), "{out}");
        assert_eq!(
            out.contains("<shell-tools>"),
            out.contains("</shell-tools>"),
            "{out}"
        );

        // Deterministic availability: the tools land inside the block.
        let tools = [
            "rg", "fd", "jq", "ast-grep", "gh", "timeout", "gtimeout", "uv", "sqlite3", "docker",
        ];
        let known = crate::template::SessionTemplateContext::builder()
            .build()
            .with_command_availability(tools.iter().map(|&t| {
                let state = match t {
                    "rg" => Some(true),
                    "gh" => Some(false),
                    _ => None,
                };
                (t, state)
            }));
        let out = known.render(tmpl).expect("code_meta must render");
        let block = out
            .split_once("<shell-tools>")
            .and_then(|(_, rest)| rest.split_once("</shell-tools>"))
            .map(|(block, _)| block)
            .unwrap_or_else(|| panic!("shell-tools block must be emitted: {out}"));
        assert!(block.contains("Available in the shell: rg\n"), "{block}");
        assert!(block.contains("Prefer `rg` over"), "{block}");
        assert!(
            block.contains("Not installed (do not call): gh\n"),
            "{block}"
        );
        assert!(
            !block.contains("fd"),
            "unknown tools are listed nowhere: {block}"
        );

        // Unknown availability (every probe failed): no block at all.
        let unknown = crate::template::SessionTemplateContext::builder()
            .build()
            .with_command_availability(tools.iter().map(|&t| (t, None)));
        let out = unknown.render(tmpl).expect("code_meta must render");
        assert!(!out.contains("<shell-tools>"), "{out}");
        assert!(!out.contains("</shell-tools>"), "{out}");
    }

    #[test]
    fn embedded_prompt_asset_key_rejects_path_escape() {
        assert!(embedded_prompt_asset_key("../../outside.txt").is_none());
    }

    #[tokio::test]
    async fn embedded_toml_profile_lists_and_loads_inline_config() {
        let inline = r#"
[agent]
provider = "test"
model = "mock"
tools = []
system = ["inline"]
"#;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .embedded_config_toml("default", "Default", None, inline)
            .build();

        let profiles = catalog.list_profiles().await.unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "default");
        assert!(matches!(
            profiles[0].source,
            ProfileSource::EmbeddedToml { .. }
        ));
        assert_eq!(profiles[0].config_kind, Some(ProfileConfigKind::Single));

        let document = catalog.load_profile("default").await.unwrap();
        assert!(matches!(document.config, Config::Single(_)));
    }

    #[tokio::test]
    async fn embedded_profile_toml_uses_profile_metadata() {
        let inline = r#"
[profile]
id = "metadata-profile"
name = "Metadata Profile"
description = "Loaded from TOML metadata"
tags = ["coding", "embedded"]

[agent]
provider = "test"
model = "mock"
tools = []
system = ["inline"]
"#;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .embedded_profile_toml(inline)
            .expect("embedded profile metadata should parse")
            .build();

        let profiles = catalog.list_profiles().await.unwrap();
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "metadata-profile");
        assert_eq!(profiles[0].name, "Metadata Profile");
        assert_eq!(
            profiles[0].description.as_deref(),
            Some("Loaded from TOML metadata")
        );
        assert_eq!(profiles[0].tags, vec!["coding", "embedded"]);
        assert_eq!(profiles[0].config_kind, Some(ProfileConfigKind::Single));

        let document = catalog.load_profile("metadata-profile").await.unwrap();
        assert!(matches!(document.config, Config::Single(_)));
    }

    #[test]
    fn embedded_profile_toml_requires_profile_metadata() {
        let missing_profile = LocalProfileCatalog::builder().embedded_profile_toml(
            r#"
[agent]
provider = "test"
model = "mock"
system = "inline"
"#,
        );
        assert!(
            missing_profile
                .expect_err("missing [profile] should fail")
                .to_string()
                .contains("missing required [profile] metadata")
        );

        let missing_id = LocalProfileCatalog::builder().embedded_profile_toml(
            r#"
[profile]
name = "Missing ID"

[agent]
provider = "test"
model = "mock"
system = "inline"
"#,
        );
        assert!(
            missing_id
                .expect_err("missing id should fail")
                .to_string()
                .contains("requires id")
        );

        let missing_name = LocalProfileCatalog::builder().embedded_profile_toml(
            r#"
[profile]
id = "missing-name"

[agent]
provider = "test"
model = "mock"
system = "inline"
"#,
        );
        assert!(
            missing_name
                .expect_err("missing name should fail")
                .to_string()
                .contains("requires name")
        );
    }

    #[test]
    fn profile_watcher_ignores_file_access_events() {
        let event = notify::Event::new(notify::EventKind::Access(notify::event::AccessKind::Open(
            notify::event::AccessMode::Read,
        )))
        .add_path(PathBuf::from("profile.toml"));

        assert!(!should_reload_profiles(&event));
    }

    #[test]
    fn profile_watcher_ignores_access_time_metadata_updates() {
        let event = notify::Event::new(notify::EventKind::Modify(
            notify::event::ModifyKind::Metadata(notify::event::MetadataKind::AccessTime),
        ))
        .add_path(PathBuf::from("profile.toml"));

        assert!(!should_reload_profiles(&event));
    }

    #[test]
    fn profile_watcher_accepts_profile_mutations() {
        let event = notify::Event::new(notify::EventKind::Modify(notify::event::ModifyKind::Data(
            notify::event::DataChange::Content,
        )))
        .add_path(PathBuf::from("profile.toml"));

        assert!(should_reload_profiles(&event));
    }

    #[tokio::test]
    async fn local_dir_lists_valid_toml_files_with_deterministic_ids() {
        let dir = temp_profile_dir();
        let alpha = write_profile(
            dir.path(),
            "alpha-coder.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        write_profile(dir.path(), "ignored.txt", "not toml");

        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let profiles = catalog.list_profiles().await.expect("profiles should list");

        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "alpha-coder");
        assert_eq!(profiles[0].name, "alpha-coder");
        assert!(profiles[0].tags.is_empty());
        assert_eq!(profiles[0].config_kind, Some(ProfileConfigKind::Single));
        assert_eq!(profiles[0].source, ProfileSource::LocalPath { path: alpha });
    }

    #[tokio::test]
    async fn local_profile_metadata_overrides_catalog_fields_and_loads_by_id() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "generic.toml",
            r#"
[profile]
id = "coder-delegate"
name = "Coder Delegate"
description = "Planner/orchestrator profile."
tags = ["coding", "delegation"]

[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );

        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let profiles = catalog.list_profiles().await.expect("profiles should list");

        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "coder-delegate");
        assert_eq!(profiles[0].name, "Coder Delegate");
        assert_eq!(
            profiles[0].description.as_deref(),
            Some("Planner/orchestrator profile.")
        );
        assert_eq!(profiles[0].tags, vec!["coding", "delegation"]);

        let document = catalog
            .load_profile("coder-delegate")
            .await
            .expect("metadata id should load");
        assert!(matches!(document.config, Config::Single(_)));
    }

    #[tokio::test]
    async fn duplicate_profile_ids_return_actionable_error() {
        let dir = temp_profile_dir();
        let content = r#"
[profile]
id = "shared"

[agent]
provider = "test"
model = "test-model"
system = "inline"
"#;
        write_profile(dir.path(), "alpha.toml", content);
        write_profile(dir.path(), "beta.toml", content);

        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let err = catalog
            .list_profiles()
            .await
            .expect_err("duplicate profile ids should fail listing");
        let message = err.to_string();
        assert!(
            message.contains("Duplicate profile id"),
            "message was: {message}"
        );
        assert!(message.contains("[profile].id"), "message was: {message}");
        assert!(message.contains("alpha.toml"), "message was: {message}");
        assert!(message.contains("beta.toml"), "message was: {message}");

        let err = catalog
            .load_profile("shared")
            .await
            .expect_err("duplicate profile ids should fail loading");
        assert!(
            err.to_string().contains("Duplicate profile id"),
            "message was: {err}"
        );
    }

    #[tokio::test]
    async fn missing_default_user_dir_is_skipped() {
        let dir = temp_profile_dir();
        let missing = dir.path().join("missing").join("profiles");
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .default_user_dir(missing)
            .build();

        let profiles = catalog
            .list_profiles()
            .await
            .expect("missing default user profile dir should be ignored");
        assert!(profiles.is_empty());
    }

    #[tokio::test]
    async fn default_user_dir_lists_profiles_when_enabled() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "user-coder.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .default_user_dir(dir.path())
            .build();

        let profiles = catalog
            .list_profiles()
            .await
            .expect("default user profiles should list");
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "user-coder");
    }

    #[tokio::test]
    async fn duplicate_ids_across_embedded_and_default_user_dir_error() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "default.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let catalog = LocalProfileCatalog::builder()
            .default_user_dir(dir.path())
            .build();

        let err = catalog
            .list_profiles()
            .await
            .expect_err("default user profile should conflict with embedded default");
        let message = err.to_string();
        assert!(
            message.contains("Duplicate profile id"),
            "message was: {message}"
        );
        assert!(
            message.contains("embedded:default"),
            "message was: {message}"
        );
        assert!(message.contains("default.toml"), "message was: {message}");
    }

    #[tokio::test]
    async fn duplicate_ids_across_local_dirs_error() {
        let first = temp_profile_dir();
        let second = temp_profile_dir();
        let content = r#"
[profile]
id = "shared"

[agent]
provider = "test"
model = "test-model"
system = "inline"
"#;
        write_profile(first.path(), "alpha.toml", content);
        write_profile(second.path(), "beta.toml", content);
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(first.path())
            .local_dir(second.path())
            .build();

        let err = catalog
            .list_profiles()
            .await
            .expect_err("duplicate ids across local dirs should fail listing");
        let message = err.to_string();
        assert!(
            message.contains("Duplicate profile id"),
            "message was: {message}"
        );
        assert!(message.contains("alpha.toml"), "message was: {message}");
        assert!(message.contains("beta.toml"), "message was: {message}");
    }

    #[tokio::test]
    async fn local_profile_loads_to_existing_config_enum() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "quorum.toml",
            r#"
[quorum]

[planner]
provider = "test"
model = "planner-model"
"#,
        );

        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let document = catalog.load_profile("quorum").await.expect("profile loads");
        assert!(matches!(document.config, Config::Multi(_)));
        assert_eq!(
            document.metadata.config_kind,
            Some(ProfileConfigKind::Quorum)
        );
    }

    #[tokio::test]
    async fn local_profile_resolves_file_prompt_relative_to_profile_dir() {
        let dir = temp_profile_dir();
        std::fs::write(dir.path().join("prompt.txt"), "prompt from file")
            .expect("failed to write prompt file");
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = [{ file = "prompt.txt" }]
"#,
        );

        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let document = catalog.load_profile("alpha").await.expect("profile loads");

        match document.config {
            Config::Single(single) => {
                assert!(matches!(
                    &single.agent.system[0],
                    crate::config::SystemPart::Inline(prompt) if prompt == "prompt from file"
                ));
            }
            other => panic!("expected single-agent config, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn invalid_local_profile_returns_actionable_load_error() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "broken.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
unknown = true
"#,
        );

        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let err = catalog
            .load_profile("broken")
            .await
            .expect_err("invalid profile should fail on load");
        let message = err.to_string();
        assert!(message.contains("broken.toml"), "message was: {message}");
        assert!(
            message.contains("Failed to load local profile"),
            "message was: {message}"
        );
    }

    #[tokio::test]
    async fn missing_profile_returns_not_found_error() {
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .build();
        let err = catalog
            .load_profile("remote-service-profile")
            .await
            .expect_err("missing profile should fail");
        assert!(err.to_string().contains("was not found"));
    }

    #[derive(Clone)]
    struct BlockingCatalog {
        inner: LocalProfileCatalog,
        load_started: Arc<Notify>,
        release_load: Arc<Notify>,
        load_count: Arc<AtomicUsize>,
    }

    #[async_trait]
    impl ProfileCatalog for BlockingCatalog {
        async fn list_profiles(&self) -> Result<Vec<ProfileMetadata>> {
            self.inner.list_profiles().await
        }

        async fn load_profile(&self, id: &str) -> Result<ProfileDocument> {
            let document = self.inner.load_profile(id).await?;
            self.load_count.fetch_add(1, Ordering::AcqRel);
            self.load_started.notify_one();
            self.release_load.notified().await;
            Ok(document)
        }
    }

    #[tokio::test]
    async fn reload_does_not_reinsert_in_flight_stale_runtime() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "first-model"
system = "inline"
"#,
        );
        let load_started = Arc::new(Notify::new());
        let release_load = Arc::new(Notify::new());
        let load_count = Arc::new(AtomicUsize::new(0));
        let catalog = BlockingCatalog {
            inner: LocalProfileCatalog::builder()
                .include_embedded_default(false)
                .local_dir(dir.path())
                .build(),
            load_started: load_started.clone(),
            release_load: release_load.clone(),
            load_count: load_count.clone(),
        };
        let (infra, _registry_dir) = test_infra().await;
        let manager = Arc::new(ProfileRuntimeManager::with_infra(catalog, "alpha", infra));
        let build = {
            let manager = manager.clone();
            tokio::spawn(async move { manager.runtime_for_profile("alpha").await })
        };
        tokio::time::timeout(std::time::Duration::from_secs(5), load_started.notified())
            .await
            .expect("runtime build did not start");

        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "second-model"
system = "inline"
"#,
        );
        manager.reload_profiles().await.unwrap();
        release_load.notify_one();
        tokio::time::timeout(std::time::Duration::from_secs(5), load_started.notified())
            .await
            .expect("replacement runtime build did not start");
        release_load.notify_one();
        let current = tokio::time::timeout(std::time::Duration::from_secs(5), build)
            .await
            .expect("runtime build hung")
            .expect("runtime task panicked")
            .expect("generation change should retry runtime startup");

        assert_eq!(current.profile_id(), "alpha");
        assert_eq!(load_count.load(Ordering::Acquire), 2);
        assert_eq!(manager.cached_runtime_count().await, 1);
        let cached = manager.runtime_for_profile("alpha").await.unwrap();
        assert!(Arc::ptr_eq(&current, &cached));
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn profile_reads_do_not_reload_live_quorum_runtime() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "team.toml",
            r#"
[quorum]
delegation = true
verification = false
snapshot_policy = "none"

[planner]
provider = "test"
model = "planner-model"
system = "plan"
tools = ["delegate"]

[[delegates]]
id = "coder"
provider = "test"
model = "coder-model"
system = "code"
capabilities = ["coding"]
"#,
        );
        let (mut infra, _registry_dir) = test_infra().await;
        let fanout = Arc::new(crate::event_fanout::EventFanout::new());
        infra.event_fanout = Some(fanout.clone());
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = Arc::new(ProfileRuntimeManager::with_infra(catalog, "team", infra));
        let _watcher = manager.start_profile_watcher().expect("profile watcher");

        let first = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            manager.runtime_for_profile("team"),
        )
        .await
        .expect("initial quorum runtime build hung")
        .expect("initial quorum runtime");
        assert!(first.agent().has_subagents());
        assert!(first.agent().delegate("coder").is_some());
        let subscriber_count = fanout.subscriber_count();
        for _ in 0..3 {
            let document = manager
                .catalog
                .load_profile("team")
                .await
                .expect("profile read");
            assert_eq!(document.metadata.id, "team");
        }
        tokio::time::sleep(std::time::Duration::from_millis(700)).await;
        let second = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            manager.runtime_for_profile("team"),
        )
        .await
        .expect("cached quorum runtime lookup hung")
        .expect("cached quorum runtime");

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(manager.cached_runtime_count().await, 1);
        assert_eq!(fanout.subscriber_count(), subscriber_count);
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn concurrent_runtime_lookup_builds_one_quorum_listener() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "team.toml",
            r#"
[quorum]
delegation = true
verification = false
snapshot_policy = "none"

[planner]
provider = "test"
model = "planner-model"
system = "plan"
tools = ["delegate"]

[[delegates]]
id = "coder"
provider = "test"
model = "coder-model"
system = "code"
capabilities = ["coding"]
"#,
        );
        let (mut infra, _registry_dir) = test_infra().await;
        let fanout = Arc::new(crate::event_fanout::EventFanout::new());
        infra.event_fanout = Some(fanout.clone());
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = Arc::new(ProfileRuntimeManager::with_infra(catalog, "team", infra));

        let (first, second) = tokio::join!(
            manager.runtime_for_profile("team"),
            manager.runtime_for_profile("team")
        );
        let first = first.expect("first runtime");
        let second = second.expect("second runtime");

        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(
            fanout.subscriber_count(),
            2,
            "one orchestrator and one model-inventory subscriber should be materialized"
        );
        assert_eq!(
            manager.building_runtime_count().await,
            1,
            "the initialized cell remains the per-profile single-flight lock"
        );
        manager.shutdown().await;

        // Wait for subscriber_count to reach zero with timeout
        let timeout = std::time::Duration::from_secs(5);
        let start = std::time::Instant::now();
        loop {
            if fanout.subscriber_count() == 0 {
                break;
            }
            if start.elapsed() >= timeout {
                panic!(
                    "Timeout waiting for subscribers to drop: {} remaining after {:?}",
                    fanout.subscriber_count(),
                    timeout
                );
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }

        assert_eq!(fanout.subscriber_count(), 0);
        assert!(manager.runtime_for_profile("team").await.is_err());
    }

    #[tokio::test]
    async fn reload_rebuilds_changed_profile_runtime() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "first-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "alpha", infra);
        let first = manager.runtime_for_profile("alpha").await.unwrap();

        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "second-model"
system = "inline"
"#,
        );
        manager.reload_profiles().await.unwrap();
        let second = manager.runtime_for_profile("alpha").await.unwrap();

        assert!(!Arc::ptr_eq(&first, &second));
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_manager_lazily_materializes_and_caches_profiles() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "alpha", infra);

        assert_eq!(manager.cached_runtime_count().await, 0);
        let first = manager
            .runtime_for_profile("alpha")
            .await
            .expect("runtime materializes");
        let second = manager
            .runtime_for_profile("alpha")
            .await
            .expect("runtime is cached");

        assert_eq!(first.profile_id(), "alpha");
        assert!(Arc::ptr_eq(&first, &second));
        assert_eq!(manager.cached_runtime_count().await, 1);
        manager.shutdown().await;
        assert_eq!(manager.cached_runtime_count().await, 0);
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn set_mesh_applies_to_materialized_profile_runtime() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "alpha", infra);
        let runtime = manager
            .runtime_for_profile("alpha")
            .await
            .expect("runtime materializes");

        manager.set_mesh(get_test_mesh().await.clone()).await;
        let message = remote_provider_call_error(&runtime).await;

        assert!(
            !message.contains("no mesh handle available"),
            "profile runtime did not receive root mesh: {message}"
        );
        assert!(
            message.contains("provider_host::"),
            "expected mesh lookup error after propagation; got: {message}"
        );
        manager.shutdown().await;
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn runtime_for_profile_cannot_miss_concurrent_mesh_set() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = Arc::new(ProfileRuntimeManager::with_infra(catalog, "alpha", infra));
        let mesh = get_test_mesh().await.clone();

        let runtime_task = {
            let manager = manager.clone();
            tokio::spawn(async move { manager.runtime_for_profile("alpha").await })
        };
        tokio::time::sleep(Duration::from_millis(1)).await;
        manager.set_mesh(mesh).await;

        let runtime = runtime_task
            .await
            .expect("runtime task should not panic")
            .expect("runtime materializes");
        let message = remote_provider_call_error(&runtime).await;

        assert!(
            !message.contains("no mesh handle available"),
            "runtime created during set_mesh race missed root mesh: {message}"
        );
        manager.shutdown().await;
    }

    #[cfg(feature = "remote")]
    #[tokio::test]
    async fn set_mesh_applies_to_future_profile_runtime() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "alpha", infra);

        manager.set_mesh(get_test_mesh().await.clone()).await;
        let runtime = manager
            .runtime_for_profile("alpha")
            .await
            .expect("runtime materializes");
        let message = remote_provider_call_error(&runtime).await;

        assert!(
            !message.contains("no mesh handle available"),
            "future profile runtime did not receive root mesh: {message}"
        );
        assert!(
            message.contains("provider_host::"),
            "expected mesh lookup error after propagation; got: {message}"
        );
        manager.shutdown().await;
    }

    #[tokio::test]
    async fn failed_binding_persistence_never_changes_cached_or_durable_owner() {
        use crate::session::store::SessionStore;
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let (mut infra, _dir) = test_infra().await;
        infra.storage = Some(storage.clone());
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog.clone(), "alpha", infra.clone());
        let binding = |profile_id: &str| SessionProfileBinding {
            profile_id: profile_id.into(),
            agent_id: None,
            profile_fingerprint: None,
            profile_source: None,
            profile_config_kind: None,
            provider_lock_digest: None,
            provider_locks_json: None,
        };
        manager
            .set_session_binding("existing", binding("alpha"))
            .await
            .unwrap();
        storage
            .conn_for_test()
            .lock()
            .execute_batch(
                "CREATE TRIGGER reject_binding BEFORE INSERT ON profile_bindings
             BEGIN SELECT RAISE(ABORT, 'binding rejected'); END;",
            )
            .unwrap();
        for id in ["existing", "new"] {
            let error = manager
                .set_session_binding(id, binding("beta"))
                .await
                .unwrap_err();
            assert!(format!("{error:#}").contains("binding rejected"));
        }
        assert_eq!(
            manager
                .session_binding("existing")
                .await
                .unwrap()
                .profile_id,
            "alpha"
        );
        assert!(manager.session_binding("new").await.is_none());
        assert_eq!(
            storage
                .get_session_runtime_binding("existing")
                .await
                .unwrap()
                .unwrap()
                .profile_id,
            "alpha"
        );
        assert!(
            storage
                .get_session_runtime_binding("new")
                .await
                .unwrap()
                .is_none()
        );
        storage
            .conn_for_test()
            .lock()
            .execute_batch("DROP TRIGGER reject_binding")
            .unwrap();
        manager
            .set_session_binding("existing", binding("beta"))
            .await
            .unwrap();
        assert_eq!(
            manager
                .session_binding("existing")
                .await
                .unwrap()
                .profile_id,
            "beta"
        );
        let fresh = ProfileRuntimeManager::with_infra(catalog, "alpha", infra);
        assert_eq!(
            fresh
                .shared_infra
                .storage
                .as_ref()
                .unwrap()
                .session_store()
                .get_session_runtime_binding("existing")
                .await
                .unwrap()
                .unwrap()
                .profile_id,
            "beta"
        );
        let (mut memory_infra, _memory_dir) = test_infra().await;
        memory_infra.storage = None;
        let memory = ProfileRuntimeManager::with_infra(
            LocalProfileCatalog::builder()
                .include_embedded_default(false)
                .build(),
            "alpha",
            memory_infra,
        );
        memory
            .set_session_binding("memory", binding("alpha"))
            .await
            .unwrap();
        assert_eq!(
            memory.session_binding("memory").await.unwrap().profile_id,
            "alpha"
        );
    }

    #[tokio::test]
    async fn runtime_manager_tracks_session_bindings_in_memory() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "alpha", infra);

        let binding = manager
            .bind_session_to_profile("session-1", "alpha")
            .await
            .expect("session binds to profile");

        let expected_source = format!("local:{}", dir.path().join("alpha.toml").display());
        assert_eq!(binding.profile_id, "alpha");
        assert_eq!(
            binding.profile_source.as_deref(),
            Some(expected_source.as_str())
        );
        assert_eq!(
            manager.session_binding("session-1").await.as_ref(),
            Some(&binding)
        );
        assert_eq!(
            manager.session_binding("session-1").await.as_ref(),
            Some(&binding)
        );
        assert_eq!(
            manager.forget_session_binding("session-1").await,
            Some(binding)
        );
        assert!(manager.session_binding("session-1").await.is_none());

        manager.shutdown().await;
    }

    #[tokio::test]
    async fn session_bindings_read_through_db_across_managers() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        write_profile(
            dir.path(),
            "beta.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager_a = ProfileRuntimeManager::with_infra(catalog.clone(), "alpha", infra.clone());
        let manager_b = ProfileRuntimeManager::with_infra(catalog, "beta", infra.clone());

        let binding = manager_a
            .bind_session_to_profile("session-1", "alpha")
            .await
            .expect("session binds in manager A");

        assert_eq!(manager_b.cached_runtime_count().await, 0);
        assert_eq!(
            manager_b.session_binding("session-1").await.as_ref(),
            Some(&binding)
        );
        assert_eq!(manager_b.cached_runtime_count().await, 1);
        assert_eq!(
            manager_b.session_binding("session-1").await.as_ref(),
            Some(&binding)
        );
        assert_eq!(
            infra
                .storage
                .as_ref()
                .expect("shared storage")
                .session_store()
                .get_profile_binding("session-1")
                .await
                .expect("binding row"),
            Some("alpha".to_string())
        );

        manager_a.shutdown().await;
        manager_b.shutdown().await;
    }

    #[tokio::test]
    async fn missing_or_unavailable_db_session_binding_returns_none() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "beta.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        infra
            .storage
            .as_ref()
            .expect("shared storage")
            .session_store()
            .set_profile_binding("unknown-session", "alpha")
            .await
            .expect("binding row");
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "beta", infra);

        assert!(manager.session_binding("missing-session").await.is_none());
        assert!(manager.session_binding("unknown-session").await.is_none());

        manager.shutdown().await;
    }

    const ADOPT_TEST_PROFILE: &str = r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#;

    async fn adopt_test_manager(
        dir: &Path,
        infra: AgentInfra,
    ) -> ProfileRuntimeManager<LocalProfileCatalog> {
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .embedded_config_toml(
                DEFAULT_EMBEDDED_PROFILE_KEY,
                "Default",
                None,
                ADOPT_TEST_PROFILE,
            )
            .local_dir(dir)
            .build();
        ProfileRuntimeManager::with_infra(catalog, "alpha", infra)
    }

    #[tokio::test]
    async fn adopt_unbound_session_binds_to_default_and_persists() {
        let dir = temp_profile_dir();
        write_profile(dir.path(), "alpha.toml", ADOPT_TEST_PROFILE);
        let (infra, _registry_dir) = test_infra().await;
        let manager = adopt_test_manager(dir.path(), infra.clone()).await;

        let binding = manager
            .adopt_unbound_session("legacy-session")
            .await
            .expect("adopt succeeds")
            .expect("binding created");
        assert_eq!(binding.profile_id, DEFAULT_EMBEDDED_PROFILE_KEY);
        assert_eq!(
            infra
                .storage
                .as_ref()
                .expect("shared storage")
                .session_store()
                .get_profile_binding("legacy-session")
                .await
                .expect("binding row"),
            Some(DEFAULT_EMBEDDED_PROFILE_KEY.to_string())
        );

        manager.shutdown().await;
    }

    #[tokio::test]
    async fn adopt_unbound_session_keeps_existing_binding() {
        let dir = temp_profile_dir();
        write_profile(dir.path(), "alpha.toml", ADOPT_TEST_PROFILE);
        let (infra, _registry_dir) = test_infra().await;
        let manager = adopt_test_manager(dir.path(), infra).await;
        manager
            .bind_session_to_profile("bound-session", "alpha")
            .await
            .expect("bind");

        let binding = manager
            .adopt_unbound_session("bound-session")
            .await
            .expect("adopt succeeds")
            .expect("existing binding returned");
        assert_eq!(binding.profile_id, "alpha");

        manager.shutdown().await;
    }

    #[tokio::test]
    async fn adopt_unbound_session_rebinds_when_profile_was_removed() {
        let dir = temp_profile_dir();
        write_profile(dir.path(), "alpha.toml", ADOPT_TEST_PROFILE);
        let (infra, _registry_dir) = test_infra().await;
        infra
            .storage
            .as_ref()
            .expect("shared storage")
            .session_store()
            .set_profile_binding("orphan-session", "deleted-profile")
            .await
            .expect("binding row");
        let manager = adopt_test_manager(dir.path(), infra).await;

        let binding = manager
            .adopt_unbound_session("orphan-session")
            .await
            .expect("adopt succeeds")
            .expect("binding replaced");
        assert_eq!(binding.profile_id, DEFAULT_EMBEDDED_PROFILE_KEY);

        manager.shutdown().await;
    }

    #[tokio::test]
    async fn explicit_profile_file_is_listed_and_loadable_under_given_id() {
        let dir = temp_profile_dir();
        let path = write_profile(
            dir.path(),
            "my_config.toml",
            r#"
[profile]
id = "ignored-inner-id"

[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .build()
            .with_explicit_profile_file("config-file", &path);

        let profiles = catalog.list_profiles().await.expect("profiles list");
        assert_eq!(profiles.len(), 1);
        assert_eq!(profiles[0].id, "config-file");
        assert_eq!(profiles[0].name, "my_config");
        assert_eq!(profiles[0].config_kind, Some(ProfileConfigKind::Single));
        assert!(profiles[0].fingerprint.is_some());

        let document = catalog
            .load_profile("config-file")
            .await
            .expect("explicit profile loads");
        assert!(matches!(document.config, Config::Single(_)));
    }

    #[tokio::test]
    async fn forget_session_binding_removes_db_entry() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "alpha.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let store = infra
            .storage
            .as_ref()
            .expect("shared storage")
            .session_store();
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager_a = ProfileRuntimeManager::with_infra(catalog.clone(), "alpha", infra.clone());
        let manager_b = ProfileRuntimeManager::with_infra(catalog, "alpha", infra);

        let binding = manager_a
            .bind_session_to_profile("session-1", "alpha")
            .await
            .expect("session binds in manager A");
        assert_eq!(
            store
                .get_profile_binding("session-1")
                .await
                .expect("binding row"),
            Some("alpha".to_string())
        );
        assert_eq!(
            manager_a.forget_session_binding("session-1").await,
            Some(binding)
        );

        assert!(manager_b.session_binding("session-1").await.is_none());
        assert_eq!(
            store
                .get_profile_binding("session-1")
                .await
                .expect("binding removed"),
            None
        );

        manager_a.shutdown().await;
        manager_b.shutdown().await;
    }

    #[tokio::test]
    async fn active_runtime_builds_single_profile_with_shared_storage() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "single.toml",
            r#"
[agent]
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let shared = infra.storage.as_ref().expect("shared storage").clone();
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "single", infra);

        let runtime = manager
            .active_runtime()
            .await
            .expect("single runtime builds");
        assert_eq!(runtime.profile_id(), "single");
        assert!(!runtime.agent().has_subagents());
        assert!(Arc::ptr_eq(&shared, &runtime.agent().storage_backend()));

        manager.shutdown().await;
    }

    #[tokio::test]
    async fn profile_config_rejects_db_field() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "single-db.toml",
            r#"
[agent]
db = "./profile.db"
provider = "test"
model = "test-model"
system = "inline"
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "single-db", infra);

        match manager.active_runtime().await {
            Ok(_) => panic!("profile db config field should be rejected"),
            Err(err) => {
                let message = format!("{err:#}");
                assert!(
                    message.contains("Failed to deserialize single agent config"),
                    "unexpected error: {message}"
                );
            }
        }

        manager.shutdown().await;
    }

    #[tokio::test]
    async fn runtime_manager_materializes_quorum_profile_with_injected_infra() {
        let dir = temp_profile_dir();
        write_profile(
            dir.path(),
            "team.toml",
            r#"
[quorum]
delegation = true
verification = false
snapshot_policy = "none"

[planner]
provider = "test"
model = "planner-model"
system = "plan"
tools = ["delegate"]

[[delegates]]
id = "coder"
provider = "test"
model = "coder-model"
system = "code"
capabilities = ["coding"]
"#,
        );
        let (infra, _registry_dir) = test_infra().await;
        let shared = infra.storage.as_ref().expect("shared storage").clone();
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "team", infra);

        let runtime = manager
            .active_runtime()
            .await
            .expect("quorum runtime builds");
        assert_eq!(runtime.profile_id(), "team");
        assert!(runtime.agent().has_subagents());
        assert!(Arc::ptr_eq(&shared, &runtime.agent().storage_backend()));

        manager.shutdown().await;
    }

    // ---- 6.3 Protocol workspace threaded through profile runtimes ----

    const SINGLE_PROFILE_TOML: &str = r#"
[agent]
provider = "openai"
model = "gpt-4o-mini"

[agent.skills]
enabled = false

[dotagents]
enabled = true
global_enabled = false
"#;

    #[test]
    fn workspace_fallback_never_overrides_explicit_roots() {
        // An explicit workspace wins over a threaded fallback.
        let options = crate::dotagents::DotagentsLoadOptions::enabled()
            .with_workspace("/explicit")
            .with_workspace_fallback("/fallback");
        assert_eq!(options.workspace(), Some(std::path::Path::new("/explicit")));

        // A workspace root override also wins, since the load options already
        // selected their layer roots.
        let options = crate::dotagents::DotagentsLoadOptions::enabled()
            .with_workspace_root("/root-override")
            .with_workspace_fallback("/fallback");
        assert!(options.workspace().is_none());
        assert_eq!(
            options.workspace_root_override(),
            Some(std::path::Path::new("/root-override"))
        );

        // With neither configured, the fallback applies.
        let options =
            crate::dotagents::DotagentsLoadOptions::enabled().with_workspace_fallback("/fallback");
        assert_eq!(options.workspace(), Some(std::path::Path::new("/fallback")));
    }

    #[tokio::test]
    async fn profile_runtime_applies_threaded_protocol_workspace() {
        let dir = temp_profile_dir();
        write_profile(dir.path(), "solo.toml", SINGLE_PROFILE_TOML);

        // Protocol files live under `<workspace>/.agents/`.
        let workspace = tempfile::tempdir().expect("workspace dir");
        let agents_dir = workspace.path().join(".agents");
        std::fs::create_dir_all(&agents_dir).expect("create .agents");
        std::fs::write(
            agents_dir.join("agents.md"),
            "Repository protocol instructions",
        )
        .expect("write agents.md");

        let (infra, _infra_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "solo", infra)
            .with_dotagents_workspace(workspace.path());

        assert_eq!(manager.dotagents_workspace(), Some(workspace.path()));

        let runtime = manager
            .active_runtime()
            .await
            .expect("profile runtime builds with protocol workspace");

        // The protocol instructions reached the runtime's system prompt.
        let handle = runtime.agent().handle();
        let params = handle.config.provider.initial_config();
        assert!(
            params
                .system
                .iter()
                .any(|part| part == "Repository protocol instructions"),
            "profile runtime must apply the threaded protocol workspace: {:?}",
            params.system
        );

        manager.shutdown().await;
    }

    #[tokio::test]
    async fn profile_runtime_without_workspace_is_unaffected_by_protocol_files() {
        let dir = temp_profile_dir();
        write_profile(dir.path(), "solo.toml", SINGLE_PROFILE_TOML);

        let (infra, _infra_dir) = test_infra().await;
        let catalog = LocalProfileCatalog::builder()
            .include_embedded_default(false)
            .local_dir(dir.path())
            .build();
        let manager = ProfileRuntimeManager::with_infra(catalog, "solo", infra);

        assert!(manager.dotagents_workspace().is_none());

        let runtime = manager
            .active_runtime()
            .await
            .expect("profile runtime builds without protocol workspace");
        assert_eq!(runtime.profile_id(), "solo");

        manager.shutdown().await;
    }
}
