//! Per-session sync state for a remote session's history.
//!
//! The attaching agent keeps, per `(session, owner node)`, the set of
//! `source_seq` ranges it holds locally (persisted beside the remote sync
//! cursor), the ranges currently being fetched, and the owner's history epoch
//! seen at the last sync. A `watch` barrier signals every change; it lives in
//! the [`RemoteSyncRegistry`] owned by the `EventSink`, so it outlives any
//! attachment or backfill task.
//!
//! The state is deliberately transport-free: drivers (see
//! `agent::remote::event_backfill`) fetch chunks and report them here.

use std::collections::HashMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};

use parking_lot::Mutex;
use tokio::sync::{Mutex as AsyncMutex, OnceCell, OwnedMutexGuard, watch};

use crate::session::error::{SessionError, SessionResult};
use crate::session::projection::EventJournal;
use crate::session::ranges::RangeSet;

/// Result of reserving part of a requested range for fetching.
#[derive(Debug, PartialEq, Eq)]
pub enum Claim {
    /// The whole requested range is already local.
    Covered,
    /// Missing parts exist, but every one is being fetched by someone else.
    Busy,
    /// The caller now owns this missing part and must [`RemoteSyncState::release`] it.
    Part(i64, i64),
    /// The state was superseded (its stored copy is being removed): stop
    /// without fetching or reporting completion.
    Cancelled,
}

/// Outcome of comparing a chunk's history epoch with the stored one.
#[derive(Debug, PartialEq, Eq)]
pub enum EpochCheck {
    /// Same epoch (or first observation): apply the chunk.
    Current,
    /// The chunk predates the stored epoch: drop it and re-request.
    Stale,
    /// The owner rewrote its history: local rows and coverage were deleted.
    /// The chunk was not applied; the caller must resync.
    Reset,
}

#[derive(Default)]
struct Inner {
    coverage: RangeSet,
    reserved: RangeSet,
    epoch: Option<u64>,
    tip: i64,
    /// True once a sync observed the owner's tip after the live relay was
    /// subscribed, so relayed events beyond the covered range can extend it.
    live_anchored: bool,
    fill_running: bool,
    /// On-demand requests currently waiting for or fetching a range. The
    /// background fill yields to them.
    demand: usize,
    /// Syncs (attach backfill, reopen increments) currently running.
    syncing: usize,
    version: u64,
    history_denied: bool,
    denial_generation: u64,
}

pub struct RemoteSyncState {
    session_id: String,
    node_id: String,
    journal: Arc<dyn EventJournal>,
    inner: Mutex<Inner>,
    hydrated: OnceCell<()>,
    /// Serialises hydration, epoch checks, persistence and coverage updates.
    /// Shared by every state of the session, including the replacements of a
    /// state dropped by [`RemoteSyncRegistry::forget_locked`], so an old
    /// state can never write while a replacement hydrates.
    apply: Arc<AsyncMutex<()>>,
    /// Set once this state was dropped from the registry (its stored copy is
    /// being deleted). Checked under `apply` before every journal write.
    superseded: AtomicBool,
    /// Serialises opens (first sync / incremental sync) so a load racing the
    /// attach backfill waits for it instead of transferring the same range.
    open: AsyncMutex<()>,
    changed: watch::Sender<u64>,
    requests: std::sync::atomic::AtomicU64,
    received: std::sync::atomic::AtomicU64,
    inserted: std::sync::atomic::AtomicU64,
}

impl RemoteSyncState {
    fn new(
        session_id: &str,
        node_id: &str,
        journal: Arc<dyn EventJournal>,
        apply: Arc<AsyncMutex<()>>,
    ) -> Self {
        Self {
            session_id: session_id.to_string(),
            node_id: node_id.to_string(),
            journal,
            inner: Mutex::new(Inner::default()),
            hydrated: OnceCell::new(),
            apply,
            superseded: AtomicBool::new(false),
            open: AsyncMutex::new(()),
            changed: watch::channel(0).0,
            requests: Default::default(),
            received: Default::default(),
            inserted: Default::default(),
        }
    }

    /// Count one chunk request that returned `received` events.
    pub fn record_request(&self, received: usize) {
        use std::sync::atomic::Ordering::Relaxed;
        self.requests.fetch_add(1, Relaxed);
        self.received.fetch_add(received as u64, Relaxed);
    }

