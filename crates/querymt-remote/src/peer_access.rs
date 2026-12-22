//! Host-owned mesh sharing policy, independent of discovery and membership.

use std::collections::HashSet;

use serde::{Deserialize, Serialize};
use thiserror::Error;

use crate::NodeId;

pub mod defaults;
pub mod quota;
mod store;
pub use defaults::{AccessDefaults, MeshAccessConfig, TrustScopeConfig};
pub use store::{
    GrantStore, GrantStoreError, PeerGrantState, PolicyChange, PolicyEffect, wait_for_policy_loss,
};

/// Where a peer's effective grant comes from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum GrantSource {
    /// The owner saved a grant for this peer. It replaces every default.
    Explicit,
    /// No saved grant: the union of the host defaults that currently apply.
    /// `defaults` names them (`lan`, `trust:<scope>`); empty means No access.
    Default { defaults: Vec<String> },
}

/// Durable key for one direction of sharing between two authenticated peers.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct PeerGrantKey {
    /// The identity of the host sharing resources.
    pub host: NodeId,
    /// The identity of the recipient of the grant.
    pub peer: NodeId,
}

/// Resources available to one peer on the host. Missing policy is No access.
#[derive(Debug, Clone, Default, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum PeerGrant {
    #[default]
    None,
    Full,
    Custom {
        sessions: bool,
        filesystem: bool,
        #[serde(default)]
        shell: bool,
        providers: Vec<ProviderGrant>,
    },
}

/// A shared provider and its model selection (quota configuration is separate).
#[typeshare::typeshare]
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct ProviderGrant {
    pub provider_id: String,
    pub models: ModelSelection,
}

/// Which canonical model IDs a shared provider makes available.
#[derive(Debug, Clone, Deserialize, Serialize, PartialEq, Eq)]
#[serde(tag = "mode", rename_all = "snake_case", deny_unknown_fields)]
pub enum ModelSelection {
    All,
    Selected { model_ids: Vec<String> },
}

/// The host rejected a grant before applying it.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Error)]
pub enum InvalidPeerGrant {
    #[error("filesystem access requires session access")]
    FilesystemRequiresSessions,
    #[error("shell access requires filesystem access")]
    ShellRequiresFilesystem,
    #[error("provider IDs must be nonempty and unique")]
    InvalidProviders,
    #[error("a model selection must contain nonempty, unique IDs")]
    InvalidModels,
}

impl PeerGrant {
    /// Check the shape and v1 capability constraints of a proposed grant.
    /// Canonical IDs must additionally be checked against the host catalog by the owner API.
    pub fn validate(&self) -> Result<(), InvalidPeerGrant> {
        let Self::Custom {
            sessions,
            filesystem,
            shell,
            providers,
        } = self
        else {
            return Ok(());
        };
        if *filesystem && !sessions {
            return Err(InvalidPeerGrant::FilesystemRequiresSessions);
        }
        if *shell && !filesystem {
            return Err(InvalidPeerGrant::ShellRequiresFilesystem);
        }
        let mut ids = HashSet::with_capacity(providers.len());
        for provider in providers {
            if !valid_id(&provider.provider_id) || !ids.insert(&provider.provider_id) {
                return Err(InvalidPeerGrant::InvalidProviders);
            }
            if let ModelSelection::Selected { model_ids } = &provider.models {
                let mut ids = HashSet::with_capacity(model_ids.len());
                if model_ids.is_empty()
                    || model_ids.iter().any(|id| !valid_id(id) || !ids.insert(id))
                {
                    return Err(InvalidPeerGrant::InvalidModels);
                }
            }
        }
        Ok(())
    }

    /// Combine two grants, allowing whatever either one allows.
    /// The union of valid grants is valid.
    #[must_use]
    pub fn union(self, other: Self) -> Self {
        match (self, other) {
            (Self::Full, _) | (_, Self::Full) => Self::Full,
            (Self::None, grant) | (grant, Self::None) => grant,
            (
                Self::Custom {
                    sessions,
                    filesystem,
                    shell,
                    mut providers,
                },
                Self::Custom {
                    sessions: other_sessions,
                    filesystem: other_filesystem,
                    shell: other_shell,
                    providers: other_providers,
                },
            ) => {
                for grant in other_providers {
                    match providers
                        .iter_mut()
                        .find(|existing| existing.provider_id == grant.provider_id)
                    {
                        None => providers.push(grant),
                        Some(existing) => {
                            existing.models = match (
                                std::mem::replace(&mut existing.models, ModelSelection::All),
                                grant.models,
                            ) {
                                (
                                    ModelSelection::Selected { mut model_ids },
                                    ModelSelection::Selected { model_ids: more },
                                ) => {
                                    for id in more {
                                        if !model_ids.contains(&id) {
                                            model_ids.push(id);
                                        }
                                    }
                                    ModelSelection::Selected { model_ids }
                                }
                                _ => ModelSelection::All,
                            };
                        }
                    }
                }
                Self::Custom {
                    sessions: sessions || other_sessions,
                    filesystem: filesystem || other_filesystem,
                    shell: shell || other_shell,
                    providers,
                }
            }
        }
    }

