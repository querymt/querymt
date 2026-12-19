//! What a session records about the profile it runs in, and the view of a
//! materialized profile runtime (design D3, task 7.9). The `SessionHost` port
//! of `session_host.rs` answers with these, so they are kernel data; the
//! profile catalog and the profile host stay in `profile_host.rs`.

use crate::agent::AgentRuntime;
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

/// Existing config shape that a profile resolves to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ProfileConfigKind {
    /// One agent configuration.
    Single,
    /// A quorum configuration.
    Quorum,
}

/// Location of a profile config.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ProfileSource {
    /// A config embedded in the binary, by key.
    Embedded {
        /// The embedded key.
        key: String,
    },
    /// Inline TOML embedded in the binary, by key.
    EmbeddedToml {
        /// The embedded key.
        key: String,
    },
    /// A config file on disk.
    LocalPath {
        /// The file's path.
        path: PathBuf,
    },
}

/// Metadata exposed by the profile catalog without requiring full config loading.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ProfileMetadata {
    /// The profile's id.
    pub id: String,
    /// The display name.
    pub name: String,
    /// The description, if the catalog has one.
    pub description: Option<String>,
    /// The catalog's tags.
    pub tags: Vec<String>,
    /// Where the profile's config is.
    pub source: ProfileSource,
    /// The config shape, when known without loading the config.
    pub config_kind: Option<ProfileConfigKind>,
    /// A fingerprint of the config, when known.
    pub fingerprint: Option<String>,
}

/// Binding between a session id and the profile runtime that owns it.
///
/// This matters because resume/routing code must know which profile runtime and
/// concrete agent own a session. Root sessions leave `agent_id` unset; sub-agent
/// sessions name the agent that must materialize them.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SessionProfileBinding {
    /// The owning profile.
    pub profile_id: String,
    /// The sub-agent that owns the session; `None` for the profile's root.
    pub agent_id: Option<String>,
    /// The profile's fingerprint when the binding was written.
    pub profile_fingerprint: Option<String>,
    /// The profile's source label when the binding was written.
    pub profile_source: Option<String>,
    /// The profile's config kind label when the binding was written.
    pub profile_config_kind: Option<String>,
    /// The digest of the provider lock, if the profile has one.
    pub provider_lock_digest: Option<String>,
    /// The provider lock as JSON, if the profile has one.
    pub provider_locks_json: Option<String>,
}

/// One provider of a resolved provider lock.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedProviderLockEntry {
    /// The logical provider name of the profile.
    pub logical_name: String,
    /// The provider factory.
    pub factory: String,
    /// The plugin artifact it was resolved to.
    pub artifact: String,
    /// The plugin kind.
    pub kind: String,
    /// The plugin API version, if any.
    pub plugin_api: Option<u32>,
    /// The features.
    pub features: Vec<String>,
    /// The signer, if any.
    pub signer: Option<String>,
}

/// The providers a profile runtime was built with, and their digest.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct ResolvedProfileProviderLock {
    /// The digest over the entries.
    pub digest: String,
    /// The entries, by logical name.
    pub providers: BTreeMap<String, ResolvedProviderLockEntry>,
}

impl ProfileMetadata {
    /// The binding of a root session of this profile (no lock fields).
    pub fn session_binding(&self) -> SessionProfileBinding {
        SessionProfileBinding {
            profile_id: self.id.clone(),
            agent_id: None,
            profile_fingerprint: self.fingerprint.clone(),
            profile_source: Some(self.source.storage_label()),
            profile_config_kind: self
                .config_kind
                .map(|kind| kind.storage_label().to_string()),
            provider_lock_digest: None,
            provider_locks_json: None,
        }
    }
}

impl ProfileConfigKind {
    /// The label stored in a session binding.
    pub fn storage_label(self) -> &'static str {
        match self {
            ProfileConfigKind::Single => "single",
            ProfileConfigKind::Quorum => "quorum",
        }
    }
}

impl ProfileSource {
    /// The label stored in a session binding.
    pub fn storage_label(&self) -> String {
        match self {
            ProfileSource::Embedded { key } | ProfileSource::EmbeddedToml { key } => {
                format!("embedded:{key}")
            }
            ProfileSource::LocalPath { path } => format!("local:{}", path.display()),
        }
    }
}

/// Runtime-side view of a materialized profile runtime.
///
/// Runtime code only reads the root agent handle and the sub-agent handles of a
/// profile runtime; the top crate keeps the full `ProfileRuntime` (which owns an
/// `api::Agent`).
#[derive(Clone)]
pub struct ProfileRuntimeView {
    /// The profile's catalog metadata.
    pub metadata: ProfileMetadata,
    /// The profile's root runtime.
    pub handle: Arc<AgentRuntime>,
    /// The provider lock it was built with, if any.
    pub provider_lock: Option<ResolvedProfileProviderLock>,
}

impl ProfileRuntimeView {
    /// The profile's id.
    pub fn profile_id(&self) -> &str {
        &self.metadata.id
    }

    /// The profile's root runtime.
    pub fn handle(&self) -> Arc<AgentRuntime> {
        self.handle.clone()
    }

    /// The binding of a root session of this runtime, with its lock.
    pub fn session_binding(&self) -> SessionProfileBinding {
        let mut binding = self.metadata.session_binding();
        if let Some(lock) = &self.provider_lock {
            binding.provider_lock_digest = Some(lock.digest.clone());
            binding.provider_locks_json = serde_json::to_string(lock).ok();
        }
        binding
    }

    /// The runtime that hosts a session of `agent_id` (`None`: the root).
    pub fn session_handle(&self, agent_id: Option<&str>) -> Option<Arc<AgentRuntime>> {
        match agent_id {
            Some(agent_id) => self.handle.local_member(agent_id),
            None => Some(self.handle.clone()),
        }
    }
}