    /// Count events newly persisted (not duplicates).
    pub fn record_inserted(&self, inserted: usize) {
        self.inserted
            .fetch_add(inserted as u64, std::sync::atomic::Ordering::Relaxed);
    }

    /// `(chunk requests, events received, events newly persisted)` so far.
    pub fn transfers(&self) -> (u64, u64, u64) {
        use std::sync::atomic::Ordering::Relaxed;
        (
            self.requests.load(Relaxed),
            self.received.load(Relaxed),
            self.inserted.load(Relaxed),
        )
    }

    /// True once the registry dropped this state; it writes nothing more.
    pub fn is_superseded(&self) -> bool {
        self.superseded.load(AtomicOrdering::SeqCst)
    }

    /// Owner node whose history this state tracks.
    pub fn node_id(&self) -> &str {
        &self.node_id
    }

    /// The session this state tracks.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }

    /// Run a live append (relay or gap repair) of this state's source under
    /// the session's apply lock, failing instead when the state was
    /// superseded. A removal holds that lock through its commit and
    /// supersedes the state before releasing it, so no append through an old
    /// state can commit after the copy is gone.
    ///
    /// The append runs in its own task, holding the lock until it finished:
    /// a caller that stops waiting cannot release the lock while a write it
    /// submitted is still running, so a removal always commits after it.
    pub async fn append_current<T: Send + 'static>(
        self: &Arc<Self>,
        append: impl std::future::Future<Output = SessionResult<T>> + Send + 'static,
    ) -> SessionResult<T> {
        let state = self.clone();
        tokio::spawn(async move {
            let _apply = state.apply.lock().await;
            state.ensure_current()?;
            append.await
        })
        .await
        .map_err(|err| SessionError::Other(format!("remote append task failed: {err}")))?
    }

    /// Fails when the state was superseded. The caller holds `apply`.
    fn ensure_current(&self) -> SessionResult<()> {
        if self.is_superseded() {
            return Err(SessionError::Other(format!(
                "sync state of remote session {} was discarded with its local copy",
                self.session_id
            )));
        }
        Ok(())
    }

    /// Load persisted coverage, cursor and epoch (once). Runs under the
    /// session's apply lock, so it never observes a deletion or an old
    /// state's write half done.
    pub async fn hydrate(&self) -> SessionResult<()> {
        self.hydrated
            .get_or_try_init(|| async {
                let _apply = self.apply.lock().await;
                self.ensure_current()?;
                let cursor = self
                    .journal
                    .remote_sync_cursor(&self.session_id, &self.node_id)
                    .await?
                    .unwrap_or(0);
                let ranges = self
                    .journal
                    .remote_coverage(&self.session_id, &self.node_id)
                    .await?;
                let epoch = self
                    .journal
                    .remote_history_epoch(&self.session_id, &self.node_id)
                    .await?;
                let mut inner = self.inner.lock();
                inner.coverage = RangeSet::from_ranges(ranges);
                if cursor > 0 {
                    inner.coverage.insert(1, cursor);
                }
                inner.tip = inner.tip.max(inner.coverage.max_end().unwrap_or(0));
                inner.epoch = epoch;
                Ok(())
            })
            .await
            .map(|_| ())
    }

    fn bump(&self, inner: &mut Inner) {
        inner.version += 1;
        self.changed.send_replace(inner.version);
    }

    /// Subscribe before checking a condition, then `changed().await`, so a
    /// change between the check and the wait is never missed.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.changed.subscribe()
    }

    /// A denial remains in force across attachment loss, for this owner/session pair.
    pub fn note_history_denial(&self) {
        let mut inner = self.inner.lock();
        inner.history_denied = true;
        inner.denial_generation = inner.denial_generation.wrapping_add(1);
    }

    pub fn history_denied(&self) -> bool {
        self.inner.lock().history_denied
    }

    pub fn denial_generation(&self) -> u64 {
        self.inner.lock().denial_generation
    }

    /// An authorization started before a newer denial cannot clear it.
    pub fn note_history_authorization(&self, generation: u64) {
        let mut inner = self.inner.lock();
        if inner.denial_generation == generation {
            inner.history_denied = false;
        }
    }

    pub fn coverage(&self) -> RangeSet {
        self.inner.lock().coverage.clone()
    }

    pub fn is_covered(&self, start: i64, end: i64) -> bool {
        self.inner.lock().coverage.covers(start, end)
    }

    pub fn has_data(&self) -> bool {
        !self.inner.lock().coverage.is_empty()
    }

    /// Highest covered `source_seq` (0 when nothing is covered).
    pub fn max_covered(&self) -> i64 {
        self.inner.lock().coverage.max_end().unwrap_or(0)
    }

    /// Highest owner tip observed so far.
    pub fn tip(&self) -> i64 {
        self.inner.lock().tip
    }

    pub fn epoch(&self) -> Option<u64> {
        self.inner.lock().epoch
    }

    /// Reserve the first missing, unreserved part of `[start, end]`.
    pub fn claim(&self, start: i64, end: i64) -> Claim {
        let mut inner = self.inner.lock();
        let gaps = inner.coverage.gaps(start, end);
        if gaps.is_empty() {
            return Claim::Covered;
        }
        let free = gaps
            .iter()
            .find_map(|&(a, b)| inner.reserved.gaps(a, b).into_iter().next());
        match free {
            Some((a, b)) => {
                inner.reserved.insert(a, b);
                Claim::Part(a, b)
            }
            None => Claim::Busy,
        }
    }

    /// Like [`Self::claim`] for the background fill: yields (`Busy`) while an
    /// on-demand request is pending, so a user waiting for older history is
    /// never starved by the fill re-claiming every released range.
    pub fn claim_fill(&self, start: i64, end: i64) -> Claim {
        // A superseded state's fill stops instead of fetching for a copy
        // that is being deleted.
        if self.is_superseded() {
            return Claim::Cancelled;
        }
        if self.inner.lock().demand > 0 {
            return Claim::Busy;
        }
        self.claim(start, end)
    }

    /// Mark a sync as running until the guard drops.
    pub fn begin_sync(self: &Arc<Self>) -> SyncGuard {
        self.inner.lock().syncing += 1;
        SyncGuard(self.clone())
    }

    /// Wait until no sync is running. This is the load barrier: a load that
    /// triggered or joined a sync waits here, then reads the local journal.
    pub async fn wait_synced(&self) {
        loop {
            let mut rx = self.changed.subscribe();
            if self.inner.lock().syncing == 0 {
                return;
            }
            if rx.changed().await.is_err() {
                return;
            }
        }
    }

    /// Mark an on-demand request as pending until the guard drops.
    pub fn demand_guard(self: &Arc<Self>) -> DemandGuard {
        self.inner.lock().demand += 1;
        DemandGuard(self.clone())
    }

    pub fn release(&self, start: i64, end: i64) {
        let mut inner = self.inner.lock();
        inner.reserved.remove(start, end);
        self.bump(&mut inner);
    }

    /// Exclusive access for running an open.
    pub async fn lock_open(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.open.lock().await
    }

    /// Exclusive access for applying one chunk.
    pub async fn lock_apply(&self) -> tokio::sync::MutexGuard<'_, ()> {
        self.apply.lock().await
    }

    /// Compare a chunk's epoch with the stored one. The caller holds the
    /// [`Self::lock_apply`] guard.
    pub async fn check_epoch(&self, chunk_epoch: u64) -> SessionResult<EpochCheck> {
        // Under the apply guard: once this passes, the caller's persistence
        // and coverage update finish before any supersede can take effect.
        self.ensure_current()?;
        let (stored, has_data) = {
            let inner = self.inner.lock();
            (inner.epoch, !inner.coverage.is_empty())
        };
        match stored {
            Some(epoch) if epoch == chunk_epoch => Ok(EpochCheck::Current),
            Some(epoch) if chunk_epoch < epoch => Ok(EpochCheck::Stale),
            // First observation: remember it. Existing data of unknown
            // epoch is only trusted while the owner never rewrote history.
            None if !has_data || chunk_epoch == 0 => {
                self.journal
                    .set_remote_history_epoch(&self.session_id, &self.node_id, chunk_epoch)
                    .await?;
                let mut inner = self.inner.lock();
                inner.epoch = Some(chunk_epoch);
                Ok(EpochCheck::Current)
            }
            _ => {
                self.reset_local_copy_locked(chunk_epoch).await?;
                Ok(EpochCheck::Reset)
            }
        }
    }

    /// Discard the local copy of this source (rows, coverage, cursor) so the
    /// next sync transfers it afresh. Used when the owner cannot report
    /// rewrites (no chunk support), where each sync replaces the copy.
    pub async fn reset_local_copy(&self) -> SessionResult<()> {
        let _apply = self.lock_apply().await;
        self.reset_local_copy_locked(0).await
    }

    /// As [`Self::reset_local_copy`]; the caller holds the apply guard.
    pub async fn reset_local_copy_locked(&self, epoch: u64) -> SessionResult<()> {
        self.ensure_current()?;
        self.journal
            .reset_remote_source(&self.session_id, &self.node_id)
            .await?;
        self.journal
            .set_remote_history_epoch(&self.session_id, &self.node_id, epoch)
            .await?;
        let mut inner = self.inner.lock();
        inner.coverage.clear();
        inner.epoch = Some(epoch);
        inner.tip = 0;
        inner.live_anchored = false;
        self.bump(&mut inner);
        Ok(())
    }

    /// Record `[start, end]` as fully held and advance the contiguous sync
    /// cursor. `tip` is the owner's stream tip from the same chunk. The
    /// caller holds the [`Self::lock_apply`] guard and has persisted the
    /// chunk's events.
    pub async fn mark_covered(&self, start: i64, end: i64, tip: i64) -> SessionResult<()> {
        self.ensure_current()?;
        if start <= end {
            self.journal
                .add_remote_coverage(&self.session_id, &self.node_id, start, end)
                .await?;
        }
        let (contiguous, tip) = {
            let mut inner = self.inner.lock();
            inner.coverage.insert(start, end);
            inner.tip = inner.tip.max(tip).max(end);
            (inner.coverage.contiguous_end(), inner.tip)
        };
        // The cursor only ever describes the contiguous prefix, so older
        // agents resuming from it never skip a hole.
        self.journal
            .advance_remote_sync_cursor(
                &self.session_id,
                &self.node_id,
                contiguous,
                contiguous >= tip,
            )
            .await?;
        let mut inner = self.inner.lock();
        self.bump(&mut inner);
        Ok(())
    }

    pub fn set_live_anchored(&self, anchored: bool) {
        self.inner.lock().live_anchored = anchored;
    }

    /// A relayed (or gap-recovered) live event with owner position `seq` was
    /// persisted. When a sync anchored the live stream, everything between the
    /// covered tip and `seq` is already held (the relay delivers in order and
    /// repairs gaps), so coverage follows it - unless a fetch is reserving
    /// that range, which will cover it itself.
    pub async fn note_live(&self, seq: i64) -> SessionResult<()> {
        // Decide only after taking the apply lock: an epoch reset or a fetch
        // may have changed the state while this call waited.
        let _guard = self.apply.lock().await;
        if self.is_superseded() {
            return Ok(());
        }
        let range = {
            let inner = self.inner.lock();
            let max = inner.coverage.max_end().unwrap_or(0);
            if !inner.live_anchored
                || seq <= max
                || !inner.reserved.gaps(max + 1, seq).eq(&[(max + 1, seq)])
            {
                return Ok(());
            }
            (max + 1, seq)
        };
        self.journal
            .add_remote_coverage(&self.session_id, &self.node_id, range.0, range.1)
            .await?;
        let mut inner = self.inner.lock();
        inner.coverage.insert(range.0, range.1);
        inner.tip = inner.tip.max(range.1);
        self.bump(&mut inner);
        Ok(())
    }

    /// Claim the single background fill of this session.
    pub fn try_start_fill(&self) -> bool {
        let mut inner = self.inner.lock();
        !std::mem::replace(&mut inner.fill_running, true)
    }

    pub fn finish_fill(&self) {
        self.inner.lock().fill_running = false;
    }
}

