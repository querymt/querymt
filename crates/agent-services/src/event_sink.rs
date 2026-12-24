//! Single producer-facing API for all event emission.
//!
//! `EventSink` is the only API domain code should use to emit events.
//! It classifies events as durable or ephemeral, routes them to the
//! appropriate backend, and publishes to the fanout for live delivery.
//!
//! Rules:
//! - `emit_durable` persists to the journal (awaited), then publishes to fanout.
//! - `emit_ephemeral` publishes to fanout only — never persisted.
//! - Domain code MUST NOT call EventJournal directly.

use crate::event_fanout::EventFanout;
use crate::session::error::SessionResult;
use crate::session::projection::{EventJournal, NewDurableEvent};
use crate::session_event_stream::SessionEventStream;
use parking_lot::Mutex;
use querymt_agent_core::events::{
    AgentEventKind, Durability, DurableEvent, EphemeralEvent, EventEnvelope, EventOrigin,
    classify_durability,
};
use std::collections::HashMap;
use std::sync::Arc;

/// Single ingress API for all event producers.
///
/// Owns the journal (storage boundary) and fanout (transport boundary), and
/// one [`SessionEventStream`] per session, which numbers and orders every
/// locally produced event of that session.
pub struct EventSink {
    journal: Arc<dyn EventJournal>,
    fanout: Arc<EventFanout>,
    streams: Mutex<StreamRegistry>,
    /// Sync state (coverage, reservations, barrier) of remote sessions. Owned
    /// here so it outlives any attachment or backfill task.
    remote_syncs: crate::session::remote_sync::RemoteSyncRegistry,
    /// One shared accounting projection per live session, so every component
    /// that records or reads spend (execution, compaction, delegation
    /// summaries) sees the same totals. Released with the session's stream.
    accounting: Mutex<
        std::collections::HashMap<
            String,
            Arc<tokio::sync::OnceCell<Arc<crate::accounting::SessionAccounting>>>,
        >,
    >,
}

#[derive(Default)]
struct StreamRegistry {
    live: HashMap<String, Arc<SessionEventStream>>,
    /// Last sequence number assigned by a retired stream. Ephemeral events
    /// consume numbers that the journal never sees, so a replacement stream
    /// must continue after this tip, not just after the journal's maximum.
    retired_tips: HashMap<String, i64>,
    /// Permanently deleted sessions. Their ordered stream is a closed stub,
    /// so a task that outlived the delete (a delegation, a run that was
    /// aborted late) cannot recreate the journal by emitting through a fresh
    /// stream. Cleared by [`EventSink::reopen_session`] when a session with
    /// the same id becomes live again.
    deleted: std::collections::HashSet<String>,
}

/// A remote-sourced durable event: source identity for idempotent
/// persistence, the host's `session_seq` kept as-is (`0` means unnumbered).
fn remote_source_event(
    session_id: &str,
    kind: AgentEventKind,
    source_node: Option<String>,
    source_node_id: String,
    source_seq: i64,
    session_seq: Option<i64>,
) -> NewDurableEvent {
    NewDurableEvent {
        session_id: session_id.to_string(),
        origin: EventOrigin::Remote,
        source_node,
        source_node_id: Some(source_node_id),
        source_seq: Some(source_seq),
        session_seq: session_seq.filter(|seq| *seq > 0),
        kind,
    }
}

impl EventSink {
    /// Create a new EventSink.
    pub fn new(journal: Arc<dyn EventJournal>, fanout: Arc<EventFanout>) -> Self {
        Self {
            journal,
            fanout,
            streams: Mutex::new(StreamRegistry::default()),
            remote_syncs: Default::default(),
            accounting: Mutex::new(std::collections::HashMap::new()),
        }
    }

    /// Sync state of one remote session / owner node pair.
    pub fn remote_sync(
        &self,
        session_id: &str,
        node_id: &str,
    ) -> Arc<crate::session::remote_sync::RemoteSyncState> {
        self.remote_syncs.state(session_id, node_id, &self.journal)
    }

    /// Lock the remote sync of `session_id` before deleting its local copy:
    /// waits for in-flight chunk applications and holds off hydration until
    /// the lock drops.
    pub async fn lock_remote_sync(
        &self,
        session_id: &str,
    ) -> crate::session::remote_sync::RemoteSyncLock {
        self.remote_syncs.lock_session(session_id).await
    }

    /// Discard the cached sync state of a remote session whose local copy
    /// was deleted (under `lock`), so a later attachment requests and
    /// backfills its history instead of trusting coverage that no longer
    /// exists. Tasks still holding the old state write nothing more.
    pub fn forget_remote_sync(&self, lock: &crate::session::remote_sync::RemoteSyncLock) {
        self.remote_syncs.forget_locked(lock);
    }

    /// Close `session_id`'s ordered stream before its stored copy is deleted
    /// (under `lock`): waits for a batch being persisted, and every later
    /// local write fails instead of recreating the journal. The closed stream
    /// stays registered, so emitters keep getting it (and failing) until
    /// [`Self::forget_deleted_session`] or [`Self::reopen_after_failed_delete`].
    /// A session without a live stream gets a closed stub (no writer task).
    pub async fn close_stream_for_delete(
        &self,
        lock: &crate::session::remote_sync::RemoteSyncLock,
    ) -> Arc<SessionEventStream> {
        let session_id = lock.session_id();
        let stream = {
            let mut registry = self.streams.lock();
            match registry.live.get(session_id) {
                Some(stream) => stream.clone(),
                None => {
                    let stub = SessionEventStream::closed(
                        session_id,
                        self.journal.clone(),
                        self.fanout.clone(),
                    );
                    registry.live.insert(session_id.to_string(), stub.clone());
                    stub
                }
            }
        };
        stream.close_gated().await;
        stream
    }

