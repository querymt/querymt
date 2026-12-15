//! The ports a turn asks, carried on the config like the stage table
//! (deviations.md DEV-69, DEV-78 item 4, DEV-80 item 1). A turn holds its
//! config and no runtime handle, so the `SessionTools` list and the
//! `PromptExpansion`, `CommandCatalog` and `ModelSelection` providers are per
//! config, filled by both install paths.

use super::command_catalog::CommandCatalog;
use super::model_selection::ModelSelection;
use super::prompt_expansion::PromptExpansion;
use super::session_tools::SessionTools;
use querymt_agent_core::type_map::TypeMap;
use std::sync::Arc;

/// The providers of the ports a turn asks.
#[derive(Default)]
pub struct TurnPorts {
    pub(super) session_tools: Vec<Arc<dyn SessionTools>>,
    pub(super) prompt_expansion: Option<Arc<dyn PromptExpansion>>,
    pub(super) command_catalogs: Vec<Arc<dyn CommandCatalog>>,
    pub(super) model_selection: Option<Arc<dyn ModelSelection>>,
    /// What the extensions registered for their tools
    /// (`AgentRuntimeBuilder::tool_state`).
    pub(super) tool_state: Arc<TypeMap>,
}

impl TurnPorts {
    /// The session-tools providers, in contribution order.
    #[must_use]
    pub fn session_tools(&self) -> &[Arc<dyn SessionTools>] {
        &self.session_tools
    }

    /// The prompt-expansion provider, if there is one.
    #[must_use]
    pub fn prompt_expansion(&self) -> Option<&Arc<dyn PromptExpansion>> {
        self.prompt_expansion.as_ref()
    }

    /// The command-catalog providers, in contribution order.
    #[must_use]
    pub fn command_catalogs(&self) -> &[Arc<dyn CommandCatalog>] {
        &self.command_catalogs
    }

    /// The values the extensions registered for their tools, which the
    /// kernel puts into each tool context it builds.
    #[must_use]
    pub(crate) fn tool_state(&self) -> &Arc<TypeMap> {
        &self.tool_state
    }

    /// The model-selection provider, if there is one.
    #[must_use]
    pub(crate) fn model_selection(&self) -> Option<&Arc<dyn ModelSelection>> {
        self.model_selection.as_ref()
    }
}

/// The config's slot of [`TurnPorts`]. A clone of a config starts with the
/// original's providers; installing extensions on a runtime replaces the
/// providers of that runtime's config.
pub struct TurnPortsSlot(arc_swap::ArcSwap<TurnPorts>);

impl TurnPortsSlot {
    pub(crate) fn new(ports: Arc<TurnPorts>) -> Self {
        Self(arc_swap::ArcSwap::new(ports))
    }

    pub(crate) fn store(&self, ports: Arc<TurnPorts>) {
        self.0.store(ports);
    }

    /// The providers the slot holds now.
    pub fn load(&self) -> Arc<TurnPorts> {
        self.0.load_full()
    }
}

impl Clone for TurnPortsSlot {
    fn clone(&self) -> Self {
        Self::new(self.load())
    }
}