/// Marks a running sync; see [`RemoteSyncState::wait_synced`].
pub struct SyncGuard(Arc<RemoteSyncState>);

impl Drop for SyncGuard {
    fn drop(&mut self) {
        let mut inner = self.0.inner.lock();
        inner.syncing = inner.syncing.saturating_sub(1);
        self.0.bump(&mut inner);
    }
}

/// Keeps the background fill yielding while an on-demand request is pending.
pub struct DemandGuard(Arc<RemoteSyncState>);

impl Drop for DemandGuard {
    fn drop(&mut self) {
        let mut inner = self.0.inner.lock();
        inner.demand = inner.demand.saturating_sub(1);
        self.0.bump(&mut inner);
    }
}

/// All sync states of one `EventSink`.
#[derive(Default)]
pub struct RemoteSyncRegistry {
    states: Mutex<HashMap<(String, String), Arc<RemoteSyncState>>>,
    /// One apply lock per session, shared by its current and superseded
    /// states.
    locks: Mutex<LockMap>,
}

/// Smallest lock-map size that triggers a sweep of unowned entries.
const LOCK_SWEEP_MIN: usize = 64;

#[derive(Default)]
struct LockMap {
    entries: HashMap<String, Arc<AsyncMutex<()>>>,
    /// Map size at which the next new entry first sweeps unowned ones.
    sweep_at: usize,
}

