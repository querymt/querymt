//! Session services: task bookkeeping, history windows, turns, pruning, the
//! runtime context and remote sync.
//!
//! The storage contracts live in `querymt-agent-core`; they are re-exported
//! here under their old paths for the modules of this crate.

pub use error::{SessionError, SessionResult};
pub use querymt_agent_core::session::{
    backend, domain, domain_schedule, error, lifecycle, location, projection, ranges, repository,
    store,
};

pub mod history_window;
pub mod pruning;
pub mod remote_sync;
pub mod run_lease;
pub mod runtime;
pub mod task_service;
pub mod token_estimator;
pub mod turns;

pub use pruning::{
    PrunableToolResult, PruneAnalysis, PruneConfig, SimpleTokenEstimator, TokenEstimator,
    compute_prune_candidates,
};
pub use runtime::{RuntimeContext, SessionForkHelper};
pub use task_service::TaskService;

/// The session's immutable model and request settings as read at admission.
pub struct ModelSelectionSnapshot {
    pub llm_config: Option<store::LLMConfig>,
    pub provider_node_id: Option<String>,
    pub execution_config: Option<store::SessionExecutionConfig>,
}

impl ModelSelectionSnapshot {
    /// Resolve the model and route from the same control record where present.
    pub async fn read(
        store: &dyn store::SessionStore,
        session: &store::Session,
    ) -> SessionResult<Self> {
        let id = &session.public_id;
        let (config_id, provider_node_id) = match store.get_session_control(id).await? {
            Some(state) => (
                Some(state.effective_model.llm_config_id),
                state.effective_model.provider_node_id,
            ),
            None => (
                session.llm_config_id,
                store.get_session_provider_node_id(id).await?,
            ),
        };
        let llm_config = match config_id {
            Some(config_id) => store.get_llm_config(config_id).await?,
            None => None,
        };
        Ok(Self {
            llm_config,
            provider_node_id,
            execution_config: store.get_session_execution_config(id).await?,
        })
    }
}