    /// The deletion that [`Self::close_stream_for_delete`] prepared failed:
    /// unregister the closed stream so the next emit opens a fresh one that
    /// continues after every number the closed stream published.
    pub fn reopen_after_failed_delete(&self, closed: &Arc<SessionEventStream>) {
        let session_id = closed.session_id();
        let mut registry = self.streams.lock();
        if registry
            .live
            .get(session_id)
            .is_some_and(|current| Arc::ptr_eq(current, closed))
        {
            registry.live.remove(session_id);
            let tip = closed.retired_tip();
            let entry = registry
                .retired_tips
                .entry(session_id.to_string())
                .or_insert(0);
            *entry = (*entry).max(tip);
        }
        log::warn!(
            "delete of session {session_id} failed; local events emitted while it ran were discarded"
        );
    }

    /// Everything [`Self::forget_remote_sync`] drops, plus the session's
    /// ordered stream, for a session whose stored copy was permanently
    /// deleted (under `lock`). Not for unloading:
    /// [`Self::retire_session_stream`] keeps the tip of a session that still
    /// exists.
    ///
    /// The old stream is closed and unregistered even when other handles
    /// still hold it: their later writes fail instead of recreating the
    /// deleted session, and a concurrent [`Self::retire_session_stream`] of
    /// it finds no registered stream to retire, so it neither records a tip
    /// nor touches a later stream of the same id. The id is remembered as
    /// deleted: until [`Self::reopen_session`], every new lookup gets a
    /// closed stub too. A reopened session numbers its events from 1 again.
    pub fn forget_deleted_session(&self, lock: &crate::session::remote_sync::RemoteSyncLock) {
        self.forget_remote_sync(lock);
        let session_id = lock.session_id();
        let mut registry = self.streams.lock();
        registry.retired_tips.remove(session_id);
        if let Some(stream) = registry.live.remove(session_id) {
            stream.close();
        }
        registry.deleted.insert(session_id.to_string());
        self.accounting.lock().remove(session_id);
    }

    /// A session with the id of a permanently deleted one is live again (a
    /// local actor starts for it, or a remote attachment is installed): its
    /// events go through a fresh stream again. No-op for other ids.
    pub fn reopen_session(&self, session_id: &str) {
        self.streams.lock().deleted.remove(session_id);
    }

    /// The session's shared accounting projection, hydrated from the journal
    /// on first use. Concurrent callers share one hydration.
    pub async fn session_accounting(
        &self,
        session_id: &str,
    ) -> Result<Arc<crate::accounting::SessionAccounting>, crate::accounting::AccountingError> {
        let cell = self
            .accounting
            .lock()
            .entry(session_id.to_string())
            .or_default()
            .clone();
        cell.get_or_try_init(|| {
            crate::accounting::SessionAccounting::hydrate(session_id, self.journal.clone())
        })
        .await
        .cloned()
    }

    #[doc(hidden)]
    pub fn live_delegation_activity(
        &self,
        session_id: &str,
    ) -> Vec<crate::control::delegation_notifications::DelegationUpdateNotification> {
        self.fanout.live_delegation_activity(session_id)
    }

    #[doc(hidden)]
    pub fn running_delegation_for_child(
        &self,
        child_session_id: &str,
    ) -> Option<crate::control::delegation_notifications::DelegationUpdateNotification> {
        self.fanout.running_delegation_for_child(child_session_id)
    }

    /// The ordered emit handle of a session, created on first use.
    ///
    /// All emitters of one session (actor, execution task, delegation,
    /// scheduler) share this handle, so they share one `session_seq` counter.
    /// Must be called inside a Tokio runtime.
    pub fn session_stream(&self, session_id: &str) -> Arc<SessionEventStream> {
        // No I/O here: the stream's writer task resolves the durable base off
        // the caller's thread. `retired_tip` covers numbers consumed by
        // ephemeral events of a previous stream.
        let mut registry = self.streams.lock();
        if let Some(stream) = registry.live.get(session_id)
            && !stream.is_failed()
        {
            return stream.clone();
        }
        if registry.deleted.contains(session_id) {
            // Deleted: a closed stub, never registered, that writes and
            // publishes nothing.
            return SessionEventStream::closed(
                session_id,
                self.journal.clone(),
                self.fanout.clone(),
            );
        }
        // A stream that could not read the journal's highest number is
        // replaced; the replacement continues after the failed stream's floor.
        let failed_floor = registry.live.remove(session_id).map(|s| s.floor());
        let retired_tip = registry
            .retired_tips
            .remove(session_id)
            .unwrap_or(0)
            .max(failed_floor.unwrap_or(0));
        let stream = SessionEventStream::open(
            session_id,
            self.journal.clone(),
            self.fanout.clone(),
            retired_tip,
        );
        registry.live.insert(session_id.to_string(), stream.clone());
        stream
    }