impl LockMap {
    /// Drop entries whose map reference is the only one left. Clones are
    /// only taken under the map's mutex, so such an entry is unowned.
    fn sweep(&mut self) {
        self.entries.retain(|_, lock| Arc::strong_count(lock) > 1);
        self.sweep_at = (self.entries.len() * 2).max(LOCK_SWEEP_MIN);
    }
}

impl RemoteSyncRegistry {
    /// The apply lock shared by every state of `session_id`, kept across
    /// [`Self::forget_locked`] while anything still owns it.
    ///
    /// Every owner (a state, a waiter of [`Self::lock_session`], a held
    /// guard) holds a clone of the `Arc`, and clones are only taken under the
    /// map's mutex. Unowned entries are swept only when a new entry is
    /// added and the map doubled since the last sweep, so lookups of existing
    /// entries stay O(1) and the map does not keep one entry per deleted
    /// session.
    fn session_lock(&self, session_id: &str) -> Arc<AsyncMutex<()>> {
        let mut locks = self.locks.lock();
        if let Some(lock) = locks.entries.get(session_id) {
            return lock.clone();
        }
        if locks.entries.len() >= locks.sweep_at {
            locks.sweep();
        }
        locks
            .entries
            .entry(session_id.to_string())
            .or_default()
            .clone()
    }

