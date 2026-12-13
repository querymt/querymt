use crate::agent::LocalAgentHandle;
use querymt_agent_core::delegation::model_overrides::DelegateModelOverrideStore;
use querymt_agent_core::delegation::roster::AgentInfo;
use std::sync::Arc;

/// The runtimes a runtime has derived as members (design D3, deviations.md
/// DEV-91 point 2, DEV-100). A list port: the delegation extension provides
/// it, and the kernel walks it where it must reach a member (shutdown,
/// pending elicitations, the members' session registries and client
/// bridges), lists the members' descriptions and reads the delegate model
/// overrides of the runtime.
///
/// A runtime nobody provides it for has no members, no roster to list and
/// no overrides.
pub trait MemberRuntimes: Send + Sync {
    /// The members that have been built, in ID order. A member that is only
    /// listed and not yet built is not in it.
    fn built(&self) -> Vec<Arc<LocalAgentHandle>>;

    /// The local member `id`, built on first use: `None` for an unknown id,
    /// a remote member and a member that cannot be built.
    fn local(&self, id: &str) -> Option<Arc<LocalAgentHandle>>;

    /// The description of every member of the roster, built or not, in the
    /// roster's order. Builds none.
    fn infos(&self) -> Vec<AgentInfo>;

    /// The `provider/model` the member `id` is configured with, when its
    /// configuration names both. Reads the configuration and builds none.
    fn configured_model_id(&self, id: &str) -> Option<String>;

    /// The store of the delegate model overrides of this runtime's sessions.
    fn model_overrides(&self) -> Option<DelegateModelOverrideStore>;
}
