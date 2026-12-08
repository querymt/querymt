//! Removing this node's stored copy of a session: permanent delete and
//! remote-session dismissal share one locked sequence.

use crate::session::error::{SessionError, SessionResult};
use crate::session::store::{RemoteCopyRemoval, SessionStore};
use querymt_agent_services::event_sink::EventSink;
use std::sync::Arc;

/// What [`remove_stored_copy`] removes besides the remote bookmark.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum StoredCopy {
    /// Only the bookmark, and with it the relayed copy unless a local
    /// session has the id (dismissal).
    Bookmark,
    /// The bookmark and the local session (permanent delete).
    Session,
}

/// Removes the remote bookmark of `session_id` (and, for
/// [`StoredCopy::Session`], the session), then drops the cached state of
/// whatever copy is gone, all under the session's remote-sync lock.
///
/// Runs as one spawned task: the lock stays held through the storage outcome
/// and the cache update even when the caller stops waiting, so a cancelled
/// request cannot release the lock while a transaction still commits, nor
/// skip the cache update after it did. The local-session exception is the
/// bookmark transaction's own outcome, not a separate read.
///
/// A delete of a session with no local row that removed a stored relayed
/// copy succeeds: the copy it asked to delete is gone.
pub(crate) async fn remove_stored_copy(
    event_sink: Arc<EventSink>,
    store: Arc<dyn SessionStore>,
    session_id: String,
    what: StoredCopy,
) -> SessionResult<RemoteCopyRemoval> {
    tokio::spawn(async move {
        // Held across the deletion: a running remote sync of this session
        // finishes its chunk first and writes nothing afterwards, and a new
        // sync state hydrates only once the copy is gone.
        let lock = event_sink.lock_remote_sync(&session_id).await;
        // The bookmark first: if that fails, nothing is removed.
        let bookmark = store.remove_remote_session_bookmark(&session_id).await?;
        if what == StoredCopy::Bookmark {
            if bookmark.copy_gone() {
                event_sink.forget_remote_sync(&lock);
            }
            return Ok(bookmark);
        }
        match store.delete_session(&session_id).await {
            Ok(()) => {
                event_sink.forget_deleted_session(&lock);
                Ok(RemoteCopyRemoval::Removed)
            }
            Err(SessionError::SessionNotFound(_)) if bookmark == RemoteCopyRemoval::Removed => {
                event_sink.forget_deleted_session(&lock);
                Ok(RemoteCopyRemoval::Removed)
            }
            Err(err) => {
                if bookmark.copy_gone() {
                    event_sink.forget_remote_sync(&lock);
                }
                Err(err)
            }
        }
    })
    .await
    .map_err(|err| SessionError::Other(format!("stored copy removal task failed: {err}")))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::SqliteStorage;
    use crate::session::backend::StorageBackend;
    use crate::session::projection::{EventJournal as _, NewDurableEvent};
    use crate::session::store::RemoteSessionBookmark;
    use querymt_agent_core::events::{AgentEventKind, EventOrigin};
    use querymt_agent_services::event_fanout::EventFanout;

    async fn setup() -> (Arc<SqliteStorage>, Arc<EventSink>) {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let sink = Arc::new(EventSink::new(
            storage.event_journal(),
            Arc::new(EventFanout::new()),
        ));
        (storage, sink)
    }

    /// A relayed copy: a bookmark and one journaled event, no local row.
    async fn relayed_copy(storage: &SqliteStorage, session: &str) {
        storage
            .save_remote_session_bookmark(&RemoteSessionBookmark {
                session_id: session.into(),
                node_id: "node-a".into(),
                peer_label: "peer".into(),
                cwd: None,
                created_at: 1,
                title: None,
                fork_origin: None,
            })
            .await
            .unwrap();
        let event = NewDurableEvent {
            session_id: session.into(),
            origin: EventOrigin::Remote,
            source_node: Some("peer".into()),
            source_node_id: Some("node-a".into()),
            source_seq: Some(1),
            session_seq: Some(1),
            kind: AgentEventKind::Cancelled,
        };
        storage.append_durable_from_source(&event).await.unwrap();
    }

    #[tokio::test]
    async fn deleting_a_relayed_copy_succeeds_and_an_unknown_id_does_not() {
        let (storage, sink) = setup().await;
        relayed_copy(&storage, "rem").await;
        let store: Arc<dyn SessionStore> = storage.clone();

        let removed = remove_stored_copy(
            sink.clone(),
            store.clone(),
            "rem".into(),
            StoredCopy::Session,
        )
        .await
        .unwrap();
        assert_eq!(removed, RemoteCopyRemoval::Removed);
        assert!(
            storage
                .load_session_stream("rem", None, None)
                .await
                .unwrap()
                .is_empty()
        );

        let missing = remove_stored_copy(sink, store, "nothing".into(), StoredCopy::Session).await;
        assert!(matches!(missing, Err(SessionError::SessionNotFound(_))));
    }

    #[tokio::test]
    async fn dismissal_reports_a_kept_local_session() {
        let (storage, sink) = setup().await;
        let session = storage
            .create_session(None, None, None, None)
            .await
            .unwrap();
        relayed_copy(&storage, &session.public_id).await;
        let store: Arc<dyn SessionStore> = storage.clone();
        let outcome =
            remove_stored_copy(sink, store, session.public_id.clone(), StoredCopy::Bookmark)
                .await
                .unwrap();
        assert_eq!(outcome, RemoteCopyRemoval::LocalSessionKept);
        assert!(
            storage
                .get_session(&session.public_id)
                .await
                .unwrap()
                .is_some()
        );
    }
}
