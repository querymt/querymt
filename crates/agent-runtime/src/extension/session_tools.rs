//! The `SessionTools` list port and the context its members, and those of
//! `PromptExpansion` and `CommandCatalog`, take (design D6, deviations.md
//! DEV-78 (A), DEV-80).

use crate::agent::agent_config::KernelContext;
use crate::agent::core::{McpToolState, SessionRuntime, ToolConfig};
use querymt_agent_core::events::AgentEventKind;
use querymt_agent_core::type_map::TypeMap;
use querymt_agent_services::event_sink::EventSink;
use querymt_agent_services::tools::Tool;
use std::path::Path;
use std::sync::Arc;

/// The per-session map of typed extension state (design D7): one `Arc<T>`
/// per type. The runtime of a live session holds one, so a turn, and a caller
/// without an actor, reach what an extension keeps for that session.
#[derive(Default)]
pub struct SessionExt(parking_lot::Mutex<TypeMap>);

impl SessionExt {
    /// The state of type `T`, if an extension stored one.
    #[must_use]
    pub fn get<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.0.lock().get::<Arc<T>>().cloned()
    }

    /// The state of type `T`, created with `init` on first use. `init` runs
    /// at most once per type, under the lock of the map, so it must not call
    /// back into the map.
    pub fn get_or_insert_with<T: Send + Sync + 'static>(&self, init: impl FnOnce() -> T) -> Arc<T> {
        self.0
            .lock()
            .get_or_insert_with(|| Arc::new(init()))
            .clone()
    }
}

/// The facts a session-scoped port member is given. It is a view over the
/// session, not the runtime: no `SessionRuntime` is reachable from it.
pub struct SessionToolsCx<'a> {
    session_id: &'a str,
    cwd: Option<&'a Path>,
    mcp_tools: Option<&'a Arc<McpToolState>>,
    tool_config: Option<&'a ToolConfig>,
    state: &'a SessionExt,
    config: &'a KernelContext,
    collect_span: Option<&'a tracing::Span>,
}

impl<'a> SessionToolsCx<'a> {
    /// The context of a session that has a runtime and a turn's tool
    /// selection.
    pub(crate) fn of_runtime(
        config: &'a KernelContext,
        runtime: &'a SessionRuntime,
        session_id: &'a str,
        tool_config: Option<&'a ToolConfig>,
    ) -> Self {
        Self {
            session_id,
            cwd: runtime.cwd.as_deref(),
            mcp_tools: Some(&runtime.mcp_tool_state),
            tool_config,
            state: &runtime.ext,
            config,
            collect_span: None,
        }
    }

    /// The context of a session that has no live runtime (an idle session's
    /// catalog): its working directory and a map the caller owns.
    pub(crate) fn detached(
        config: &'a KernelContext,
        session_id: &'a str,
        cwd: Option<&'a Path>,
        state: &'a SessionExt,
    ) -> Self {
        Self {
            session_id,
            cwd,
            mcp_tools: None,
            tool_config: None,
            state,
            config,
            collect_span: None,
        }
    }

    /// The same context, with the span that records the tool collection.
    #[must_use]
    pub(crate) fn with_collect_span(mut self, span: &'a tracing::Span) -> Self {
        self.collect_span = Some(span);
        self
    }

    /// Whether the context is of a session with a live runtime (not an idle
    /// session's catalog).
    #[must_use]
    pub fn is_live(&self) -> bool {
        self.mcp_tools.is_some()
    }

    /// The session's id.
    #[must_use]
    pub fn session_id(&self) -> &str {
        self.session_id
    }

    /// The session's working directory.
    #[must_use]
    pub fn cwd(&self) -> Option<&Path> {
        self.cwd
    }

    /// The session's live MCP tool state; `None` for a context without a
    /// runtime.
    #[must_use]
    pub fn mcp_tools(&self) -> Option<&Arc<McpToolState>> {
        self.mcp_tools
    }

