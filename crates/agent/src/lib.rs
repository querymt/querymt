// Lint guardrails (see "Lint guardrails" in AGENTS.md; thresholds in clippy.toml).
// Suppress with `#[expect(.., reason = "..")]`, never `#[allow]`: an `expect` fails
// the build once the code no longer needs it, so the suppressions only shrink.
#![warn(
    clippy::allow_attributes,
    clippy::allow_attributes_without_reason,
    clippy::dbg_macro,
    clippy::multiple_inherent_impl,
    clippy::todo
)]
#![forbid(clippy::too_many_arguments)]
#![cfg_attr(
    not(test),
    warn(
        clippy::excessive_nesting,
        clippy::fn_params_excessive_bools,
        clippy::large_futures,
        clippy::struct_excessive_bools,
        clippy::too_many_lines
    )
)]
#![recursion_limit = "256"]
//! `querymt-agent`: the composition root of the agent.
//!
//! The implementation lives in the packages below this crate: the layered
//! `querymt-agent-core`, `-index`, `-knowledge`, `-sqlite`, `-services`,
//! `-config` and `-kernel`, and the feature packages (`-mesh`, `-worktree`,
//! `-delegation`, `-skills`, `-dotagents`, `-hooks`, `-scheduler`,
//! `-providers`, `-middleware`, `-acp`). This crate composes them and adds the
//! high-level `api`, the WebSocket/dashboard `server`, `quorum` and
//! `profiles`. `querymt_agent::` is the one path for consumers and keeps its
//! module layout; the packages below it name each other directly.

pub mod acp;
pub mod api;
mod delivery;
pub mod global_services;
#[cfg(feature = "remote")]
pub mod mesh_access;
mod plugins;
pub mod prelude;
pub mod profile_host;
mod profile_methods;
pub mod profiles;
pub mod runner;
#[cfg(feature = "api")]
pub mod server;
pub mod session_title;
pub mod speech;
mod tool_images;

// Runtime layer.
pub use querymt_agent_config::{config, template};
/// Delegation (`querymt-agent-delegation`).
pub use querymt_agent_delegation as delegation;
/// The `.agents` Protocol (`querymt-agent-dotagents`).
pub use querymt_agent_dotagents as dotagents;
/// The hook engine and its extension (`querymt-agent-hooks`).
pub use querymt_agent_hooks as hooks;
#[cfg(feature = "plugin-loaders")]
pub mod plugin_update;
pub use querymt_agent_kernel::{chat_session, elicitation, error, mcp_auth, send_agent};
/// The middleware: the trait, driver and state of the kernel
/// (`querymt_agent_kernel::middleware`) and the built-in middleware of
/// `querymt-agent-middleware` (limits, context management, output-limit
/// recovery, the duplicate-call check, the parallel-edit guard, the agent
/// modes, `middleware_table`, `member_factory` and `MiddlewareBuilderExt`).
pub mod middleware {
    pub use querymt_agent_kernel::middleware::*;
    pub use querymt_agent_middleware::*;
    pub use querymt_agent_services::model_info::{CapabilityError, ModelInfoSource};
}
/// The skills and the slash commands (`querymt-agent-skills`).
pub use querymt_agent_skills as skills;
pub use querymt_agent_skills::slash_commands;
/// Control requests: the runtime's, and with the mesh its `mesh` and `remote` modules.
pub mod control {
    pub use querymt_agent_acp::elicitation_recovery;
    pub use querymt_agent_kernel::control::*;
    #[cfg(feature = "remote")]
    pub use querymt_agent_mesh::control::{mesh, remote};
    pub use querymt_agent_services::control::delegation_notifications;
}
pub use querymt_agent_providers::{auth, model_inventory, model_registry};
pub use querymt_agent_scheduler::scheduler;
pub use querymt_agent_scheduler::{Schedules, SchedulesCell};

/// The mesh's extensions (design D2): none in a build without the mesh.
fn mesh_extensions() -> Vec<querymt_agent_kernel::extension::ExtensionFactory> {
    #[cfg(feature = "remote")]
    {
        querymt_agent_mesh::extension::factories()
    }
    #[cfg(not(feature = "remote"))]
    {
        Vec::new()
    }
}

