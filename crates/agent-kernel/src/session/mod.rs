pub use error::{SessionError, SessionResult};
// Kernel contract: the production code of `querymt-agent-acp`, `-delegation`, `-dotagents`, `-mesh`,
// `-providers`, `-scheduler`, `-worktree` and `querymt-agent` names these paths.
pub use querymt_agent_core::session::{
    domain, domain_schedule, error, lifecycle, location, projection, ranges, repository, store,
};

pub(crate) mod context_budget;
pub mod local_copy;
mod oauth_key_resolver;
pub mod provider;
pub mod provider_config;
pub mod summary_fit;
pub use provider::{SessionHandle, SessionProvider};
pub(crate) use querymt_agent_services::session::run_lease;
pub mod run_reconcile;
// Test-support re-export for the tests of `querymt-agent-acp`, `-delegation`, `-dotagents`, `-mesh`,
// `-middleware`, `-providers`, `-scheduler`, `-worktree` and `querymt-agent`.
#[cfg(any(test, feature = "test-support"))]
pub use querymt_agent_sqlite::session::{schema, sqlite_storage};
// Test-support re-export for the same tests.
#[cfg(any(test, feature = "test-support"))]
pub use sqlite_storage::SqliteStorage;

// Compaction system (3-layer)
pub mod compaction;
pub use compaction::{
    CompactionDispatch, CompactionResult, SessionCompaction, filter_to_effective_history,
    get_last_compaction, has_compaction,
};
pub use pruning::{
    PrunableToolResult, PruneAnalysis, PruneConfig, SimpleTokenEstimator, TokenEstimator,
    compute_prune_candidates,
};
// Kernel contract: the production code of `querymt-agent-delegation` and `querymt-agent-hooks` names this path.
pub use querymt_agent_services::session::pruning;

// Storage backend abstraction
pub mod backend;
pub use backend::StorageBackend;

// Repository implementations (SQLite; test and `test-support` only, the top crate
// re-exports them for applications).
// Test-support re-export for the tests of `querymt-agent-scheduler`.
#[cfg(any(test, feature = "test-support"))]
pub use querymt_agent_sqlite::repo_schedule;
// Test-support re-export for the tests of `querymt-agent-scheduler`.
#[cfg(any(test, feature = "test-support"))]
pub use repo_schedule::SqliteScheduleRepository;

// Schedule domain types
// Kernel contract: the production code of `querymt-agent-dotagents`, `-mesh` and `-scheduler` names these types.
pub use domain_schedule::{
    EventTriggerFilter, Schedule, ScheduleConfig, ScheduleExecutionLimits, ScheduleState,
    ScheduleTrigger,
};

// Projection stores
// Kernel contract: the production code of `querymt-agent-acp`, `-delegation`, `-mesh` and `-scheduler` names these paths.
pub use querymt_agent_services::session::{history_window, remote_sync, turns};
pub mod acp_listing;
pub mod config_projection;
pub mod load_snapshot;

// Kernel contract: the production code of `querymt-agent-acp`, `-mesh` and `querymt-agent` names these types.
pub use load_snapshot::{
    SessionLoadSnapshot, StreamCursor, cursor_from_events, load_session_snapshot,
};
// Kernel contract: the production code of `querymt-agent-acp` and `querymt-agent` names these types.
pub use projection::{
    AuditView, DefaultRedactor, FieldPredicate, FieldSensitivity, FilterExpr, PredicateOp,
    RedactedView, RedactionPolicy, Redactor, SessionGroup, SessionListFilter, SessionListItem,
    SessionListView, SummaryView, ViewStore,
};

// Phase 3: Runtime integration
// Kernel contract: the production code of `querymt-agent` names these paths.
pub use querymt_agent_services::session::runtime;
// Kernel contract: the production code of `querymt-agent` names these types.
pub use runtime::{RuntimeContext, SessionForkHelper};
