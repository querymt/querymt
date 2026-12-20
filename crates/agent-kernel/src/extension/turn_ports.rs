//! The ports the kernel reads from the config, carried on the config like the
//! stage table (deviations.md DEV-69, DEV-78 item 4, DEV-80 item 1, DEV-178
//! answer 3). The slot holds the ports the kernel reads during a turn and when
//! a session is created, loaded or forked: a turn holds its config and no
//! runtime handle, and a materializer holds its config only, so the
//! `SessionTools` list and the `PromptExpansion`, `CommandCatalog`,
//! `ModelSelection` and `SessionPlacement` providers are per config, filled by
//! both install paths.

use super::command_catalog::CommandCatalog;
use super::model_selection::ModelSelection;
use super::prompt_expansion::PromptExpansion;
use super::session_placement::SessionPlacement;
use super::session_tools::SessionTools;
use querymt_agent_core::type_map::TypeMap;
use std::sync::Arc;

/// The providers of the ports the kernel reads from the config, during a turn
/// and when a session is created, loaded or forked.
#[derive(Default)]
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(unreachable_pub, reason = "pub for test-support users")
)]
pub struct TurnPorts {
    pub(super) session_tools: Vec<Arc<dyn SessionTools>>,
    pub(super) prompt_expansion: Option<Arc<dyn PromptExpansion>>,
    pub(super) command_catalogs: Vec<Arc<dyn CommandCatalog>>,
    pub(super) model_selection: Option<Arc<dyn ModelSelection>>,
    pub(super) session_placement: Option<Arc<dyn SessionPlacement>>,
    /// What the extensions registered for their tools
    /// (`AgentRuntimeBuilder::tool_state`).
    pub(super) tool_state: Arc<TypeMap>,
}

impl TurnPorts {
    /// The session-tools providers, in contribution order.
    #[must_use]
    pub(crate) fn session_tools(&self) -> &[Arc<dyn SessionTools>] {
        &self.session_tools
    }

    /// The prompt-expansion provider, if there is one.
    #[must_use]
    pub(crate) fn prompt_expansion(&self) -> Option<&Arc<dyn PromptExpansion>> {
        self.prompt_expansion.as_ref()
    }

    /// The command-catalog providers, in contribution order.
    #[must_use]
    pub(crate) fn command_catalogs(&self) -> &[Arc<dyn CommandCatalog>] {
        &self.command_catalogs
    }

    /// The values the extensions registered for their tools, which the
    /// kernel puts into each tool context it builds.
    #[must_use]
    pub(crate) fn tool_state(&self) -> &Arc<TypeMap> {
        &self.tool_state
    }

    /// The ports of a composition whose only provider is this placement, for
    /// the kernel's tests of its own refusals and orderings.
    #[cfg(test)]
    pub(crate) fn placing(placement: Arc<dyn SessionPlacement>) -> Self {
        Self {
            session_placement: Some(placement),
            ..Self::default()
        }
    }

    /// The model-selection provider, if there is one.
    #[must_use]
    pub(crate) fn model_selection(&self) -> Option<&Arc<dyn ModelSelection>> {
        self.model_selection.as_ref()
    }

    /// The placement provider, if there is one. A runtime without one has no
    /// placement: a session lives in the directory it was asked for.
    #[must_use]
    pub(crate) fn session_placement(&self) -> Option<&Arc<dyn SessionPlacement>> {
        self.session_placement.as_ref()
    }
}

/// The config's slot of [`TurnPorts`]. A clone of a config starts with the
/// original's providers; installing extensions on a runtime replaces the
/// providers of that runtime's config.
#[cfg_attr(
    not(any(test, feature = "test-support")),
    expect(unreachable_pub, reason = "pub for test-support users")
)]
pub struct TurnPortsSlot(arc_swap::ArcSwap<TurnPorts>);

impl TurnPortsSlot {
    pub(crate) fn new(ports: Arc<TurnPorts>) -> Self {
        Self(arc_swap::ArcSwap::new(ports))
    }

    pub(crate) fn store(&self, ports: Arc<TurnPorts>) {
        self.0.store(ports);
    }

    test_support_pub! {
    /// The providers the slot holds now.
    fn load(&self) -> Arc<TurnPorts> {
        self.0.load_full()
    }
    }
}

impl Clone for TurnPortsSlot {
    fn clone(&self) -> Self {
        Self::new(self.load())
    }
}