    /// Release a session's ordered stream (and its writer task) when the
    /// session actor stops.
    ///
    /// Waits until everything already emitted is persisted and published, then
    /// removes the stream only if it is idle and nobody else holds it. A later
    /// emit creates a fresh stream that continues after the highest number the
    /// retired stream assigned (and the journal's highest number), so numbers
    /// consumed by ephemeral events are never reused. Returns whether the
    /// stream was released.
    pub async fn retire_session_stream(&self, session_id: &str) -> bool {
        let Some(stream) = self.streams.lock().live.get(session_id).cloned() else {
            // No ordered stream, but the accounting projection must not outlive
            // the session's retirement.
            self.accounting.lock().remove(session_id);
            return false;
        };
        stream.flush().await;

        let mut registry = self.streams.lock();
        // The map's entry plus our local clone are the two expected owners.
        let released = registry
            .live
            .get(session_id)
            .is_some_and(|current| Arc::ptr_eq(current, &stream))
            // A stream closed for a deletion stays registered until the
            // deletion settles, so no fresh stream can write meanwhile.
            && !stream.is_closed()
            && stream.is_idle()
            && Arc::strong_count(&stream) == 2;
        if released {
            self.accounting.lock().remove(session_id);
            registry.live.remove(session_id);
            registry
                .retired_tips
                .insert(session_id.to_string(), stream.retired_tip());
        }
        released
    }

    /// Number of live per-session streams (diagnostics and tests).
    pub fn session_stream_count(&self) -> usize {
        self.streams.lock().live.len()
    }

    /// Emit a durable event. Persists to journal (awaited), then publishes to fanout.
    ///
    /// Returns the persisted `DurableEvent` with DB-assigned `event_id` and `stream_seq`.
    pub async fn emit_durable(
        &self,
        session_id: &str,
        kind: AgentEventKind,
    ) -> SessionResult<DurableEvent> {
        self.emit_durable_with_origin(session_id, kind, EventOrigin::Local, None)
            .await
    }

    /// End a delegation of `session_id` with its terminal event: the status of
    /// its record and the event are written in one transaction, so neither
    /// exists without the other, and then the event is published. Returns
    /// whether this call ended it; `false` when the record is in none of the
    /// `from` statuses (something else ended the delegation).
    pub async fn end_delegation(
        &self,
        session_id: &str,
        kind: AgentEventKind,
        from: &[crate::session::domain::DelegationStatus],
    ) -> SessionResult<bool> {
        self.session_stream(session_id)
            .end_delegation(kind, from)
            .await
            .map(|event| event.is_some())
    }

    /// Emit a durable event with explicit origin metadata.
    ///
    /// Locally produced events go through the session's ordered stream.
    /// Events of another origin carry no local production order: they are
    /// stored unsequenced (`session_seq` unset) and published after the write.
    pub async fn emit_durable_with_origin(
        &self,
        session_id: &str,
        kind: AgentEventKind,
        origin: EventOrigin,
        source_node: Option<String>,
    ) -> SessionResult<DurableEvent> {
        if origin == EventOrigin::Local {
            return self
                .session_stream(session_id)
                .emit_persisted_with(kind, origin, source_node)
                .await;
        }

        let new_event = NewDurableEvent {
            session_id: session_id.to_string(),
            origin,
            source_node,
            source_node_id: None,
            source_seq: None,
            session_seq: None,
            kind,
        };
        let persisted = self.journal.append_durable(&new_event).await?;
        self.fanout
            .publish(EventEnvelope::Durable(persisted.clone()));
        Ok(persisted)
    }

    /// Emit a durable event that carries remote source identity (plan §15/§16).
    ///
    /// Persists through the idempotent source-identity path: when an event with
    /// the same `(session_id, source_node_id, source_seq)` is already journaled,
    /// this is a full no-op — `Ok(None)` is returned and the fanout is NOT
    /// republished, so duplicate replay after reconnect never doubles local
    /// delivery.
    ///
    /// `session_seq` is the host's per-session sequence; it is stored as-is so
    /// one cursor describes the session on every node. `None` (or `0`) for
    /// events from nodes that do not number them.
    pub async fn emit_durable_from_source(
        &self,
        session_id: &str,
        kind: AgentEventKind,
        source_node: Option<String>,
        source_node_id: String,
        source_seq: i64,
        session_seq: Option<i64>,
    ) -> SessionResult<Option<DurableEvent>> {
        let persisted = self
            .persist_durable_from_source(
                session_id,
                kind,
                source_node,
                source_node_id,
                source_seq,
                session_seq,
            )
            .await?;
        if let Some(persisted) = &persisted {
            // Publish to fanout for live subscribers
            self.fanout
                .publish(EventEnvelope::Durable(persisted.clone()));
        }
        Ok(persisted)
    }

    /// [`Self::emit_durable_from_source`] for a live relay or gap repair of
    /// `state`'s session and owner node. The append runs under the session's
    /// remote-sync lock and fails once `state` was superseded, so after a
    /// removal of the stored copy commits, no append through an older
    /// attachment can recreate it.
    pub async fn emit_durable_from_source_current(
        &self,
        state: &Arc<crate::session::remote_sync::RemoteSyncState>,
        kind: AgentEventKind,
        source_node: Option<String>,
        source_seq: i64,
        session_seq: Option<i64>,
    ) -> SessionResult<Option<DurableEvent>> {
        let journal = self.journal.clone();
        let new_event = remote_source_event(
            state.session_id(),
            kind,
            source_node,
            state.node_id().to_string(),
            source_seq,
            session_seq,
        );
        // Owned future: `append_current` runs it in its own task, so a
        // caller that stops waiting cannot release the apply lock while the
        // write is still running.
        let persisted = state
            .append_current(async move { journal.append_durable_from_source(&new_event).await })
            .await?;
        if let Some(persisted) = &persisted {
            self.fanout
                .publish(EventEnvelope::Durable(persisted.clone()));
        }
        Ok(persisted)
    }