    pub fn state(
        &self,
        session_id: &str,
        node_id: &str,
        journal: &Arc<dyn EventJournal>,
    ) -> Arc<RemoteSyncState> {
        let key = (session_id.to_string(), node_id.to_string());
        // Cached state: no lock-map access on the live-relay path.
        if let Some(state) = self.states.lock().get(&key) {
            return state.clone();
        }
        let lock = self.session_lock(session_id);
        self.states
            .lock()
            .entry(key)
            .or_insert_with(|| {
                Arc::new(RemoteSyncState::new(
                    session_id,
                    node_id,
                    journal.clone(),
                    lock,
                ))
            })
            .clone()
    }

    /// Wait for in-flight hydrations and chunk applications of `session_id`
    /// and block new ones until the returned lock drops. Take it before
    /// deleting this node's copy of the session, then call
    /// [`Self::forget_locked`] once the copy is gone.
    pub async fn lock_session(&self, session_id: &str) -> RemoteSyncLock {
        RemoteSyncLock {
            session_id: session_id.to_string(),
            _guard: self.session_lock(session_id).lock_owned().await,
        }
    }

    /// Drops the cached state of every owner node of the locked session, so
    /// the next attachment hydrates from storage again (after the lock is
    /// released). The dropped states are superseded: whoever still holds
    /// one (a running fill) writes nothing more to the shared source.
    pub fn forget_locked(&self, lock: &RemoteSyncLock) {
        let session_id = lock.session_id.as_str();
        self.states.lock().retain(|(sid, _), state| {
            if sid != session_id {
                return true;
            }
            state.superseded.store(true, AtomicOrdering::SeqCst);
            let mut inner = state.inner.lock();
            state.bump(&mut inner);
            false
        });
    }
}