/// The extensions of this build, listed by the composition root (design D14),
/// and the cell that gives the typed scheduler extension of the runtime
/// they are installed in. The mesh comes first: the extensions after it read
/// what it sets in the runtime's state.
pub fn extensions() -> (
    Vec<querymt_agent_kernel::extension::ExtensionFactory>,
    SchedulesCell,
) {
    extensions_with_workspace(None)
}

/// Like [`extensions`], for a runtime that holds `service`: its worktree
/// extension is given the managed-workspace service (and, with it, the
/// placement provider and the `/worktree` surfaces).
pub fn extensions_with_workspace(
    service: Option<std::sync::Arc<querymt_agent_services::worktree::WorkspaceService>>,
) -> (
    Vec<querymt_agent_kernel::extension::ExtensionFactory>,
    SchedulesCell,
) {
    let (scheduler, schedules) = querymt_agent_scheduler::factory();
    // The worktree extension is the first of the build's list: the ten
    // `querymt/worktree/*` methods, `/worktree` as a prompt, and the
    // workspace service a member shares (design D14 contribution order).
    let mut factories = vec![querymt_agent_worktree::WorktreeExtension::factory(service)];
    // Auth, models and recipes (design D14 contribution order: after the
    // worktree, before the mesh, which reads the local models port).
    factories.extend(querymt_agent_providers::extensions());
    factories.extend(mesh_extensions());
    // What the skills give a member (its catalog), for every root with a roster.
    factories.push(querymt_agent_skills::extension::member_factory());
    factories.push(scheduler);
    (factories, schedules)
}

/// A runtime handle composed with this build's extensions. The extensions
/// are installed and not started; the composition root starts them with
/// `start_extensions`.
#[must_use]
pub fn local_handle(
    config: std::sync::Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
) -> querymt_agent_kernel::AgentRuntime {
    local_handle_with_schedules(config).0
}

/// Like [`local_handle`], with the scheduler extension of the runtime.
#[must_use]
pub fn local_handle_with_schedules(
    config: std::sync::Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
) -> (
    querymt_agent_kernel::AgentRuntime,
    std::sync::Arc<Schedules>,
) {
    local_handle_with_extensions(config, Vec::new())
}

/// Like [`local_handle_with_schedules`], with `first` installed before this
/// build's extensions: the hooks extension (`hooks::extension::factory`) of
/// an agent that runs hooks, which the builder lists the same way.
#[must_use]
pub fn local_handle_with_extensions(
    config: std::sync::Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
    first: Vec<querymt_agent_kernel::extension::ExtensionFactory>,
) -> (
    querymt_agent_kernel::AgentRuntime,
    std::sync::Arc<Schedules>,
) {
    local_handle_with_workspace(config, first, None)
}

/// Like [`local_handle_with_extensions`], for a runtime that holds `service`
/// (see [`extensions_with_workspace`]).
#[must_use]
pub fn local_handle_with_workspace(
    config: std::sync::Arc<querymt_agent_kernel::agent::agent_config::KernelContext>,
    first: Vec<querymt_agent_kernel::extension::ExtensionFactory>,
    service: Option<std::sync::Arc<querymt_agent_services::worktree::WorkspaceService>>,
) -> (
    querymt_agent_kernel::AgentRuntime,
    std::sync::Arc<Schedules>,
) {
    let (mut extensions, schedules) = extensions_with_workspace(service);
    extensions.splice(0..0, first);
    // The delivery extension is first of the root's list, the ACP extension
    // directly after it (and after the in-place `plugins`).
    extensions.insert(0, querymt_agent_acp::extension::factory());
    extensions.insert(0, plugins::Plugins::factory());
    extensions.insert(0, tool_images::ToolImages::factory());
    extensions.insert(0, profile_methods::Profiles::factory());
    extensions.insert(0, delivery::Delivery::factory());
    let handle = querymt_agent_kernel::AgentRuntime::from_config_with(config, extensions);
    let schedules = schedules
        .get()
        .expect("the handle installed the scheduler extension");
    (handle, schedules)
}