    /// Persist a remote-sourced durable event without publishing it.
    ///
    /// Same idempotent `(session_id, source_node_id, source_seq)` dedup as
    /// [`Self::emit_durable_from_source`], but never reaches the fanout.
    /// Used for history transfers, which must not appear to connected clients
    /// as live updates.
    pub async fn persist_durable_from_source(
        &self,
        session_id: &str,
        kind: AgentEventKind,
        source_node: Option<String>,
        source_node_id: String,
        source_seq: i64,
        session_seq: Option<i64>,
    ) -> SessionResult<Option<DurableEvent>> {
        let new_event = remote_source_event(
            session_id,
            kind,
            source_node,
            source_node_id,
            source_seq,
            session_seq,
        );
        self.journal.append_durable_from_source(&new_event).await
    }

    /// Emit a locally produced ephemeral event through the session's ordered
    /// stream. Never persisted.
    pub fn emit_ephemeral(&self, session_id: &str, kind: AgentEventKind) {
        self.session_stream(session_id).emit_ephemeral(kind);
    }

    /// Emit an unsequenced ephemeral event with explicit origin (connection
    /// annotations such as remote-stream status). Published to fanout only.
    pub fn emit_ephemeral_with_origin(
        &self,
        session_id: &str,
        kind: AgentEventKind,
        origin: EventOrigin,
        source_node: Option<String>,
    ) {
        self.publish_ephemeral(session_id, kind, origin, source_node, 0);
    }

    /// Republish an ephemeral event relayed from a remote host, keeping the
    /// host's `session_seq`.
    pub fn emit_ephemeral_relayed(
        &self,
        session_id: &str,
        kind: AgentEventKind,
        source_node: Option<String>,
        session_seq: i64,
    ) {
        self.publish_ephemeral(
            session_id,
            kind,
            EventOrigin::Remote,
            source_node,
            session_seq.max(0),
        );
    }

    fn publish_ephemeral(
        &self,
        session_id: &str,
        kind: AgentEventKind,
        origin: EventOrigin,
        source_node: Option<String>,
        session_seq: i64,
    ) {
        let ephemeral = EphemeralEvent {
            session_id: session_id.to_string(),
            session_seq,
            timestamp: time::OffsetDateTime::now_utc().unix_timestamp(),
            origin,
            source_node,
            kind,
        };

        self.fanout.publish(EventEnvelope::Ephemeral(ephemeral));
    }

    /// Auto-classify and emit: inspects the kind and routes to durable or ephemeral.
    ///
    /// This is the recommended single entry point for most producers.
    pub async fn emit(
        &self,
        session_id: &str,
        kind: AgentEventKind,
    ) -> SessionResult<Option<DurableEvent>> {
        match classify_durability(&kind) {
            Durability::Durable => {
                let persisted = self.emit_durable(session_id, kind).await?;
                Ok(Some(persisted))
            }
            Durability::Ephemeral => {
                self.emit_ephemeral(session_id, kind);
                Ok(None)
            }
        }
    }

    /// Access the underlying fanout for subscribing.
    pub fn fanout(&self) -> &Arc<EventFanout> {
        &self.fanout
    }

