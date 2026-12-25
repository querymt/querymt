use crate::session::error::{SessionError, SessionResult};
use crate::session::lifecycle::{SessionLifecycle, SessionLifecyclePatch};
use crate::session::store::SessionStore;

pub async fn read_stored_session_lifecycle(
    store: &dyn SessionStore,
    session_id: &str,
) -> SessionResult<SessionLifecycle> {
    validate_session_id(session_id)?;
    ensure_lifecycle_support(store)?;
    store.get_session_lifecycle(session_id).await
}

pub async fn patch_stored_session_lifecycle(
    store: &dyn SessionStore,
    session_id: &str,
    patch: &SessionLifecyclePatch,
) -> SessionResult<SessionLifecycle> {
    validate_session_id(session_id)?;
    patch.validate()?;
    ensure_lifecycle_support(store)?;
    store.patch_session_lifecycle(session_id, patch).await
}

fn validate_session_id(session_id: &str) -> SessionResult<()> {
    if session_id.is_empty() {
        return Err(SessionError::InvalidOperation(
            "session id must not be empty".into(),
        ));
    }
    Ok(())
}

fn ensure_lifecycle_support(store: &dyn SessionStore) -> SessionResult<()> {
    if !store.supports_session_lifecycle() {
        return Err(SessionError::InvalidOperation(
            "Session lifecycle is unsupported by this store".into(),
        ));
    }
    Ok(())
}

impl super::AgentRuntime {
    pub(crate) fn supports_session_lifecycle_contract(&self) -> bool {
        let session_store = self.config.provider.history_store();
        let Some(view_store) = self.config.storage.view_store() else {
            return false;
        };
        session_store.supports_session_lifecycle()
            && view_store.supports_session_lifecycle()
            && view_store.supports_session_lifecycle_filtering()
    }

    #[doc(hidden)]
    pub async fn get_session_lifecycle_unloaded(
        &self,
        session_id: &str,
    ) -> SessionResult<SessionLifecycle> {
        let store = self.config.provider.history_store();
        validate_session_id(session_id)?;
        match crate::session::location::resolve_session_location(store.as_ref(), session_id).await?
        {
            crate::session::location::SessionLocation::Conflict { .. } => {
                Err(SessionError::InvalidOperation(format!(
                    "Session location conflict: {session_id} exists locally and as a remote bookmark"
                )))
            }
            crate::session::location::SessionLocation::Local
            | crate::session::location::SessionLocation::NotFound => {
                read_stored_session_lifecycle(store.as_ref(), session_id).await
            }
            crate::session::location::SessionLocation::Remote { bookmark } => {
                let Some(endpoints) = self.ports().endpoint_resolver() else {
                    return Err(no_remote_lifecycle());
                };
                endpoints
                    .remote_lifecycle(self, &bookmark.node_id, session_id)
                    .await
            }
        }
    }

    /// Unload an idle actor that owns a ready managed workspace, so it stops
    /// holding the checkout's shared activity lease and a later worktree
    /// archive from another session can succeed.
    ///
    /// Best effort and never blocking: a busy actor stays loaded, and the
    /// workspace itself is not archived (that is an explicit worktree action).
    async fn release_managed_owner_lease(&self, session_id: &str) {
        let Some(registry) = self.config.storage.workspace_repository() else {
            return;
        };
        let owns_ready = matches!(
            registry.get_workspace_by_session(session_id).await,
            Ok(Some(record)) if record.lifecycle == crate::worktree::WorkspaceLifecycle::Ready
        );
        if !owns_ready {
            return;
        }
        if let Err(err) = self.unload_session_if_idle(session_id).await {
            tracing::warn!(session_id, error = %err, "failed to unload session owning a managed workspace");
        }
    }

    #[doc(hidden)]
    pub async fn patch_session_lifecycle_unloaded(
        &self,
        session_id: &str,
        patch: &SessionLifecyclePatch,
    ) -> SessionResult<SessionLifecycle> {
        let store = self.config.provider.history_store();
        validate_session_id(session_id)?;
        match crate::session::location::resolve_session_location(store.as_ref(), session_id).await?
        {
            crate::session::location::SessionLocation::Conflict { .. } => {
                Err(SessionError::InvalidOperation(format!(
                    "Session location conflict: {session_id} exists locally and as a remote bookmark"
                )))
            }
            crate::session::location::SessionLocation::Local
            | crate::session::location::SessionLocation::NotFound => {
                let lifecycle =
                    patch_stored_session_lifecycle(store.as_ref(), session_id, patch).await?;
                if patch.archived == Some(true)
                    || (patch.resolved == Some(true) && lifecycle.resolved)
                {
                    self.release_managed_owner_lease(session_id).await;
                }
                Ok(lifecycle)
            }
            crate::session::location::SessionLocation::Remote { bookmark } => {
                let Some(endpoints) = self.ports().endpoint_resolver() else {
                    return Err(no_remote_lifecycle());
                };
                endpoints
                    .patch_remote_lifecycle(self, &bookmark.node_id, session_id, patch.clone())
                    .await
            }
        }
    }
}

/// The answer where no mesh provides the owner's side of a lifecycle.
fn no_remote_lifecycle() -> SessionError {
    SessionError::InvalidOperation("Remote session lifecycle requires the remote feature".into())
}