/// Holds a session's remote-sync apply lock; see
/// [`RemoteSyncRegistry::lock_session`].
pub struct RemoteSyncLock {
    session_id: String,
    _guard: OwnedMutexGuard<()>,
}

impl RemoteSyncLock {
    /// The locked session.
    pub fn session_id(&self) -> &str {
        &self.session_id
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::backend::StorageBackend;
    use querymt_agent_sqlite::session::sqlite_storage::SqliteStorage;

    async fn state() -> (Arc<RemoteSyncState>, Arc<dyn EventJournal>) {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal = storage.event_journal();
        let registry = RemoteSyncRegistry::default();
        let state = registry.state("s1", "node-a", &journal);
        state.hydrate().await.unwrap();
        (state, journal)
    }

    #[tokio::test]
    async fn forgotten_session_rehydrates_after_its_copy_is_deleted() {
        use querymt_agent_core::session::store::SessionStore as _;
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal = storage.event_journal();
        let registry = RemoteSyncRegistry::default();
        let state = registry.state("s1", "node-a", &journal);
        state.hydrate().await.unwrap();
        state.mark_covered(1, 20, 20).await.unwrap();
        let other = registry.state("s2", "node-a", &journal);

        // Dismissal locks the session, deletes the stored copy, then drops
        // the cache.
        let lock = registry.lock_session("s1").await;
        storage.remove_remote_session_bookmark("s1").await.unwrap();
        assert!(state.has_data(), "the cached state still claims coverage");
        registry.forget_locked(&lock);
        drop(lock);

        let fresh = registry.state("s1", "node-a", &journal);
        assert!(!Arc::ptr_eq(&fresh, &state));
        fresh.hydrate().await.unwrap();
        assert!(!fresh.has_data());
        assert_eq!(
            fresh.claim(1, 20),
            Claim::Part(1, 20),
            "history is requested again"
        );
        assert!(Arc::ptr_eq(
            &registry.state("s2", "node-a", &journal),
            &other
        ));
    }

    /// A caller that stops waiting does not release the apply lock while
    /// its append is still running: a removal taking the lock next commits
    /// after the append.
    #[tokio::test]
    async fn a_cancelled_append_keeps_the_lock_until_it_finished() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal = storage.event_journal();
        let registry = RemoteSyncRegistry::default();
        let state = registry.state("s1", "node-a", &journal);
        let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let finished = done.clone();
        let cancelled = tokio::time::timeout(
            std::time::Duration::from_millis(10),
            state.append_current(async move {
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                finished.store(true, AtomicOrdering::SeqCst);
                Ok(())
            }),
        )
        .await;
        assert!(cancelled.is_err(), "the caller stopped waiting");
        let _lock = registry.lock_session("s1").await;
        assert!(
            done.load(AtomicOrdering::SeqCst),
            "the lock was held until the append finished"
        );
    }

    #[tokio::test]
    async fn superseded_state_cannot_write_or_reset_the_shared_source() {
        use querymt_agent_core::session::store::SessionStore as _;
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal = storage.event_journal();
        let registry = RemoteSyncRegistry::default();
        let old = registry.state("s1", "node-a", &journal);
        old.hydrate().await.unwrap();
        // Live-anchored, so only the superseded check keeps `note_live` below
        // from recording coverage.
        old.set_live_anchored(true);

        // An in-flight application holds the apply lock: the delete waits.
        let apply = old.lock_apply().await;
        let locking = registry.lock_session("s1");
        tokio::pin!(locking);
        assert!(
            futures_util::poll!(locking.as_mut()).is_pending(),
            "deletion waits for the running application"
        );
        old.mark_covered(1, 10, 10).await.unwrap();
        drop(apply);
        let lock = locking.await;
        storage.remove_remote_session_bookmark("s1").await.unwrap();
        registry.forget_locked(&lock);

        // The replacement cannot hydrate until the deletion is done.
        let fresh = registry.state("s1", "node-a", &journal);
        assert!(!Arc::ptr_eq(&fresh, &old));
        {
            let hydrating = fresh.hydrate();
            tokio::pin!(hydrating);
            assert!(futures_util::poll!(hydrating.as_mut()).is_pending());
            drop(lock);
            hydrating.await.unwrap();
        }
        assert!(!fresh.has_data());

        // The superseded state neither records coverage nor resets the source.
        fresh.mark_covered(1, 5, 5).await.unwrap();
        assert!(old.is_superseded());
        assert_eq!(old.claim_fill(1, 100), Claim::Cancelled, "its fill stops");
        assert_eq!(old.claim_fill(1, 5), Claim::Cancelled);
        assert!(old.append_current(async { Ok(()) }).await.is_err());
        assert!(old.mark_covered(20, 30, 30).await.is_err());
        assert!(old.reset_local_copy().await.is_err());
        assert!(old.check_epoch(7).await.is_err());
        old.note_live(40).await.unwrap();
        assert_eq!(
            journal.remote_coverage("s1", "node-a").await.unwrap(),
            vec![(1, 5)],
            "only the replacement's coverage is stored"
        );
    }