    /// The turn's tool selection; `None` outside a turn.
    #[must_use]
    pub fn tool_config(&self) -> Option<&ToolConfig> {
        self.tool_config
    }

    /// The session's state of type `T`, if an extension stored one.
    #[must_use]
    pub fn ext<T: Send + Sync + 'static>(&self) -> Option<Arc<T>> {
        self.state.get::<T>()
    }

    /// The session's state of type `T`, created with `init` on first use.
    pub fn ext_or_insert_with<T: Send + Sync + 'static>(&self, init: impl FnOnce() -> T) -> Arc<T> {
        self.state.get_or_insert_with(init)
    }

    /// Emits `kind` on the session's event stream: the call the code made
    /// with `config.emit_event(session_id, ..)`. The session is the context's.
    pub fn emit(&self, kind: AgentEventKind) {
        self.config.emit_event(self.session_id, kind);
    }

    /// Records `value` on the span of the tool collection, if the turn has
    /// one (`skill_refresh_us`, `skill_refresh_entries`).
    pub fn record_collect_span(&self, field: &str, value: u64) {
        if let Some(span) = self.collect_span {
            span.record(field, value);
        }
    }

    /// An emitter for this session that outlives the context (a watch task).
    #[must_use]
    pub fn emitter(&self) -> SessionEmitter {
        SessionEmitter {
            sink: self.config.event_sink.clone(),
            session_id: self.session_id.to_owned(),
            workspace_service: self.config.workspace_service().is_some(),
        }
    }

    /// The agent's workspace index manager, for a provider that watches the
    /// session's folder.
    #[must_use]
    pub fn workspace_manager(
        &self,
    ) -> kameo::actor::ActorRef<querymt_agent_index::WorkspaceIndexManagerActor> {
        self.config.workspace_manager_actor.clone()
    }

    /// Whether the agent has a workspace service (what the built-in commands
    /// `/worktree` needs).
    #[must_use]
    pub fn has_workspace_service(&self) -> bool {
        self.config.workspace_service().is_some()
    }
}

/// Emits events for one session after the context that made it is gone.
#[derive(Clone)]
pub struct SessionEmitter {
    sink: Arc<EventSink>,
    session_id: String,
    workspace_service: bool,
}

impl SessionEmitter {
    /// Emits `kind` on the session's event stream.
    pub fn emit(&self, kind: AgentEventKind) {
        self.sink.session_stream(&self.session_id).emit(kind);
    }

    /// Tells the session's clients its command list changed: `user_commands`
    /// followed by the built-ins the host can run (the kernel appends them).
    pub fn commands_changed(&self, user_commands: Vec<crate::acp::protocol::AvailableCommand>) {
        let mut update = crate::acp::protocol::AvailableCommandsUpdate::new(user_commands);
        super::command_catalog::append_builtins(
            &mut update,
            querymt_agent_core::slash::builtin::BuiltinHost {
                local: true,
                workspace_service: self.workspace_service,
            },
        );
        self.emit(AgentEventKind::SlashCommandsChanged {
            commands: serde_json::to_value(&update.available_commands).unwrap_or_default(),
        });
    }
}

/// Tools that are bound to one session (design D6). A list port, asked in
/// contribution order. Skills are the case: a session-bound tool and a notice
/// about skills that could not be loaded.
///
/// Both members are synchronous: `build_tool_set` is, and some of its callers
/// have no actor (deviations.md DEV-78).
pub trait SessionTools: Send + Sync {
    /// The tools this provider adds for the session of `cx`.
    fn bind(&self, cx: &SessionToolsCx<'_>) -> Vec<Arc<dyn Tool>>;

    /// Called with the tools a request offers, so the provider can announce
    /// what it knows about them. Does nothing by default.
    fn offered(&self, _cx: &SessionToolsCx<'_>, _offered: &[querymt::chat::Tool]) {}
}
