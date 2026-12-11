//! The remote half of a session's history: the glance of a session another
//! node owns, the transfer of the part of a history that is not local yet and
//! the prompt records of a remote page. Part of the mesh, which the
//! `querymt/session/history`, `lookup` and `toolContent` handlers reach
//! through the `EndpointResolver` port.

use super::*;
use crate::handle::remote_connect::RemoteConnectCoordinatorInternalExt as _;
use crate::handle::remote_mesh::RemoteMeshExt as _;
use crate::handle::remote_sessions::RemoteSessionsInternalExt as _;
use querymt_agent_runtime::agent::handle::ext_session_history::{
    HistorySource, history_changed, internal,
};
use querymt_agent_runtime::session::history_window::{LoadWindow, read_window};
use querymt_agent_runtime::session::store::RemoteSessionBookmark;

pub(crate) trait RemoteHistoryInternalExt {
    /// The glance of `id`, which the node `owner_node_id` owns, when that node
    /// is the owner the local store records and answers within a second.
    async fn remote_reference_glance(
        &self,
        id: &str,
        owner_node_id: &str,
    ) -> Result<Option<querymt_agent_protocol_types::session::reference::SessionGlance>, Error>;
    /// Read the page before `position` of a remote session, transferring the
    /// uncovered part of its range first (the window never spans a gap).
    async fn read_remote_history_page(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
        source: &HistorySource,
        position: i64,
        epoch: u64,
        window: &LoadWindow,
    ) -> Result<
        (
            querymt_agent_runtime::session::history_window::WindowRead,
            Option<tokio::time::Instant>,
        ),
        Error,
    >;
    async fn remote_history_sync(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<(crate::event_backfill::RemoteSync, tokio::time::Instant), Error>;
    /// Make a remote session's whole history local (tool calls may sit
    /// anywhere in it).
    async fn ensure_remote_history_complete(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<(), Error>;
}

impl RemoteHistoryInternalExt for LocalAgentHandle {
    async fn remote_reference_glance(
        &self,
        id: &str,
        owner_node_id: &str,
    ) -> Result<Option<querymt_agent_protocol_types::session::reference::SessionGlance>, Error>
    {
        use crate::{
            MeshRuntimeHandle, RemoteNodeManager, node_manager::GetSessionGlance,
            scope::scoped_node_manager_for_peer,
        };
        let Some(mesh) = self.mesh() else {
            return Ok(None);
        };
        let Ok(peer) = owner_node_id.parse::<libp2p::PeerId>() else {
            return Ok(None);
        };
        let runtime = MeshRuntimeHandle::from(mesh.clone());
        let found = tokio::time::timeout(std::time::Duration::from_secs(1), async {
            for scope in runtime.active_scopes() {
                let name = scoped_node_manager_for_peer(&scope, &owner_node_id);
                if let Ok(Some(node)) = runtime
                    .lookup_actor_no_retry::<RemoteNodeManager>(name)
                    .await
                    && node.id().peer_id() == Some(&peer)
                {
                    return self
                        .ask_node_manager::<_, Error>(
                            &node,
                            &GetSessionGlance {
                                session_id: id.to_owned(),
                            },
                        )
                        .await
                        .ok()
                        .flatten();
                }
            }
            None
        })
        .await
        .ok()
        .flatten();
        if found.is_none() {
            return Ok(None);
        }
        let store = self.config.provider.history_store();
        let ownership = store
            .resolve_session_locations(&[id.to_owned()])
            .await
            .map_err(|error| internal(id, error))?;
        use querymt_agent_core::session::location::SessionLocation;
        Ok(matches!(ownership.get(id), Some(SessionLocation::Remote { bookmark }) if bookmark.node_id == owner_node_id).then_some(found).flatten())
    }

    async fn read_remote_history_page(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
        source: &HistorySource,
        position: i64,
        epoch: u64,
        window: &LoadWindow,
    ) -> Result<
        (
            querymt_agent_runtime::session::history_window::WindowRead,
            Option<tokio::time::Instant>,
        ),
        Error,
    > {
        use crate::event_backfill::WINDOW_CHUNK_EVENTS;
        let (sync, deadline) = self.remote_history_sync(session_id, bookmark).await?;
        let state = sync.state().clone();
        let mut span = WINDOW_CHUNK_EVENTS as i64;
        loop {
            let read = read_window(
                source.journal.as_ref(),
                session_id,
                source.node(),
                Some(position),
                epoch,
                window,
            )
            .await
            .map_err(|error| internal(session_id, error))?;
            let end = position - 1;
            let needed_start = if read.history.complete {
                1
            } else {
                read.events.first().map_or(position, |event| event.seq)
            };
            if end < 1 || needed_start > end || state.is_covered(needed_start, end) {
                if state.history_denied() {
                    return Err(querymt_agent_runtime::error::AgentError::MeshAccessDenied.into());
                }
                return Ok((read, Some(deadline)));
            }
            let start = (position - span).max(1);
            let fetched = tokio::time::timeout_at(deadline, sync.ensure_covered(start, end)).await;
            match fetched {
                Ok(Ok(())) => {}
                Ok(Err(querymt_agent_runtime::error::AgentError::MeshAccessDenied)) => {
                    state.note_history_denial();
                    return Err(querymt_agent_runtime::error::AgentError::MeshAccessDenied.into());
                }
                Ok(Err(error)) => {
                    if self.history_epoch_of(session_id, source).await? != epoch {
                        return Err(history_changed(session_id));
                    }
                    return Err(transfer_failed(session_id, error.to_string()));
                }
                Err(_) => {
                    return Err(transfer_failed(
                        session_id,
                        "history transfer timed out".into(),
                    ));
                }
            }
            // Re-read: the window may now start earlier than first estimated.
            span += WINDOW_CHUNK_EVENTS as i64;
        }
    }

    async fn remote_history_sync(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<(crate::event_backfill::RemoteSync, tokio::time::Instant), Error> {
        use super::remote_connect::RemoteConnectReason;
        let connected = self
            .ensure_remote_session_connected(
                session_id,
                Some(&bookmark.node_id),
                RemoteConnectReason::Open,
            )
            .await
            .map_err(|error| error.to_acp_error())?;
        let state = self
            .config
            .event_sink
            .remote_sync(session_id, &bookmark.node_id);
        // The sync below uses this same state: the authorization recorded in
        // it is the one the transfer checks.
        let sync_state = state.clone();
        // The authorization is the first call through a reused attachment;
        // a dead one is replaced once (within the same budget).
        let authorize = async move {
            use querymt_agent_runtime::agent::handle::session_operation::{
                ReplayRule, SessionOperation, SessionOperationError,
            };
            self.with_remote_attachment(
                session_id,
                SessionOperation::Read,
                ReplayRule::Always,
                false,
                Some(connected),
                |resolved| {
                    let state = state.clone();
                    async move { Self::authorize_remote_history(&state, &resolved.session_ref).await }
                },
            )
            .await
            .map(|((), resolved)| resolved)
            .map_err(SessionOperationError::into_acp_error)
        };
        let (connected, deadline) = authorize_before_history_transfer(
            session_id,
            super::remote_session_load::remote_transfer_budget(),
            authorize,
        )
        .await?;
        let sync = crate::event_backfill::RemoteSync::with_state(
            self.config.event_sink.clone(),
            sync_state,
            connected.session_ref,
            &bookmark.peer_label,
        );
        Ok((sync, deadline))
    }

    async fn ensure_remote_history_complete(
        &self,
        session_id: &str,
        bookmark: &RemoteSessionBookmark,
    ) -> Result<(), Error> {
        let (sync, deadline) = self.remote_history_sync(session_id, bookmark).await?;
        let state = sync.state().clone();
        state
            .hydrate()
            .await
            .map_err(|error| internal(session_id, error))?;
        let work = async {
            if state.tip() == 0 && !state.has_data() {
                sync.open(false).await?;
            }
            let tip = state.tip();
            if tip > 0 {
                sync.ensure_covered(1, tip).await?;
            }
            Ok::<(), querymt_agent_runtime::error::AgentError>(())
        };
        match tokio::time::timeout_at(deadline, work).await {
            Ok(Ok(())) if !state.history_denied() => Ok(()),
            Ok(Ok(())) => Err(querymt_agent_runtime::error::AgentError::MeshAccessDenied.into()),
            Ok(Err(querymt_agent_runtime::error::AgentError::MeshAccessDenied)) => {
                state.note_history_denial();
                Err(querymt_agent_runtime::error::AgentError::MeshAccessDenied.into())
            }
            Ok(Err(error)) => Err(transfer_failed(session_id, error.to_string())),
            Err(_) => Err(transfer_failed(
                session_id,
                "history transfer timed out".into(),
            )),
        }
    }
}

/// Run `authorization` within the history transfer budget; returns its value
/// and the deadline the transfer itself must keep.
async fn authorize_before_history_transfer<T>(
    session_id: &str,
    budget: std::time::Duration,
    authorization: impl Future<Output = Result<T, Error>>,
) -> Result<(T, tokio::time::Instant), Error> {
    let deadline = tokio::time::Instant::now() + budget;
    let value = tokio::time::timeout_at(deadline, authorization)
        .await
        .map_err(|_| transfer_failed(session_id, "history authorization timed out".into()))??;
    Ok((value, deadline))
}

#[cfg(test)]
#[tokio::test(start_paused = true)]
async fn history_transfer_deadline_includes_authorization_time() {
    use std::time::Duration;
    use tokio::time::{Instant, sleep, timeout_at};

    let start = Instant::now();
    let ((), deadline) =
        authorize_before_history_transfer("session", Duration::from_secs(10), async {
            sleep(Duration::from_secs(6)).await;
            Ok(())
        })
        .await
        .unwrap();
    assert!(
        timeout_at(deadline, sleep(Duration::from_secs(5)))
            .await
            .is_err()
    );
    assert_eq!(Instant::now(), start + Duration::from_secs(10));
}

fn transfer_failed(session_id: &str, message: String) -> Error {
    Error::from(
        querymt_agent_runtime::error::AgentError::RemoteTransferFailed {
            session_id: session_id.to_string(),
            message,
        },
    )
}