    #[tokio::test]
    async fn lock_entries_are_reclaimed_only_when_unowned() {
        let storage = SqliteStorage::connect(":memory:".into()).await.unwrap();
        let journal = storage.event_journal();
        let registry = RemoteSyncRegistry::default();
        let entries = |registry: &RemoteSyncRegistry| {
            let mut keys: Vec<String> = registry.locks.lock().entries.keys().cloned().collect();
            keys.sort();
            keys
        };

        // A held guard keeps its entry; a forgotten state no longer does.
        let state = registry.state("gone", "node-a", &journal);
        let lock = registry.lock_session("gone").await;
        registry.forget_locked(&lock);
        drop(state);
        registry.lock_session("other").await;
        registry.locks.lock().sweep();
        assert_eq!(entries(&registry), vec!["gone"]);

        // Once the guard drops nothing owns it, and a sweep reclaims it.
        drop(lock);
        let kept = registry.state("kept", "node-a", &journal);
        registry.locks.lock().sweep();
        assert_eq!(entries(&registry), vec!["kept"]);

        // Cached lookups never sweep; new entries sweep once the map doubled.
        for i in 0..LOCK_SWEEP_MIN - 1 {
            drop(registry.lock_session(&format!("s{i}")).await);
        }
        registry.state("kept", "node-a", &journal);
        assert_eq!(entries(&registry).len(), LOCK_SWEEP_MIN);
        drop(registry.lock_session("new").await);
        assert_eq!(
            entries(&registry),
            vec!["kept", "new"],
            "unowned entries are reclaimed when the map grows"
        );

        // A live state keeps sharing its mutex with a later lock.
        let lock = registry.lock_session("kept").await;
        assert!(
            kept.apply.try_lock().is_err(),
            "the state's mutex is the locked one"
        );
        drop(lock);
    }

    #[tokio::test]
    async fn claim_reserves_missing_parts_and_reports_busy() {
        let (state, _) = state().await;
        state.mark_covered(10, 20, 20).await.unwrap();
        assert_eq!(state.claim(10, 20), Claim::Covered);
        assert_eq!(state.claim(1, 30), Claim::Part(1, 9));
        // The same request now sees the other missing part, never the first.
        assert_eq!(state.claim(1, 30), Claim::Part(21, 30));
        assert_eq!(state.claim(1, 30), Claim::Busy);
        state.release(1, 9);
        assert_eq!(state.claim(1, 30), Claim::Part(1, 9));
    }

