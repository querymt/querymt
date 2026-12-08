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
/// skip the cache update after it did. In dismissal, the local-session
/// exception is the bookmark transaction's own outcome, not a separate read.
///
/// A permanent delete removes the bookmark, session row and journal copy in
/// one transaction. It succeeds for a relayed-only copy (no local row): the
/// copy it asked to delete is gone; `SessionNotFound` when nothing was stored.
/// Superseding the sync state under the lock also stops every live append
/// through an older attachment (see `EventSink::emit_durable_from_source_current`).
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
        match what {
            StoredCopy::Bookmark => {
                let bookmark = store.remove_remote_session_bookmark(&session_id).await?;
                if bookmark.copy_gone() {
                    event_sink.forget_remote_sync(&lock);
                }
                Ok(bookmark)
            }
            StoredCopy::Session => {
                // Close the ordered stream first: a batch being persisted
                // finishes before the delete, and no later local write can
                // recreate the journal behind it.
                let closed = event_sink.close_stream_for_delete(&lock).await;
                // Bookmark, session row and journal copy in one transaction:
                // a failure removes nothing.
                if let Err(error) = store.delete_session_with_remote_copy(&session_id).await {
                    event_sink.reopen_after_failed_delete(&closed);
                    return Err(error);
                }
                event_sink.forget_deleted_session(&lock);
                Ok(RemoteCopyRemoval::Removed)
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
    async fn deleting_a_local_session_also_removes_its_bookmark_and_stops_relays() {
        let (storage, sink) = setup().await;
        let session = storage
            .create_session(None, None, None, None)
            .await
            .unwrap();
        let id = session.public_id.clone();
        relayed_copy(&storage, &id).await;
        // An attachment's relay holds the sync state from before the delete.
        let relay_state = sink.remote_sync(&id, "node-a");
        let store: Arc<dyn SessionStore> = storage.clone();
        remove_stored_copy(sink.clone(), store, id.clone(), StoredCopy::Session)
            .await
            .unwrap();
        assert!(storage.get_session(&id).await.unwrap().is_none());
        assert!(
            storage
                .get_remote_session_bookmark(&id)
                .await
                .unwrap()
                .is_none()
        );

        // A late relayed append cannot recreate the deleted copy.
        let late = sink
            .emit_durable_from_source_current(
                &relay_state,
                AgentEventKind::Cancelled,
                Some("peer".into()),
                2,
                Some(2),
            )
            .await;
        assert!(late.is_err());
        assert!(
            storage
                .load_session_stream(&id, None, None)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// Local writes queued around the delete never recreate the journal, and
    /// a new session with the same id writes its first event as number 1.
    #[tokio::test]
    async fn queued_local_writes_do_not_recreate_a_deleted_session() {
        let (storage, sink) = setup().await;
        let session = storage
            .create_session(None, None, None, None)
            .await
            .unwrap();
        let id = session.public_id.clone();
        let stream = sink.session_stream(&id);
        stream
            .emit_persisted(AgentEventKind::Cancelled)
            .await
            .unwrap();
        for _ in 0..20 {
            stream.emit(AgentEventKind::Cancelled);
        }
        let store: Arc<dyn SessionStore> = storage.clone();
        remove_stored_copy(sink.clone(), store, id.clone(), StoredCopy::Session)
            .await
            .unwrap();
        stream.flush().await;
        assert!(
            stream
                .emit_persisted(AgentEventKind::Cancelled)
                .await
                .is_err()
        );
        assert!(
            storage
                .load_session_stream(&id, None, None)
                .await
                .unwrap()
                .is_empty()
        );

        // A late emitter's lookup is closed until the id is live again.
        assert!(
            sink.session_stream(&id)
                .emit_persisted(AgentEventKind::Cancelled)
                .await
                .is_err()
        );
        sink.reopen_session(&id);
        let first = sink
            .session_stream(&id)
            .emit_persisted(AgentEventKind::Cancelled)
            .await
            .unwrap();
        assert_eq!(first.session_seq, 1);
    }

    /// A failed delete leaves the session writable through a fresh stream.
    #[tokio::test]
    async fn a_failed_delete_reopens_the_stream() {
        let (storage, sink) = setup().await;
        let stream = sink.session_stream("nothing");
        let store: Arc<dyn SessionStore> = storage.clone();
        let missing =
            remove_stored_copy(sink.clone(), store, "nothing".into(), StoredCopy::Session).await;
        assert!(matches!(missing, Err(SessionError::SessionNotFound(_))));
        assert!(
            stream
                .emit_persisted(AgentEventKind::Cancelled)
                .await
                .is_err()
        );
        sink.session_stream("nothing")
            .emit_persisted(AgentEventKind::Cancelled)
            .await
            .unwrap();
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
