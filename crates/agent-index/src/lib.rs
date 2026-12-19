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
pub mod error;
pub mod file_index;
pub mod function_index;
pub mod merkle;
pub mod outline_index;
pub mod search;
pub mod symbol_index;
pub mod workspace_actor;
pub mod workspace_manager_actor;
pub mod workspace_root;

// Re-export commonly used types
pub use error::IndexError;
pub use file_index::{
    FileChangeKind, FileChangeSet, FileIndex, FileIndexConfig, FileIndexEntry, FileIndexError,
    FileIndexWatcher,
};
pub use function_index::{
    FunctionIndex, FunctionIndexConfig, IndexedFunctionEntry, SimilarFunctionMatch,
};
pub use merkle::DiffPaths;
pub use symbol_index::{SymbolEntry, SymbolError, SymbolIndex, SymbolKind, parse_kind_filter};
pub use workspace_actor::{WorkspaceHandle, WorkspaceIndexActor, WorkspaceIndexStats};
pub use workspace_manager_actor::{
    GetOrCreate, WorkspaceIndexManagerActor, WorkspaceIndexManagerConfig,
    get_or_create_workspace_with_timeout,
};
pub use workspace_root::{normalize_cwd, resolve_workspace_root};