    #[tokio::test]
    async fn reset_local_copy_clears_rows_coverage_and_cursor() {
        let (state, journal) = state().await;
        state.mark_covered(1, 20, 20).await.unwrap();
        assert!(state.has_data());
        state.reset_local_copy().await.unwrap();
        assert!(!state.has_data());
        assert_eq!(state.tip(), 0);
        assert_eq!(state.claim(1, 20), Claim::Part(1, 20));
        assert_eq!(
            journal.remote_sync_cursor("s1", "node-a").await.unwrap(),
            Some(0)
        );
        assert!(
            journal
                .remote_coverage("s1", "node-a")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn coverage_and_epoch_persist_across_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sync.db");
        {
            let storage = SqliteStorage::connect(path.clone()).await.unwrap();
            let journal = storage.event_journal();
            let state = RemoteSyncRegistry::default().state("s1", "node-a", &journal);
            state.hydrate().await.unwrap();
            assert_eq!(state.check_epoch(3).await.unwrap(), EpochCheck::Current);
            state.mark_covered(50, 60, 60).await.unwrap();
            state.mark_covered(61, 70, 70).await.unwrap();
            state.mark_covered(1, 9, 70).await.unwrap();
        }
        let storage = SqliteStorage::connect(path).await.unwrap();
        let journal = storage.event_journal();
        let state = RemoteSyncRegistry::default().state("s1", "node-a", &journal);
        state.hydrate().await.unwrap();
        assert_eq!(state.coverage().ranges(), &[(1, 9), (50, 70)]);
        assert_eq!(state.epoch(), Some(3));
        assert_eq!(state.tip(), 70);
        // The cursor only describes the contiguous prefix.
        assert_eq!(
            journal.remote_sync_cursor("s1", "node-a").await.unwrap(),
            Some(9)
        );
    }

    #[tokio::test]
    async fn epoch_mismatch_resets_and_stale_chunks_are_dropped() {
        let (state, journal) = state().await;
        assert_eq!(state.check_epoch(0).await.unwrap(), EpochCheck::Current);
        state.mark_covered(1, 10, 10).await.unwrap();
        assert_eq!(state.check_epoch(1).await.unwrap(), EpochCheck::Reset);
        assert!(!state.has_data());
        assert_eq!(state.epoch(), Some(1));
        assert_eq!(state.check_epoch(0).await.unwrap(), EpochCheck::Stale);
        assert_eq!(
            journal.remote_sync_cursor("s1", "node-a").await.unwrap(),
            Some(0)
        );
        assert!(
            journal
                .remote_coverage("s1", "node-a")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn live_events_extend_coverage_only_when_anchored_and_unreserved() {
        let (state, _) = state().await;
        state.mark_covered(1, 10, 10).await.unwrap();
        state.note_live(14).await.unwrap();
        assert_eq!(state.max_covered(), 10, "not anchored yet");
        state.set_live_anchored(true);
        assert_eq!(state.claim(11, 20), Claim::Part(11, 20));
        state.note_live(14).await.unwrap();
        assert_eq!(state.max_covered(), 10, "range is being fetched");
        state.release(11, 20);
        state.note_live(14).await.unwrap();
        assert_eq!(state.max_covered(), 14);
    }

    #[tokio::test]
    async fn live_note_waiting_for_apply_lock_revalidates_after_epoch_reset() {
        let (state, journal) = state().await;
        assert_eq!(state.check_epoch(0).await.unwrap(), EpochCheck::Current);
        state.mark_covered(1, 10, 10).await.unwrap();
        state.set_live_anchored(true);

        let guard = state.lock_apply().await;
        let waiting = {
            let state = state.clone();
            tokio::spawn(async move { state.note_live(14).await })
        };
        tokio::task::yield_now().await;
        // The reset runs while note_live is queued behind the apply lock.
        assert_eq!(state.check_epoch(1).await.unwrap(), EpochCheck::Reset);
        drop(guard);
        waiting.await.unwrap().unwrap();

        assert_eq!(state.max_covered(), 0, "no coverage after the reset");
        assert!(
            journal
                .remote_coverage("s1", "node-a")
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn fill_yields_to_pending_on_demand_requests() {
        let (state, _) = state().await;
        assert_eq!(state.claim_fill(1, 10), Claim::Part(1, 10));
        state.release(1, 10);
        let guard = state.demand_guard();
        assert_eq!(state.claim_fill(1, 10), Claim::Busy);
        assert_eq!(state.claim(1, 10), Claim::Part(1, 10));
        drop(guard);
        state.release(1, 10);
        assert_eq!(state.claim_fill(1, 10), Claim::Part(1, 10));
    }

    #[tokio::test]
    async fn barrier_wakes_waiters_on_change() {
        let (state, _) = state().await;
        let mut rx = state.subscribe();
        let waiter = {
            let state = state.clone();
            tokio::spawn(async move {
                while !state.is_covered(1, 5) {
                    rx.changed().await.unwrap();
                }
            })
        };
        tokio::task::yield_now().await;
        state.mark_covered(1, 5, 5).await.unwrap();
        tokio::time::timeout(std::time::Duration::from_secs(2), waiter)
            .await
            .unwrap()
            .unwrap();
    }
}