    /// Access the underlying journal.
    pub fn journal(&self) -> &Arc<dyn EventJournal> {
        &self.journal
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::backend::StorageBackend;
    use querymt_agent_sqlite::session::sqlite_storage::SqliteStorage;

    async fn make_sink() -> EventSink {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let journal = storage.event_journal();
        let fanout = Arc::new(EventFanout::new());
        EventSink::new(journal, fanout)
    }

    // ── session stream release ─────────────────────────────────────────

    #[tokio::test]
    async fn retiring_a_stream_drains_it_and_a_new_one_never_reuses_numbers() {
        let sink = make_sink().await;
        for _ in 0..3 {
            // Queued, not awaited: retire must wait for the writer.
            sink.session_stream("s1").emit(AgentEventKind::Cancelled);
        }
        assert_eq!(sink.session_stream_count(), 1);

        assert!(sink.retire_session_stream("s1").await);
        assert_eq!(sink.session_stream_count(), 0, "no stream left behind");
        assert!(!sink.retire_session_stream("s1").await, "already released");

        let next = sink
            .emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        assert_eq!(next.session_seq, 4, "numbering continues after the drain");
        let stored = sink
            .journal()
            .load_session_stream("s1", None, None)
            .await
            .unwrap();
        let seqs: Vec<i64> = stored.iter().map(|e| e.session_seq).collect();
        assert_eq!(seqs, vec![1, 2, 3, 4]);
    }

    #[tokio::test]
    async fn retired_stream_tip_covers_ephemeral_numbers() {
        let sink = make_sink().await;
        sink.emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        sink.emit_ephemeral(
            "s1",
            AgentEventKind::AssistantContentDelta {
                content: "t".into(),
                message_id: "m1".into(),
            },
        );
        let tip = sink.session_stream("s1").tip();
        assert_eq!(tip, 2);

        assert!(sink.retire_session_stream("s1").await);
        let next = sink
            .emit_durable("s1", AgentEventKind::Cancelled)
            .await
            .unwrap();
        assert_eq!(next.session_seq, 3, "ephemeral number 2 is not reused");
    }

    #[tokio::test]
    async fn deleted_session_restarts_numbering_but_unload_does_not() {
        use querymt_agent_core::session::store::SessionStore as _;
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let sink = EventSink::new(storage.event_journal(), Arc::new(EventFanout::new()));
        let delta = || AgentEventKind::AssistantContentDelta {
            content: "t".into(),
            message_id: "m1".into(),
        };
        sink.emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        sink.emit_ephemeral("s1", delta());

        // Unloading keeps the tip, ephemeral numbers included.
        assert!(sink.retire_session_stream("s1").await);
        let next = sink
            .emit_durable("s1", AgentEventKind::Cancelled)
            .await
            .unwrap();
        assert_eq!(next.session_seq, 3);
        sink.emit_ephemeral("s1", delta());
        assert!(sink.retire_session_stream("s1").await);

        // A permanent delete: the stored copy goes, then the position.
        let lock = sink.lock_remote_sync("s1").await;
        storage.remove_remote_session_bookmark("s1").await.unwrap();
        sink.forget_deleted_session(&lock);
        drop(lock);
        sink.reopen_session("s1");
        let imported = sink
            .emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        assert_eq!(imported.session_seq, 1, "a same-id session starts at 1");
    }

    #[tokio::test]
    async fn deleted_session_closes_a_retained_stream() {
        use querymt_agent_core::session::store::SessionStore as _;
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let sink = EventSink::new(storage.event_journal(), Arc::new(EventFanout::new()));
        let retained = sink.session_stream("s1");
        retained
            .emit_persisted(AgentEventKind::SessionCreated)
            .await
            .unwrap();

        let lock = sink.lock_remote_sync("s1").await;
        storage.remove_remote_session_bookmark("s1").await.unwrap();
        sink.forget_deleted_session(&lock);
        drop(lock);
        assert_eq!(sink.session_stream_count(), 0, "unregistered while held");

        // The retained handle writes nothing for the deleted session.
        assert!(
            retained
                .emit_persisted(AgentEventKind::Cancelled)
                .await
                .is_err()
        );
        assert!(
            storage
                .event_journal()
                .load_session_stream("s1", None, None)
                .await
                .unwrap()
                .is_empty()
        );

        // Until a same-id session is live again, a fresh lookup (a task that
        // outlived the delete) is closed too and writes nothing.
        let late = sink.session_stream("s1");
        assert!(
            late.emit_persisted(AgentEventKind::Cancelled)
                .await
                .is_err()
        );
        assert_eq!(sink.session_stream_count(), 0, "the stub is not registered");
        assert!(
            storage
                .event_journal()
                .load_session_stream("s1", None, None)
                .await
                .unwrap()
                .is_empty()
        );

        // A same-id session gets a fresh stream that the old handle's
        // retirement cannot touch.
        sink.reopen_session("s1");
        let fresh = sink.session_stream("s1");
        assert!(!Arc::ptr_eq(&fresh, &retained));
        drop(retained);
        let imported = fresh
            .emit_persisted(AgentEventKind::SessionCreated)
            .await
            .unwrap();
        assert_eq!(imported.session_seq, 1);
    }

    #[tokio::test]
    async fn concurrent_session_stream_calls_share_one_stream() {
        let sink = Arc::new(make_sink().await);
        let handles: Vec<_> = (0..8)
            .map(|_| {
                let sink = sink.clone();
                tokio::spawn(async move { sink.session_stream("s1") })
            })
            .collect();
        let mut streams = Vec::new();
        for handle in handles {
            streams.push(handle.await.unwrap());
        }
        assert!(streams.iter().all(|s| Arc::ptr_eq(s, &streams[0])));
        assert_eq!(sink.session_stream_count(), 1);
    }

    #[tokio::test]
    async fn retire_keeps_a_stream_that_is_still_in_use() {
        let sink = make_sink().await;
        let held = sink.session_stream("s1");
        assert!(!sink.retire_session_stream("s1").await);
        assert_eq!(sink.session_stream_count(), 1);
        drop(held);
        assert!(sink.retire_session_stream("s1").await);
    }

    // ── emit_durable ───────────────────────────────────────────────────

    #[tokio::test]
    async fn emit_durable_persists_and_returns_event() {
        let sink = make_sink().await;
        let result = sink
            .emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();

        assert_eq!(result.session_id, "s1");
        assert!(result.stream_seq >= 1);
        assert!(!result.event_id.is_empty());
        assert!(matches!(result.kind, AgentEventKind::SessionCreated));
    }

    #[tokio::test]
    async fn emit_durable_publishes_to_fanout() {
        let sink = make_sink().await;
        let mut rx = sink.fanout().subscribe();

        sink.emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();

        let env = tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout")
            .expect("recv");

        assert!(env.is_durable());
        assert_eq!(env.session_id(), "s1");
    }

    #[tokio::test]
    async fn emit_durable_is_replayable_from_journal() {
        let sink = make_sink().await;

        sink.emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        sink.emit_durable("s1", AgentEventKind::Cancelled)
            .await
            .unwrap();

        let journal = sink.journal();
        let events = journal.load_session_stream("s1", None, None).await.unwrap();
        assert_eq!(events.len(), 2);
        assert!(matches!(events[0].kind, AgentEventKind::SessionCreated));
        assert!(matches!(events[1].kind, AgentEventKind::Cancelled));
    }

    // ── emit_ephemeral ─────────────────────────────────────────────────

    #[tokio::test]
    async fn emit_ephemeral_publishes_to_fanout() {
        let sink = make_sink().await;
        let mut rx = sink.fanout().subscribe();

        sink.emit_ephemeral(
            "s1",
            AgentEventKind::AssistantContentDelta {
                content: "hello".into(),
                message_id: "m1".into(),
            },
        );

        let env = tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout")
            .expect("recv");

        assert!(env.is_ephemeral());
    }

    #[tokio::test]
    async fn emit_ephemeral_never_persisted_to_journal() {
        let sink = make_sink().await;

        sink.emit_ephemeral(
            "s1",
            AgentEventKind::AssistantContentDelta {
                content: "tok".into(),
                message_id: "m1".into(),
            },
        );

        let journal = sink.journal();
        let events = journal.load_session_stream("s1", None, None).await.unwrap();
        assert!(
            events.is_empty(),
            "ephemeral events must never appear in journal"
        );
    }

    // ── Source-identity dedup (plan §15/§16) ───────────────────────────

    #[tokio::test]
    async fn emit_durable_from_source_dedups_and_skips_fanout() {
        let sink = make_sink().await;
        let mut rx = sink.fanout().subscribe();

        let first = sink
            .emit_durable_from_source(
                "s1",
                AgentEventKind::SessionCreated,
                Some("peer-a".to_string()),
                "node-a".to_string(),
                7,
                None,
            )
            .await
            .unwrap();
        assert!(
            first.is_some(),
            "fresh source identity persists and returns the event"
        );

        // Same (session, node, source_seq): no insert, no fanout republish —
        // duplicate replay after reconnect must never double local delivery.
        let duplicate = sink
            .emit_durable_from_source(
                "s1",
                AgentEventKind::SessionCreated,
                Some("peer-a".to_string()),
                "node-a".to_string(),
                7,
                None,
            )
            .await
            .unwrap();
        assert!(duplicate.is_none(), "duplicate replay is a no-op");

        let received = tokio::time::timeout(std::time::Duration::from_millis(200), rx.recv())
            .await
            .expect("fresh insert publishes to fanout")
            .unwrap();
        assert_eq!(received.session_id(), "s1");
        let late = tokio::time::timeout(std::time::Duration::from_millis(80), rx.recv()).await;
        assert!(late.is_err(), "duplicate must not be republished to fanout");

        // A different source sequence is a distinct event.
        let third = sink
            .emit_durable_from_source(
                "s1",
                AgentEventKind::Cancelled,
                Some("peer-a".to_string()),
                "node-a".to_string(),
                8,
                None,
            )
            .await
            .unwrap();
        assert!(third.is_some());
    }

    // ── emit (auto-classify) ───────────────────────────────────────────

    #[tokio::test]
    async fn emit_auto_classifies_durable() {
        let sink = make_sink().await;
        let result = sink
            .emit("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        assert!(
            result.is_some(),
            "SessionCreated should be classified as durable"
        );
    }

    #[tokio::test]
    async fn emit_auto_classifies_ephemeral() {
        let sink = make_sink().await;
        let result = sink
            .emit(
                "s1",
                AgentEventKind::AssistantContentDelta {
                    content: "x".into(),
                    message_id: "m".into(),
                },
            )
            .await
            .unwrap();
        assert!(
            result.is_none(),
            "ContentDelta should be classified as ephemeral"
        );
    }

    #[tokio::test]
    async fn emit_durable_with_origin_preserves_remote_metadata() {
        let sink = make_sink().await;
        let result = sink
            .emit_durable_with_origin(
                "s1",
                AgentEventKind::SessionCreated,
                EventOrigin::Remote,
                Some("peer-42".into()),
            )
            .await
            .unwrap();

        assert!(matches!(result.origin, EventOrigin::Remote));
        assert_eq!(result.source_node.as_deref(), Some("peer-42"));
    }

    // ── Invariant: no duplicate delivery on replay+live boundary ──────

    #[tokio::test]
    async fn durable_replay_plus_live_no_duplicates() {
        let sink = make_sink().await;

        // Emit 3 durable events
        let e1 = sink
            .emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        let _e2 = sink
            .emit_durable("s1", AgentEventKind::Cancelled)
            .await
            .unwrap();
        let _e3 = sink
            .emit_durable(
                "s1",
                AgentEventKind::Error {
                    message: "oops".into(),
                },
            )
            .await
            .unwrap();

        // Simulate replay from cursor after e1
        let replayed = sink
            .journal()
            .load_session_stream("s1", Some(e1.stream_seq), None)
            .await
            .unwrap();
        assert_eq!(replayed.len(), 2, "should get events after e1 only");

        // A live subscriber that started with cursor at e1 would receive
        // these same events. Dedup is done by cursor comparison.
        // The key contract: journal never returns e1 again after cursor.
    }

    // ── Invariant: durable ordering is monotonic per session stream ────

    #[tokio::test]
    async fn durable_ordering_monotonic_per_session() {
        let sink = make_sink().await;

        let e1 = sink
            .emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        let e2 = sink
            .emit_durable("s1", AgentEventKind::Cancelled)
            .await
            .unwrap();
        let e3 = sink
            .emit_durable(
                "s1",
                AgentEventKind::Error {
                    message: "x".into(),
                },
            )
            .await
            .unwrap();

        assert!(
            e1.stream_seq < e2.stream_seq,
            "seq must be monotonically increasing: {} < {}",
            e1.stream_seq,
            e2.stream_seq
        );
        assert!(
            e2.stream_seq < e3.stream_seq,
            "seq must be monotonically increasing: {} < {}",
            e2.stream_seq,
            e3.stream_seq
        );

        // Also verify via journal reload
        let events = sink
            .journal()
            .load_session_stream("s1", None, None)
            .await
            .unwrap();
        for window in events.windows(2) {
            assert!(
                window[0].stream_seq < window[1].stream_seq,
                "journal replay must be monotonically ordered"
            );
        }
    }

    // ── Invariant: DB append failure must NOT publish to fanout ────────

    #[tokio::test]
    async fn db_append_failure_does_not_publish_to_fanout() {
        use crate::session::error::SessionError;

        /// A journal that always fails on append.
        struct FailingJournal;

        #[async_trait::async_trait]
        impl EventJournal for FailingJournal {
            async fn append_durable(
                &self,
                _event: &NewDurableEvent,
            ) -> SessionResult<DurableEvent> {
                Err(SessionError::Other("simulated DB failure".into()))
            }

            async fn load_session_stream(
                &self,
                _session_id: &str,
                _after_seq: Option<i64>,
                _limit: Option<usize>,
            ) -> SessionResult<Vec<DurableEvent>> {
                Ok(vec![])
            }

            async fn load_global_stream(
                &self,
                _after_seq: Option<i64>,
                _limit: Option<usize>,
            ) -> SessionResult<Vec<DurableEvent>> {
                Ok(vec![])
            }

            async fn delete_session_events_range(
                &self,
                _session_id: &str,
                _from_seq: i64,
                _before_seq: Option<i64>,
            ) -> SessionResult<usize> {
                Ok(0)
            }

            async fn append_durable_from_source(
                &self,
                event: &NewDurableEvent,
            ) -> SessionResult<Option<DurableEvent>> {
                Ok(Some(self.append_durable(event).await?))
            }

            async fn latest_source_seq(
                &self,
                _session_id: &str,
                _source_node_id: &str,
            ) -> SessionResult<Option<i64>> {
                Ok(None)
            }

            async fn remote_sync_cursor(&self, _: &str, _: &str) -> SessionResult<Option<i64>> {
                Ok(None)
            }
            async fn advance_remote_sync_cursor(
                &self,
                _: &str,
                _: &str,
                _: i64,
                _: bool,
            ) -> SessionResult<()> {
                Ok(())
            }
            async fn load_remote_session_stream(
                &self,
                _: &str,
                _: &str,
            ) -> SessionResult<Vec<DurableEvent>> {
                Ok(vec![])
            }

            async fn max_stream_seq(&self, _session_id: &str) -> SessionResult<i64> {
                Ok(0)
            }
        }

        let fanout = Arc::new(EventFanout::new());
        let mut rx = fanout.subscribe();
        let sink = EventSink::new(Arc::new(FailingJournal), fanout);

        // Attempt durable emit — should fail
        let result = sink
            .emit_durable("s1", AgentEventKind::SessionCreated)
            .await;
        assert!(result.is_err(), "emit_durable must propagate DB failure");

        // Fanout must NOT have received anything
        let recv_result =
            tokio::time::timeout(tokio::time::Duration::from_millis(50), rx.recv()).await;
        assert!(
            recv_result.is_err(),
            "fanout must not receive event when DB append fails"
        );
    }

    // ── Invariant: ephemeral never appears in journal replay ──────────

    #[tokio::test]
    async fn ephemeral_never_in_journal_even_with_mixed_emit() {
        let sink = make_sink().await;

        // Emit durable, ephemeral, durable — interleaved
        sink.emit_durable("s1", AgentEventKind::SessionCreated)
            .await
            .unwrap();
        sink.emit_ephemeral(
            "s1",
            AgentEventKind::AssistantContentDelta {
                content: "tok1".into(),
                message_id: "m1".into(),
            },
        );
        sink.emit_ephemeral(
            "s1",
            AgentEventKind::AssistantThinkingDelta {
                content: "think".into(),
                message_id: "m2".into(),
                part_id: None,
            },
        );
        sink.emit_durable("s1", AgentEventKind::Cancelled)
            .await
            .unwrap();

        let events = sink
            .journal()
            .load_session_stream("s1", None, None)
            .await
            .unwrap();

        assert_eq!(events.len(), 2, "only durable events in journal");
        for ev in &events {
            assert!(
                !matches!(
                    ev.kind,
                    AgentEventKind::AssistantContentDelta { .. }
                        | AgentEventKind::AssistantThinkingDelta { .. }
                ),
                "ephemeral event kind must never appear in journal replay"
            );
        }
    }

    // ── Invariant: ephemeral events DO appear on live fanout ──────────

    #[tokio::test]
    async fn ephemeral_events_appear_on_live_fanout() {
        let sink = make_sink().await;
        let mut rx = sink.fanout().subscribe();

        sink.emit_ephemeral(
            "s1",
            AgentEventKind::AssistantContentDelta {
                content: "hello".into(),
                message_id: "m1".into(),
            },
        );

        let env = tokio::time::timeout(tokio::time::Duration::from_millis(100), rx.recv())
            .await
            .expect("timeout — ephemeral event must appear on fanout")
            .expect("recv");

        assert!(env.is_ephemeral());
    }

    #[tokio::test]
    async fn structured_prompt_blocks_precede_awaited_summary_and_stay_out_of_journal() {
        let sink = make_sink().await;
        let mut rx = sink.fanout().subscribe();
        let blocks = [
            querymt_agent_core::protocol::ContentBlock::Text(
                querymt_agent_core::protocol::TextContent::new("before"),
            ),
            querymt_agent_core::protocol::ContentBlock::Image(
                querymt_agent_core::protocol::ImageContent::new("AQID", "image/png"),
            ),
        ];

        for block in blocks {
            sink.emit_ephemeral(
                "s1",
                AgentEventKind::UserPromptBlock {
                    slash_command: None,
                    message_id: "m1".into(),
                    client_prompt_id: Some("client-1".into()),
                    block,
                },
            );
        }
        sink.emit_durable(
            "s1",
            AgentEventKind::PromptReceived {
                slash_command: None,
                content: "before\n\n[Image: image/png]".into(),
                message_id: Some("m1".into()),
            },
        )
        .await
        .unwrap();

        let first = rx.recv().await.unwrap();
        let second = rx.recv().await.unwrap();
        let third = rx.recv().await.unwrap();
        assert!(matches!(
            first.kind(),
            AgentEventKind::UserPromptBlock { .. }
        ));
        assert!(matches!(
            second.kind(),
            AgentEventKind::UserPromptBlock { .. }
        ));
        assert!(matches!(
            third.kind(),
            AgentEventKind::PromptReceived { .. }
        ));

        let journal = sink
            .journal()
            .load_session_stream("s1", None, None)
            .await
            .unwrap();
        assert_eq!(journal.len(), 1);
        assert!(matches!(
            journal[0].kind,
            AgentEventKind::PromptReceived { .. }
        ));
        assert!(!serde_json::to_string(&journal).unwrap().contains("AQID"));
    }

    // ── stream opening (session-storage-reliability) ───────────────────

    #[tokio::test(flavor = "current_thread")]
    async fn stream_opens_while_the_connection_is_busy() {
        use std::sync::atomic::{AtomicBool, Ordering};

        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let sink = EventSink::new(storage.event_journal(), Arc::new(EventFanout::new()));

        // Hold the connection on another thread until the test sends on
        // `release_tx`; `released` records that the lock was let go.
        let released = Arc::new(AtomicBool::new(false));
        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let conn = storage.conn();
        let flag = released.clone();
        let holder = std::thread::spawn(move || {
            let guard = conn.lock();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            flag.store(true, Ordering::SeqCst);
            drop(guard);
        });
        held_rx.recv().unwrap();

        // A sibling task on the single-threaded runtime must keep running.
        let sibling_ran = Arc::new(AtomicBool::new(false));
        let ran = sibling_ran.clone();
        tokio::spawn(async move { ran.store(true, Ordering::SeqCst) });

        let stream = sink.session_stream("s-busy");
        stream.emit(AgentEventKind::Cancelled);
        tokio::task::yield_now().await;

        assert!(
            !released.load(Ordering::SeqCst),
            "opening the stream waited for the busy connection"
        );
        assert!(
            sibling_ran.load(Ordering::SeqCst),
            "sibling task did not run while the stream opened"
        );

        // Once the connection frees up, the held event is numbered from 1.
        release_tx.send(()).unwrap();
        stream.flush().await;
        assert_eq!(stream.resolved_tip().await, 1);
        holder.join().unwrap();
    }

    #[tokio::test]
    async fn reopened_stream_continues_numbering() {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let first = EventSink::new(storage.event_journal(), Arc::new(EventFanout::new()));
        for _ in 0..3 {
            first
                .emit_durable("s-reopen", AgentEventKind::Cancelled)
                .await
                .unwrap();
        }
        drop(first);

        // A fresh sink over the same journal models a new process.
        let second = EventSink::new(storage.event_journal(), Arc::new(EventFanout::new()));
        let next = second
            .emit_durable("s-reopen", AgentEventKind::Cancelled)
            .await
            .unwrap();
        assert_eq!(next.session_seq, 4);
    }

    #[tokio::test]
    async fn ephemeral_emitted_before_base_resolves_is_numbered_after_the_journal() {
        use tokio::sync::broadcast::error::TryRecvError;

        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let first = EventSink::new(storage.event_journal(), Arc::new(EventFanout::new()));
        for _ in 0..3 {
            first
                .emit_durable("s-race", AgentEventKind::Cancelled)
                .await
                .unwrap();
        }
        drop(first);

        // Reopen over the same journal while the connection is busy, so the
        // writer cannot have read the persisted maximum (3) yet.
        let fanout = Arc::new(EventFanout::new());
        let mut rx = fanout.subscribe();
        let second = EventSink::new(storage.event_journal(), fanout);

        let (held_tx, held_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel::<()>();
        let conn = storage.conn();
        let holder = std::thread::spawn(move || {
            let guard = conn.lock();
            held_tx.send(()).unwrap();
            release_rx.recv().unwrap();
            drop(guard);
        });
        held_rx.recv().unwrap();

        let stream = second.session_stream("s-race");
        stream.emit_ephemeral(AgentEventKind::Cancelled);
        tokio::task::yield_now().await;

        // Nothing is published while the base is unknown: a relative number
        // of 1 would otherwise reach clients below the journal's 3.
        assert!(
            matches!(rx.try_recv(), Err(TryRecvError::Empty)),
            "event was published before the stream base resolved"
        );

        release_tx.send(()).unwrap();
        let envelope = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
            .await
            .expect("event is published once the base resolves")
            .unwrap();
        let Some(event) = envelope.as_ephemeral() else {
            panic!("expected the ephemeral event");
        };
        assert_eq!(event.session_seq, 4);
        assert_eq!(stream.resolved_tip().await, 4);
        holder.join().unwrap();
    }
}
