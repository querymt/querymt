//! The answer types of an ACP `session/list` page, shared by the session API
//! (`api::sessions`), the scheduler and the mesh's remote listing.

use super::lifecycle::SessionLifecycle;
use querymt_agent_core::protocol::{Meta, SessionInfo};

#[derive(Debug, Clone)]
pub struct AcpSessionListPage {
    pub sessions: Vec<SessionInfo>,
    pub next_cursor: Option<String>,
    /// Local query total, plus matches examined in the current bounded remote page.
    /// ACP responses omit this count; remote traversal uses `next_cursor` instead.
    pub total_count: u64,
}

/// Which listing a `session/list` request reads. `All` is the legacy chained listing
/// (local pages, then remote pages behind `remote:` cursors); `Local` and `Remote`
/// let a client walk both independently and in parallel.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum AcpSessionSource {
    #[default]
    All,
    Local,
    Remote,
}

#[derive(Debug, thiserror::Error)]
pub enum AcpSessionListError {
    #[error("invalid session list cursor")]
    InvalidCursor,
    #[error("mesh access denied")]
    MeshAccessDenied,
    #[error(transparent)]
    Backend(#[from] anyhow::Error),
}

/// Put the session's lifecycle under `_meta.querymt.lifecycle` of an ACP row.
pub fn insert_acp_lifecycle_meta(meta: &mut Meta, lifecycle: &SessionLifecycle) {
    let namespace = meta
        .entry("querymt")
        .or_insert_with(|| serde_json::json!({}));
    if !namespace.is_object() {
        *namespace = serde_json::json!({});
    }
    if let Some(namespace) = namespace.as_object_mut() {
        namespace.insert(
            "lifecycle".into(),
            serde_json::to_value(lifecycle).expect("serialize lifecycle metadata"),
        );
    }
}

/// A session group's cwd with its path components normalized (relative paths unchanged).
pub fn normalize_group_cwd(cwd: String) -> String {
    let path = std::path::Path::new(&cwd);
    if path.is_absolute() {
        path.components()
            .collect::<std::path::PathBuf>()
            .display()
            .to_string()
    } else {
        cwd
    }
}