/// The agent layer: the kernel's, `SnapshotPolicy` of the core package, and
/// with the mesh its `remote` module (`querymt-agent-mesh`).
pub mod agent {
    pub use querymt_agent_core::config::execution::SnapshotPolicy;
    pub use querymt_agent_kernel::agent::*;
    #[cfg(feature = "remote")]
    pub use querymt_agent_mesh as remote;
}

// Services, index and core layers.
pub use querymt_agent_core::events;
pub use querymt_agent_core::hash;
pub use querymt_agent_core::model;
pub use querymt_agent_index as index;
pub use querymt_agent_services::{
    accounting, event_fanout, event_sink, export, model_heuristics, model_info,
    session_event_stream, snapshot, tasks, verification, workspace_query,
};

// Re-export SecretStore at crate root so it is available without the `oauth`
// feature.  Dashboard and ACP builds use this for plain API-key storage.
pub use querymt_utils::secret_store::SecretStore;

/// Knowledge: the contract and text processing of the core package, the
/// repository service of `querymt-agent-knowledge`, the SQLite store and the host.
pub mod knowledge {
    pub mod host;
    pub use querymt_agent_core::knowledge::text_processing;
    pub use querymt_agent_core::knowledge::*;
    pub use querymt_agent_knowledge as repository;
    pub use querymt_agent_sqlite::knowledge::sqlite;
}

/// Sessions: core contracts, SQLite storage and the runtime's provider.
pub mod session {
    pub use querymt_agent_core::session::repository::ScheduleRepository;
    pub use querymt_agent_kernel::session::*;
    pub use querymt_agent_services::session::{TaskService, run_lease, task_service};
    pub use querymt_agent_sqlite::repo_schedule;
    pub use querymt_agent_sqlite::session::{
        repo_artifact, repo_decision, repo_delegation, repo_intent, repo_progress, repo_session,
        repo_task, schema, sqlite_storage,
    };
    pub use repo_artifact::SqliteArtifactRepository;
    pub use repo_decision::SqliteDecisionRepository;
    pub use repo_delegation::SqliteDelegationRepository;
    pub use repo_intent::SqliteIntentRepository;
    pub use repo_progress::SqliteProgressRepository;
    pub use repo_schedule::SqliteScheduleRepository;
    pub use repo_session::SqliteSessionRepository;
    pub use repo_task::SqliteTaskRepository;
    pub use sqlite_storage::SqliteStorage;
}

/// Tools: the services-layer tools plus the agent-aware built-ins.
pub mod tools {
    pub use querymt_agent_services::tools::*;

    /// Built-in tools: the services-layer set with the runtime's additions.
    pub mod builtins {
        pub use querymt_agent_config::config::builtin_tool_names;
        pub use querymt_agent_delegation::DelegateTool;
        pub use querymt_agent_kernel::agent::builtin_tools::all_builtin_tools;
        #[cfg(feature = "remote")]
        pub use querymt_agent_mesh::builtin_tools::{
            RouteDelegationToPeerTool, UseRemoteProviderTool,
        };
        pub use querymt_agent_services::tools::builtins::*;
    }
}

/// Managed worktrees: the services layer plus the SQLite registry.
pub mod worktree {
    #[cfg(test)]
    pub use querymt_agent_services::worktree::test_support;
    pub use querymt_agent_services::worktree::*;
    pub use querymt_agent_sqlite::repo_workspace;
    pub use repo_workspace::SqliteWorkspaceRepository;
}

#[cfg(test)]
pub use querymt_agent_kernel::test_utils;

/// Runtime tests that exercise the top layer (`api`, `profiles`, websocket).
#[cfg(test)]
mod runtime_tests;

// Re-export top-level error type
pub use error::AgentError;

// Re-export main agent types for backward compatibility
pub use agent::{AgentRuntime, KernelContext, SessionActor, SessionRegistry};