    /// Whether the peer may access host sessions.
    pub fn allows_sessions(&self) -> bool {
        matches!(self, Self::Full | Self::Custom { sessions: true, .. })
    }

    /// Whether the peer may access session workspace files, subject to confinement.
    pub fn allows_filesystem(&self) -> bool {
        matches!(
            self,
            Self::Full
                | Self::Custom {
                    sessions: true,
                    filesystem: true,
                    ..
                }
        )
    }

    /// Whether the peer may invoke the unsandboxed shell, subject to host tool policy.
    pub fn allows_shell(&self) -> bool {
        matches!(self, Self::Full)
            || self.allows_filesystem() && matches!(self, Self::Custom { shell: true, .. })
    }

    /// Whether the grant reaches the provider at all, for some model.
    pub fn allows_provider(&self, provider: &str) -> bool {
        match self {
            Self::Full => true,
            Self::Custom { providers, .. } => {
                providers.iter().any(|grant| grant.provider_id == provider)
            }
            Self::None => false,
        }
    }

    /// Check a resolved host provider/model pair. This does not check available quota.
    pub fn allows_model(&self, provider: &str, model: &str) -> bool {
        match self {
            Self::Full => true,
            Self::Custom { providers, .. } => providers
                .iter()
                .find(|grant| grant.provider_id == provider)
                .is_some_and(|grant| match &grant.models {
                    ModelSelection::All => true,
                    ModelSelection::Selected { model_ids } => {
                        model_ids.iter().any(|id| id == model)
                    }
                }),
            Self::None => false,
        }
    }
}

pub(crate) fn valid_id(value: &str) -> bool {
    !value.is_empty() && value.trim() == value && !value.chars().any(char::is_control)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn peer_access_defaults_to_no_access() {
        let grant = PeerGrant::default();
        assert!(!grant.allows_sessions());
        assert!(!grant.allows_filesystem());
        assert!(!grant.allows_model("example", "model-1"));
        assert!(!grant.allows_shell());
    }

    #[test]
    fn peer_access_validates_restricted_capability_combinations() {
        let custom = |sessions, filesystem, shell| PeerGrant::Custom {
            sessions,
            filesystem,
            shell,
            providers: vec![],
        };
        assert_eq!(
            custom(false, true, true).validate(),
            Err(InvalidPeerGrant::FilesystemRequiresSessions)
        );
        assert_eq!(
            custom(true, false, true).validate(),
            Err(InvalidPeerGrant::ShellRequiresFilesystem)
        );
        let json = json!({"mode": "custom", "sessions": true, "filesystem": true, "providers": []});
        let grant: PeerGrant = serde_json::from_value(json).unwrap();
        assert_eq!(grant, custom(true, true, false));
        assert_eq!(serde_json::to_value(&grant).unwrap()["shell"], false);
        assert!(!grant.allows_shell());
        let grant = custom(true, true, true);
        grant.validate().unwrap();
        assert!(grant.allows_shell());
        assert!(PeerGrant::Full.allows_shell());
    }

    #[test]
    fn peer_access_distinguishes_selected_and_all_models() {
        let grant = PeerGrant::Custom {
            sessions: false,
            filesystem: false,
            shell: false,
            providers: vec![
                ProviderGrant {
                    provider_id: "selected".into(),
                    models: ModelSelection::Selected {
                        model_ids: vec!["model-1".into()],
                    },
                },
                ProviderGrant {
                    provider_id: "all".into(),
                    models: ModelSelection::All,
                },
            ],
        };
        grant.validate().unwrap();
        assert!(grant.allows_model("selected", "model-1"));
        assert!(!grant.allows_model("selected", "new-model"));
        assert!(grant.allows_model("all", "new-model"));
        assert!(!grant.allows_model("other", "model-1"));
        assert!(PeerGrant::Full.allows_model("all", "new-model"));
    }
}
