//! Per-session ordered event stream.
//!
//! One [`SessionEventStream`] exists per session and is the single ordering
//! authority for that session's locally produced events:
//!
//! 1. **Sequence at emit time.** Emitting assigns the next `session_seq`
//!    synchronously, before any spawn or write. Durable and ephemeral events
//!    share the counter. A new stream does not read the journal on the
//!    caller's thread: it starts with an *unresolved base*, numbers events
//!    relative to it, and holds them back. The writer task reads the
//!    journal's highest number off the async runtime, then renumbers the held
//!    events to absolute values and publishes them in order.
//! 2. **Ordered durable writer.** Durable events are queued to one writer task
//!    per session, persisted in batches (one transaction per batch), and only
//!    published after they are persisted.
//! 3. **Ephemeral reorder buffer.** Ephemeral events publish inline unless an
//!    earlier durable event is still unpublished, in which case they wait for
//!    exactly the events with a lower `session_seq` (never for later ones).
//!
//! Fanout order therefore equals `session_seq` order, and the journal stores
//! the same order.

use crate::event_fanout::EventFanout;
use crate::session::domain::DelegationStatus;
use crate::session::error::{SessionError, SessionResult};
use crate::session::projection::{EventJournal, NewDurableEvent, SelectionRepeat};
use parking_lot::Mutex;
use querymt_agent_core::events::{
    AgentEventKind, Durability, DurableEvent, EphemeralEvent, EventEnvelope, EventOrigin,
    classify_durability,
};
use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering as AtomicOrdering};
use tokio::sync::{mpsc, oneshot, watch};

/// Most durable events the writer persists in one transaction.
const BATCH_LIMIT: usize = 64;

/// Something waiting for its turn to be published.
enum Slot {
    /// A durable write failed or was not due (its [`Condition`] did not hold):
    /// nothing to publish, but do not block later events.
    Skip,
    Publish(Box<(EventEnvelope, Option<tracing::Span>)>),
}

struct State {
    /// Highest number already used before this stream (journal maximum or a
    /// retired stream's tip). `None` until the writer task has resolved it;
    /// until then every number below is relative to the unknown base and
    /// nothing is published.
    base: Option<i64>,
    /// Next sequence number to hand out.
    next_seq: i64,
    /// Lowest sequence number not yet published (or skipped).
    next_publish: i64,
    /// Completed slots that cannot be published yet, keyed by sequence.
    ready: BTreeMap<i64, Slot>,
    /// The base could not be read: nothing is ever published, so nothing is
    /// held in `ready` either. Set under this lock together with
    /// [`Shared::failed`].
    failed: bool,
}

impl State {
    /// Fix the base: shift every relative number to its absolute value and
    /// publish whatever was held back, in order.
    fn resolve(&mut self, base: i64, fanout: &EventFanout) {
        self.base = Some(base);
        self.next_seq += base;
        self.next_publish += base;
        for (seq, mut slot) in std::mem::take(&mut self.ready) {
            if let Slot::Publish(publication) = &mut slot
                && let EventEnvelope::Ephemeral(event) = &mut publication.0
            {
                event.session_seq += base;
            }
            self.ready.insert(seq + base, slot);
        }
        while let Some(slot) = self.ready.remove(&self.next_publish) {
            Self::publish(slot, fanout);
            self.next_publish += 1;
        }
    }

    fn complete(&mut self, seq: i64, slot: Slot, fanout: &EventFanout) {
        if self.failed {
            // A failed or closed stream publishes nothing more and holds
            // nothing: the slot is dropped.
            return;
        }
        if self.base.is_none() {
            // Numbers are still relative: hold until `resolve`.
            self.ready.insert(seq, slot);
            return;
        }
        if seq == self.next_publish && self.ready.is_empty() {
            Self::publish(slot, fanout);
            self.next_publish += 1;
            return;
        }
        self.ready.insert(seq, slot);
        while let Some(slot) = self.ready.remove(&self.next_publish) {
            Self::publish(slot, fanout);
            self.next_publish += 1;
        }
    }

    fn publish(slot: Slot, fanout: &EventFanout) {
        if let Slot::Publish(publication) = slot {
            let (envelope, parent) = *publication;
            fanout.publish_with_context(envelope, parent);
        }
    }
}

struct Shared {
    session_id: String,
    journal: Arc<dyn EventJournal>,
    fanout: Arc<EventFanout>,
    state: Mutex<State>,
    /// Lowest allowed base: the tip of a retired stream of this session.
    floor: i64,
    /// Publishes the resolved base to async waiters.
    base_tx: watch::Sender<Option<i64>>,
    /// Set when the journal's highest number could not be read. A failed
    /// stream publishes nothing and fails every durable write with that
    /// error; the registry replaces it on the next use.
    failed: AtomicBool,
    /// Set when the session was permanently deleted: later writes fail
    /// without touching the journal and nothing more is published.
    closed: AtomicBool,
    /// Lifecycle gate: the writer holds it from the `closed` check through
    /// a batch's persistence and publication, and [`SessionEventStream::close_gated`]
    /// takes it to close the stream. A batch therefore either completes
    /// before the close or sees it and writes nothing.
    gate: tokio::sync::Mutex<()>,
}

/// Messages to a session's writer task, processed strictly in order.
// `Write` is the common message; boxing it would add an allocation per durable
// event on the emit path just to shrink the rare `Flush` variant.
#[expect(
    clippy::large_enum_variant,
    reason = "boxing costs an allocation on the hot path"
)]
enum WriterMsg {
    Write(PendingWrite),
    /// Acknowledged once every write queued before it has been persisted and
    /// published.
    Flush(oneshot::Sender<()>),
}

/// Answers the caller awaiting a write: the persisted event, or `None` when its
/// [`Condition`] did not hold.
type Reply = oneshot::Sender<SessionResult<Option<DurableEvent>>>;

/// What must hold when the journal writes an event. The check and the write are
/// one transaction of their own; when it does not hold, nothing is persisted
/// or published.
enum Condition {
    /// The event ends a delegation, from one of these statuses
    /// ([`EventJournal::append_delegation_end`]).
    DelegationIn(Box<[DelegationStatus]>),
    /// The event records the session's current model selection and does not
    /// repeat the last one ([`EventJournal::append_selection`]).
    NewSelection(SelectionRepeat),
}

struct PendingWrite {
    /// Relative to the base when `relative`, absolute otherwise.
    seq: i64,
    /// Queued before the base was resolved.
    relative: bool,
    event: NewDurableEvent,
    parent: Option<tracing::Span>,
    reply: Option<Reply>,
    /// Set for an event that is written only under a condition.
    condition: Option<Condition>,
    /// Ephemeral events numbered right before `seq` (same `relative` rule),
    /// published only when this write persists and skipped when it fails.
    announced: Vec<EphemeralEvent>,
}

/// Emit handle and ordering authority for one session.
///
/// Shared (via `Arc`) by every emitter of the session: the session actor, the
/// execution task, delegation and the scheduler.
pub struct SessionEventStream {
    shared: Arc<Shared>,
    writer: mpsc::UnboundedSender<WriterMsg>,
}

impl SessionEventStream {
    /// Create the stream for `session_id`, continuing after whatever the
    /// journal already holds, and start its writer task.
    ///
    /// Must be called inside a Tokio runtime.
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn new(
        session_id: &str,
        journal: Arc<dyn EventJournal>,
        fanout: Arc<EventFanout>,
    ) -> Arc<Self> {
        Self::open(session_id, journal, fanout, 0)
    }

    /// Create the stream for `session_id` and start its writer task. Does no
    /// I/O: the writer resolves the base as `max(floor, journal maximum)`,
    /// where `floor` is a retired stream's tip (ephemeral events consume
    /// numbers the journal never sees).
    ///
    /// Must be called inside a Tokio runtime.
    pub(crate) fn open(
        session_id: &str,
        journal: Arc<dyn EventJournal>,
        fanout: Arc<EventFanout>,
        floor: i64,
    ) -> Arc<Self> {
        let (base_tx, _) = watch::channel(None);
        let shared = Arc::new(Shared {
            session_id: session_id.to_string(),
            journal,
            fanout,
            state: Mutex::new(State {
                base: None,
                next_seq: 1,
                next_publish: 1,
                ready: BTreeMap::new(),
                failed: false,
            }),
            floor,
            base_tx,
            failed: AtomicBool::new(false),
            closed: AtomicBool::new(false),
            gate: tokio::sync::Mutex::new(()),
        });
        let (writer, rx) = mpsc::unbounded_channel();
        tokio::spawn(run_writer(shared.clone(), rx));
        Arc::new(Self { shared, writer })
    }

    /// A closed stream with no writer task, for a deleted session: every
    /// write fails without touching the journal and nothing is published.
    pub(crate) fn closed(
        session_id: &str,
        journal: Arc<dyn EventJournal>,
        fanout: Arc<EventFanout>,
    ) -> Arc<Self> {
        let (base_tx, _) = watch::channel(Some(0));
        let shared = Arc::new(Shared {
            session_id: session_id.to_string(),
            journal,
            fanout,
            state: Mutex::new(State {
                base: Some(0),
                next_seq: 1,
                next_publish: 1,
                ready: BTreeMap::new(),
                failed: true,
            }),
            floor: 0,
            base_tx,
            failed: AtomicBool::new(false),
            closed: AtomicBool::new(true),
            gate: tokio::sync::Mutex::new(()),
        });
        // The receiver is dropped: every enqueue fails at once.
        let (writer, _) = mpsc::unbounded_channel();
        Arc::new(Self { shared, writer })
    }

    /// True when the stream could not read the journal's highest number
    /// (`session-storage-reliability` / "A failed sequence read is not
    /// replaced by zero"). Such a stream emits nothing; open a new one.
    pub fn is_failed(&self) -> bool {
        self.shared.failed.load(AtomicOrdering::SeqCst)
    }

    /// Close the stream of a permanently deleted session: every later write
    /// fails without reaching the journal, and nothing more is published.
    ///
    /// Does not wait for a batch the writer is persisting; use
    /// [`Self::close_gated`] before deleting the session's journal.
    pub(crate) fn close(&self) {
        let mut state = self.shared.state.lock();
        self.shared.closed.store(true, AtomicOrdering::SeqCst);
        // As for a failed stream: no ephemeral event is held or published.
        // `shared.failed` stays unset: a closed stream is not replaced as a
        // failed one would be, so its later writers keep failing.
        state.failed = true;
        state.ready.clear();
    }

    /// [`Self::close`] once the batch the writer is persisting (if any) has
    /// been persisted and published. Every later batch writes nothing.
    pub(crate) async fn close_gated(&self) {
        let _gate = self.shared.gate.lock().await;
        self.close();
    }

    pub(crate) fn is_closed(&self) -> bool {
        self.shared.closed.load(AtomicOrdering::SeqCst)
    }

    /// The lowest number this stream may use: a retired stream's tip.
    pub(crate) fn floor(&self) -> i64 {
        self.shared.floor
    }

    /// The session this stream orders.
    pub fn session_id(&self) -> &str {
        &self.shared.session_id
    }

    /// Wait until the stream's base is resolved and return it.
    async fn resolved_base(&self) -> i64 {
        let mut rx = self.shared.base_tx.subscribe();
        let base = rx
            .wait_for(|base| base.is_some())
            .await
            .map(|base| base.unwrap_or(0));
        base.unwrap_or(0)
    }

    /// Like [`Self::tip`], but waits until the base is resolved so the value
    /// is absolute. Returns `0` (nothing to wait for) when the stream failed
    /// to open: its numbers stay relative and are never published.
    pub async fn resolved_tip(&self) -> i64 {
        self.resolved_base().await;
        if self.is_failed() {
            0
        } else if self.is_closed() {
            // Numbers assigned after the close are discarded, never
            // published: only what was published can be waited for.
            self.shared.state.lock().next_publish - 1
        } else {
            self.tip()
        }
    }

    /// Last `session_seq` assigned so far (`0` when nothing was emitted).
    ///
    /// Before the writer has resolved the base (immediately after the stream
    /// is created) the value counts events relative to that base; use
    /// [`Self::resolved_tip`] where an absolute number is needed.
    ///
    /// Everything up to and including this number is either published or
    /// queued ahead of any later publication, so a consumer that has handled
    /// this position has seen every event produced so far.
    pub fn tip(&self) -> i64 {
        self.shared.state.lock().next_seq - 1
    }

    /// Wait until every event emitted so far is persisted (durable) and
    /// published. Events emitted while waiting are not waited for.
    pub async fn flush(&self) {
        let (ack, done) = oneshot::channel();
        if self.writer.send(WriterMsg::Flush(ack)).is_ok() {
            let _ = done.await;
        }
    }

    /// True when every assigned number has been published or skipped. A
    /// failed stream never publishes and has nothing left to do, so it is
    /// idle once its queued writes have been answered (`flush`).
    pub(crate) fn is_idle(&self) -> bool {
        if self.is_failed() || self.is_closed() {
            return true;
        }
        let state = self.shared.state.lock();
        state.next_publish == state.next_seq
    }

    /// Highest number a later stream of this session must continue after:
    /// the tip, or the floor for a failed stream (its numbers were never
    /// resolved, persisted or published).
    pub(crate) fn retired_tip(&self) -> i64 {
        if self.is_failed() || self.shared.state.lock().base.is_none() {
            self.shared.floor
        } else {
            self.tip()
        }
    }

    /// Highest `session_seq` already published to the fanout (`0` when none).
    #[cfg(any(test, feature = "test-support"))]
    #[doc(hidden)]
    pub fn published_tip(&self) -> i64 {
        self.shared.state.lock().next_publish - 1
    }

    /// Emit without waiting: ephemeral events publish inline (or once earlier
    /// durable events are published); durable events are queued to the writer.
    pub fn emit(&self, kind: AgentEventKind) {
        match classify_durability(&kind) {
            Durability::Durable => {
                self.enqueue(kind, EventOrigin::Local, None, None, None, Vec::new());
            }
            Durability::Ephemeral => self.emit_ephemeral(kind),
        }
    }

    /// Emit a durable event and wait until it is persisted and published.
    pub async fn emit_persisted(&self, kind: AgentEventKind) -> SessionResult<DurableEvent> {
        self.emit_persisted_with(kind, EventOrigin::Local, None)
            .await
    }

    pub(crate) async fn emit_persisted_with(
        &self,
        kind: AgentEventKind,
        origin: EventOrigin,
        source_node: Option<String>,
    ) -> SessionResult<DurableEvent> {
        let (reply, receive) = oneshot::channel();
        self.enqueue(kind, origin, source_node, Some(reply), None, Vec::new());
        persisted(receive).await
    }

    /// End a delegation of this session with its terminal event `kind`: its
    /// status and the event are persisted together, in this stream's order,
    /// then the event is published. `None`, with nothing persisted or
    /// published, when the delegation is in none of the `from` statuses.
    ///
    /// The write is queued before this waits, so a caller cut off while
    /// waiting does not stop it.
    pub(crate) async fn end_delegation(
        &self,
        kind: AgentEventKind,
        from: &[DelegationStatus],
    ) -> SessionResult<Option<DurableEvent>> {
        let (reply, receive) = oneshot::channel();
        self.enqueue(
            kind,
            EventOrigin::Local,
            None,
            Some(reply),
            Some(Condition::DelegationIn(from.into())),
            Vec::new(),
        );
        answered(receive).await
    }

    /// Record a model selection: `kind` (a `provider_changed`) is persisted and
    /// published only if, when the writer reaches it, it names the session's
    /// current binding and is not a `repeat` of the last recorded selection.
    /// The future resolves to `None` when it was not.
    ///
    /// The write is queued before this returns; a caller that does not need
    /// the outcome drops the future.
    pub fn emit_selection(
        &self,
        kind: AgentEventKind,
        repeat: SelectionRepeat,
    ) -> impl Future<Output = SessionResult<Option<DurableEvent>>> + Send + use<> {
        let (reply, receive) = oneshot::channel();
        self.enqueue(
            kind,
            EventOrigin::Local,
            None,
            Some(reply),
            Some(Condition::NewSelection(repeat)),
            Vec::new(),
        );
        answered(receive)
    }

    /// Like [`Self::emit_persisted`], with ephemeral events that announce the
    /// durable one. They take the numbers right before it, so clients see them
    /// first, but are published only once the durable event is persisted; when
    /// its write fails they are never published.
    pub async fn emit_persisted_announced(
        &self,
        announced: Vec<AgentEventKind>,
        kind: AgentEventKind,
    ) -> SessionResult<DurableEvent> {
        let (reply, receive) = oneshot::channel();
        self.enqueue(kind, EventOrigin::Local, None, Some(reply), None, announced);
        persisted(receive).await
    }

    /// Publish an ephemeral event with the next sequence number.
    pub fn emit_ephemeral(&self, kind: AgentEventKind) {
        let _ = self.emit_ephemeral_numbered(kind);
    }

    /// Like [`Self::emit_ephemeral`], returning the assigned absolute
    /// `session_seq` so a prompt response can wait for the event
    /// (`with_event_tip`). Waits for the stream's base when it is not yet
    /// resolved. Returns `0` (nothing to wait for) when the stream failed to
    /// open: its events are never published.
    pub async fn emit_ephemeral_seq(&self, kind: AgentEventKind) -> i64 {
        let Some((seq, absolute)) = self.emit_ephemeral_numbered(kind) else {
            // Discarded (failed or closed stream): nothing to wait for.
            return 0;
        };
        if absolute {
            return seq;
        }
        let base = self.resolved_base().await;
        if self.is_failed() || self.is_closed() {
            0
        } else {
            seq + base
        }
    }

    /// Emits and returns `(seq, absolute)`; `seq` is relative to the base
    /// when `absolute` is false. `None` when the event was discarded because
    /// the stream failed or was closed.
    fn emit_ephemeral_numbered(&self, kind: AgentEventKind) -> Option<(i64, bool)> {
        let mut state = self.shared.state.lock();
        let absolute = state.base.is_some();
        let seq = state.next_seq;
        state.next_seq += 1;
        if state.failed {
            // A failed or closed stream never publishes: do not hold the event.
            return None;
        }
        let envelope = EventEnvelope::Ephemeral(EphemeralEvent {
            session_id: self.shared.session_id.clone(),
            session_seq: seq,
            timestamp: time::OffsetDateTime::now_utc().unix_timestamp(),
            origin: EventOrigin::Local,
            source_node: None,
            kind,
        });
        state.complete(
            seq,
            Slot::Publish(Box::new((envelope, None))),
            &self.shared.fanout,
        );
        Some((seq, absolute))
    }

    fn enqueue(
        &self,
        kind: AgentEventKind,
        origin: EventOrigin,
        source_node: Option<String>,
        reply: Option<Reply>,
        condition: Option<Condition>,
        announced: Vec<AgentEventKind>,
    ) {
        let parent = (origin == EventOrigin::Local && EventFanout::is_delegation_event(&kind))
            .then(tracing::Span::current);

        // Assign the numbers and enqueue under one lock so the writer queue is
        // in sequence order.
        let mut state = self.shared.state.lock();
        let relative = state.base.is_none();
        let timestamp = time::OffsetDateTime::now_utc().unix_timestamp();
        let announced: Vec<EphemeralEvent> = announced
            .into_iter()
            .map(|kind| {
                let seq = state.next_seq;
                state.next_seq += 1;
                EphemeralEvent {
                    session_id: self.shared.session_id.clone(),
                    session_seq: seq,
                    timestamp,
                    origin: EventOrigin::Local,
                    source_node: None,
                    kind,
                }
            })
            .collect();
        let seq = state.next_seq;
        state.next_seq += 1;
        let write = PendingWrite {
            seq,
            relative,
            event: NewDurableEvent {
                session_id: self.shared.session_id.clone(),
                origin,
                source_node,
                source_node_id: None,
                source_seq: None,
                session_seq: Some(seq),
                kind,
            },
            parent,
            reply,
            condition,
            announced,
        };
        if let Err(mpsc::error::SendError(WriterMsg::Write(write))) =
            self.writer.send(WriterMsg::Write(write))
        {
            // Writer task is gone: do not wedge later events behind this one.
            for event in &write.announced {
                state.complete(event.session_seq, Slot::Skip, &self.shared.fanout);
            }
            state.complete(seq, Slot::Skip, &self.shared.fanout);
            if let Some(reply) = write.reply {
                let message = if self.is_closed() {
                    format!("session {} was deleted", self.shared.session_id)
                } else {
                    "event writer is not running".into()
                };
                let _ = reply.send(Err(SessionError::Other(message)));
            }
        }
    }
}

/// What the writer answered.
async fn answered(
    receive: oneshot::Receiver<SessionResult<Option<DurableEvent>>>,
) -> SessionResult<Option<DurableEvent>> {
    receive.await.map_err(|_| {
        SessionError::Other("event writer stopped before persisting the event".into())
    })?
}

/// [`answered`] for a write that is always due.
async fn persisted(
    receive: oneshot::Receiver<SessionResult<Option<DurableEvent>>>,
) -> SessionResult<DurableEvent> {
    answered(receive)
        .await?
        .ok_or_else(|| SessionError::Other("the event was not persisted".into()))
}

/// Persists a batch in order, one result per event. The events before, between
/// and after the conditional ones (`conditions`: index in `events` and what
/// must hold) go in one transaction per run; each conditional event is a
/// transaction of its own.
async fn persist_batch(
    journal: &dyn EventJournal,
    events: &[NewDurableEvent],
    conditions: Vec<(usize, Condition)>,
) -> Vec<SessionResult<Option<DurableEvent>>> {
    async fn run(
        journal: &dyn EventJournal,
        events: &[NewDurableEvent],
        results: &mut Vec<SessionResult<Option<DurableEvent>>>,
    ) {
        if events.is_empty() {
            return;
        }
        let mut appended = journal.append_durable_batch(events).await.into_iter();
        results.extend(events.iter().map(|_| {
            appended
                .next()
                .unwrap_or_else(|| {
                    Err(SessionError::Other(
                        "journal returned fewer results than events".into(),
                    ))
                })
                .map(Some)
        }));
    }

    let mut results = Vec::with_capacity(events.len());
    let mut next = 0;
    for (index, condition) in conditions {
        run(journal, &events[next..index], &mut results).await;
        let event = &events[index];
        results.push(match condition {
            Condition::DelegationIn(from) => journal.append_delegation_end(event, &from).await,
            Condition::NewSelection(repeat) => journal.append_selection(event, repeat).await,
        });
        next = index + 1;
    }
    run(journal, &events[next..], &mut results).await;
    results
}

/// Error handed to the writes of a failed stream after the first, which gets
/// the original error. Keeps the message and the database error kind.
#[derive(Debug)]
struct StreamOpenFailed(String);

impl std::fmt::Display for StreamOpenFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for StreamOpenFailed {}

/// The journal's highest number could not be read: continuing from zero would
/// reuse numbers the journal already holds. Nothing is numbered, persisted or
/// published; every write is answered with the storage error until the stream
/// is dropped.
async fn fail_stream(
    shared: &Shared,
    mut rx: mpsc::UnboundedReceiver<WriterMsg>,
    err: SessionError,
) {
    log::error!(
        "cannot open the event stream of session {}: {err}",
        shared.session_id
    );
    {
        // Under the state lock, so no ephemeral emit can add a slot after
        // the held ones are dropped.
        let mut state = shared.state.lock();
        state.failed = true;
        state.ready.clear();
        shared.failed.store(true, AtomicOrdering::SeqCst);
    }
    // Wake tasks waiting for the base; the failed stream never publishes.
    shared.base_tx.send_replace(Some(shared.floor));

    let message = format!(
        "event stream of session {} could not read its highest event number: {err}",
        shared.session_id
    );
    let kind = match &err {
        SessionError::Database(db) => Some(db.kind()),
        _ => None,
    };
    let mut original = Some(err);
    while let Some(msg) = rx.recv().await {
        match msg {
            WriterMsg::Write(write) => {
                let error = original.take().unwrap_or_else(|| match kind {
                    Some(kind) => SessionError::Database(crate::session::error::DbError::new(
                        StreamOpenFailed(message.clone()),
                        kind,
                    )),
                    None => SessionError::Other(message.clone()),
                });
                if let Some(reply) = write.reply {
                    let _ = reply.send(Err(error));
                }
            }
            WriterMsg::Flush(ack) => {
                let _ = ack.send(());
            }
        }
    }
}

async fn run_writer(shared: Arc<Shared>, mut rx: mpsc::UnboundedReceiver<WriterMsg>) {
    // Resolve the base off the emitting threads, before anything is persisted
    // or published. Events queued meanwhile carry relative numbers.
    let base = match shared.journal.max_session_seq(&shared.session_id).await {
        Ok(highest) => highest.max(0).max(shared.floor),
        Err(err) => {
            fail_stream(&shared, rx, err).await;
            return;
        }
    };
    shared.state.lock().resolve(base, &shared.fanout);
    shared.base_tx.send_replace(Some(base));

    let mut queue: Vec<PendingWrite> = Vec::with_capacity(BATCH_LIMIT);
    let mut flushes: Vec<oneshot::Sender<()>> = Vec::new();
    while let Some(first) = rx.recv().await {
        let mut next = Some(first);
        while let Some(msg) = next.take() {
            match msg {
                WriterMsg::Write(mut write) => {
                    if write.relative {
                        write.seq += base;
                        write.event.session_seq = Some(write.seq);
                        for event in &mut write.announced {
                            event.session_seq += base;
                        }
                    }
                    queue.push(write);
                }
                WriterMsg::Flush(ack) => flushes.push(ack),
            }
            if queue.len() < BATCH_LIMIT {
                next = rx.try_recv().ok();
            }
        }
        if queue.is_empty() {
            for ack in flushes.drain(..) {
                let _ = ack.send(());
            }
            continue;
        }

        // Held through persistence and publication: a close waits for this
        // batch, and a batch after the close sees it below.
        let gate = shared.gate.lock().await;
        if shared.closed.load(AtomicOrdering::SeqCst) {
            drop(gate);
            // The session was deleted: write nothing that would recreate it.
            for write in queue.drain(..) {
                if let Some(reply) = write.reply {
                    let _ = reply.send(Err(SessionError::Other(format!(
                        "session {} was deleted",
                        shared.session_id
                    ))));
                }
            }
            for ack in flushes.drain(..) {
                let _ = ack.send(());
            }
            continue;
        }

        let mut events = Vec::with_capacity(queue.len());
        let mut pending = Vec::with_capacity(queue.len());
        let mut conditions = Vec::new();
        for write in queue.drain(..) {
            if let Some(condition) = write.condition {
                conditions.push((events.len(), condition));
            }
            events.push(write.event);
            pending.push((write.seq, write.parent, write.reply, write.announced));
        }

        let results = persist_batch(shared.journal.as_ref(), &events, conditions).await;

        let mut outcomes = Vec::with_capacity(pending.len());
        {
            let mut state = shared.state.lock();
            for ((seq, parent, reply, announced), result) in pending.into_iter().zip(results) {
                match result {
                    Ok(Some(persisted)) => {
                        for event in announced {
                            state.complete(
                                event.session_seq,
                                Slot::Publish(Box::new((EventEnvelope::Ephemeral(event), None))),
                                &shared.fanout,
                            );
                        }
                        // Only a caller awaiting the event needs its own copy;
                        // a fire-and-forget emit hands the event to the fanout.
                        let reply = reply.map(|reply| (reply, persisted.clone()));
                        state.complete(
                            seq,
                            Slot::Publish(Box::new((EventEnvelope::Durable(persisted), parent))),
                            &shared.fanout,
                        );
                        if let Some((reply, persisted)) = reply {
                            outcomes.push((reply, Ok(Some(persisted))));
                        }
                    }
                    Ok(None) => {
                        state.complete(seq, Slot::Skip, &shared.fanout);
                        if let Some(reply) = reply {
                            outcomes.push((reply, Ok(None)));
                        }
                    }
                    Err(err) => {
                        log::warn!(
                            "failed to persist durable event for session {}: {}",
                            shared.session_id,
                            err
                        );
                        for event in announced {
                            state.complete(event.session_seq, Slot::Skip, &shared.fanout);
                        }
                        state.complete(seq, Slot::Skip, &shared.fanout);
                        if let Some(reply) = reply {
                            outcomes.push((reply, Err(err)));
                        }
                    }
                }
            }
        }
        drop(gate);
        // Reply only after publication, so an awaited emit observes its event
        // on the fanout.
        for (reply, result) in outcomes {
            let _ = reply.send(result);
        }
        for ack in flushes.drain(..) {
            let _ = ack.send(());
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::backend::StorageBackend;
    use querymt_agent_sqlite::session::sqlite_storage::SqliteStorage;
    use std::sync::atomic::{AtomicBool, Ordering};

    async fn make_stream(session_id: &str) -> (Arc<SessionEventStream>, Arc<EventFanout>) {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let fanout = Arc::new(EventFanout::new());
        let stream = SessionEventStream::new(session_id, storage.event_journal(), fanout.clone());
        (stream, fanout)
    }

    fn delta(n: usize) -> AgentEventKind {
        AgentEventKind::AssistantContentDelta {
            content: "t".into(),
            message_id: n.to_string(),
        }
    }

    fn stored(n: usize) -> AgentEventKind {
        AgentEventKind::AssistantMessageStored {
            content: "x".into(),
            thinking: None,
            reasoning_parts: Vec::new(),
            message_id: Some(n.to_string()),
        }
    }

    fn message_id(envelope: &EventEnvelope) -> usize {
        match envelope.kind() {
            AgentEventKind::AssistantContentDelta { message_id, .. } => message_id.parse().unwrap(),
            AgentEventKind::AssistantMessageStored {
                message_id: Some(message_id),
                ..
            } => message_id.parse().unwrap(),
            other => panic!("unexpected event {other:?}"),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    #[expect(
        clippy::excessive_nesting,
        reason = "baseline debt; split, do not copy"
    )]
    async fn concurrent_emitters_get_strictly_increasing_numbers() {
        const THREADS: usize = 8;
        const PER_THREAD: usize = 100;
        let (stream, fanout) = make_stream("s-conc").await;
        let mut rx = fanout.subscribe();

        let mut handles = Vec::new();
        for t in 0..THREADS {
            let stream = stream.clone();
            handles.push(std::thread::spawn(move || {
                for i in 0..PER_THREAD {
                    // Alternate durable and ephemeral from every thread.
                    let n = t * PER_THREAD + i;
                    stream.emit(if i % 3 == 0 { stored(n) } else { delta(n) });
                }
            }));
        }
        for handle in handles {
            handle.join().unwrap();
        }

        let total = THREADS * PER_THREAD;
        assert_eq!(stream.tip(), total as i64);
        let mut seqs = Vec::with_capacity(total);
        while seqs.len() < total {
            let envelope = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
                .await
                .expect("timeout")
                .expect("recv");
            seqs.push(envelope.session_seq());
        }
        let expected: Vec<i64> = (1..=total as i64).collect();
        assert_eq!(seqs, expected, "fanout order must equal session_seq order");
    }

    /// Durable(1), ephemeral(2), ephemeral(3) emitted back to back reach the
    /// fanout in production order.
    async fn assert_ephemeral_waits_only_for_earlier_durable(
        stream: &SessionEventStream,
        fanout: &EventFanout,
    ) {
        let mut rx = fanout.subscribe();
        // durable(1), ephemeral(2), ephemeral(3) emitted back to back.
        stream.emit(stored(1));
        stream.emit(delta(2));
        stream.emit(delta(3));
        let mut order = Vec::new();
        for _ in 0..3 {
            let envelope = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv())
                .await
                .unwrap()
                .unwrap();
            order.push(message_id(&envelope));
        }
        assert_eq!(order, vec![1, 2, 3]);
    }

    #[tokio::test]
    async fn ephemeral_waits_only_for_earlier_durable() {
        let (stream, fanout) = make_stream("s-eph").await;
        assert_ephemeral_waits_only_for_earlier_durable(&stream, &fanout).await;
    }

    /// With no durable event pending, an ephemeral event is published before
    /// `emit` returns.
    async fn assert_ephemeral_without_pending_durable_publishes_inline(
        stream: &SessionEventStream,
        fanout: &EventFanout,
    ) {
        let mut rx = fanout.subscribe();
        // A new stream holds events until its writer resolves the base; inline
        // publication applies once it is resolved.
        stream.resolved_tip().await;
        stream.emit(delta(1));
        // try_recv: no await point between emit and receive.
        let envelope = rx.try_recv().expect("published inline");
        assert_eq!(envelope.session_seq(), 1);
    }

    #[tokio::test]
    async fn ephemeral_without_pending_durable_publishes_inline() {
        let (stream, fanout) = make_stream("s-inline").await;
        assert_ephemeral_without_pending_durable_publishes_inline(&stream, &fanout).await;
    }

    /// A durable event is published by the time its `emit_persisted` returns.
    async fn assert_emit_persisted_returns_after_publication(
        stream: &SessionEventStream,
        fanout: &EventFanout,
    ) {
        let mut rx = fanout.subscribe();
        let persisted = stream.emit_persisted(stored(1)).await.unwrap();
        assert_eq!(persisted.session_seq, 1);
        let envelope = rx.try_recv().expect("already published when awaited");
        assert_eq!(envelope.session_seq(), 1);
    }

    #[tokio::test]
    async fn emit_persisted_returns_after_publication() {
        let (stream, fanout) = make_stream("s-persisted").await;
        assert_emit_persisted_returns_after_publication(&stream, &fanout).await;
    }

    fn events_converted(storage: &SqliteStorage) -> (i64, i64) {
        let conn = storage.conn_for_test();
        let conn = conn.lock();
        let value = |key: &str| -> i64 {
            conn.query_row(
                "SELECT value FROM storage_maintenance WHERE key = ?1",
                [key],
                |row| row.get(0),
            )
            .unwrap()
        };
        (value("events_done"), value("events_target"))
    }

    /// Task 8.5: the latency assertions above hold while the background
    /// conversion of 10,000 unconverted events is running on the same
    /// connection (design D7: steps of at most 200 rows, 50 ms apart).
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn streaming_latency_holds_during_conversion() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("sessions.db");
        {
            // Events as the previous version stored them: plain text, below
            // the conversion target.
            let storage = SqliteStorage::connect_without_maintenance_task(path.clone())
                .await
                .unwrap();
            let conn = storage.conn_for_test();
            let mut conn = conn.lock();
            let tx = conn.transaction().unwrap();
            tx.execute(
                "INSERT INTO journal_sessions (public_id) VALUES ('s-converting')",
                [],
            )
            .unwrap();
            {
                let mut insert = tx
                    .prepare(
                        "INSERT INTO event_journal \
                         (session_ref, session_seq, timestamp, kind, event_id, payload_json) \
                         VALUES (1, ?1, 0, 'assistant_message_stored', randomblob(16), ?2)",
                    )
                    .unwrap();
                for n in 0..10_000i64 {
                    let payload = serde_json::to_string(&AgentEventKind::AssistantMessageStored {
                        content: format!("{n} {}", "unconverted ".repeat(200)),
                        thinking: None,
                        reasoning_parts: Vec::new(),
                        message_id: None,
                    })
                    .unwrap();
                    insert.execute(rusqlite::params![n + 1, payload]).unwrap();
                }
            }
            tx.execute_batch(
                "UPDATE storage_maintenance SET value = 0 WHERE key = 'events_done';
                 UPDATE storage_maintenance SET value = (SELECT MAX(stream_seq) FROM event_journal)
                     WHERE key = 'events_target';",
            )
            .unwrap();
            tx.commit().unwrap();
        }

        // Opening starts the background task.
        let storage = Arc::new(SqliteStorage::connect(path).await.unwrap());
        let (done, target) = events_converted(&storage);
        assert_eq!(target, 10_000);
        assert!(done < target, "conversion has not finished at the start");

        // The interval must contain at least one completed conversion step:
        // the rounds repeat (at least three) until the task's step counter
        // has moved, and the counter is read before `elapsed` is taken, so a
        // step that ends after the measurement cannot satisfy the check.
        let steps_before = storage.maintenance_task_steps();
        let started = std::time::Instant::now();
        let mut steps_during = steps_before;
        let mut n = 0;
        while n < 3 || steps_during == steps_before {
            assert!(n < 200, "no conversion step completed during the checks");
            let fanout = Arc::new(EventFanout::new());
            let stream = SessionEventStream::new(
                &format!("s-latency-{n}"),
                storage.event_journal(),
                fanout.clone(),
            );
            assert_ephemeral_waits_only_for_earlier_durable(&stream, &fanout).await;
            let fanout = Arc::new(EventFanout::new());
            let stream = SessionEventStream::new(
                &format!("s-inline-{n}"),
                storage.event_journal(),
                fanout.clone(),
            );
            assert_ephemeral_without_pending_durable_publishes_inline(&stream, &fanout).await;
            let fanout = Arc::new(EventFanout::new());
            let stream = SessionEventStream::new(
                &format!("s-persisted-{n}"),
                storage.event_journal(),
                fanout.clone(),
            );
            assert_emit_persisted_returns_after_publication(&stream, &fanout).await;
            steps_during = storage.maintenance_task_steps();
            n += 1;
        }
        let elapsed = started.elapsed();
        assert!(
            elapsed < std::time::Duration::from_secs(5),
            "latency checks took {elapsed:?} during conversion"
        );
        assert!(steps_during > steps_before, "conversion was running");

        // Conversion finishes and leaves the shared content consistent.
        let started = std::time::Instant::now();
        while events_converted(&storage).0 < target {
            assert!(
                started.elapsed() < std::time::Duration::from_secs(60),
                "conversion did not finish"
            );
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(
            storage.verify_content_store().await.unwrap(),
            Vec::<String>::new()
        );
    }

    /// A closed stream discards later events: they are not delivery tips,
    /// and a discarded absolute number is not treated as relative.
    #[tokio::test]
    async fn closed_stream_reports_no_discarded_tips() {
        let (stream, fanout) = make_stream("s-closed").await;
        let mut rx = fanout.subscribe();
        stream.emit_persisted(stored(1)).await.unwrap();
        assert_eq!(stream.resolved_tip().await, 1);
        stream.close_gated().await;

        assert_eq!(stream.emit_ephemeral_seq(delta(2)).await, 0);
        stream.emit(delta(3));
        assert!(stream.emit_persisted(stored(4)).await.is_err());
        assert_eq!(stream.resolved_tip().await, 1, "only the published event");
        assert!(!stream.is_failed(), "closed is not failed");

        assert_eq!(rx.recv().await.unwrap().session_seq(), 1);
        assert!(rx.try_recv().is_err(), "nothing published after the close");
    }

    /// A batch either persists before `close_gated` returns or writes
    /// nothing: after the close, nothing reaches the journal.
    #[tokio::test]
    async fn close_waits_for_the_batch_being_persisted() {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let fanout = Arc::new(EventFanout::new());
        let stream = SessionEventStream::new("s-gate", storage.event_journal(), fanout);
        stream.resolved_tip().await;
        for n in 0..50 {
            stream.emit(stored(n));
        }
        stream.close_gated().await;
        let persisted = storage
            .load_session_stream("s-gate", None, None)
            .await
            .unwrap()
            .len();
        stream.flush().await;
        assert_eq!(
            storage
                .load_session_stream("s-gate", None, None)
                .await
                .unwrap()
                .len(),
            persisted,
            "no batch was written after the close"
        );
    }

    /// The end of a delegation keeps its place among the other events, is
    /// written although its caller was cut off while waiting, and a second
    /// end writes and publishes nothing without holding up later events.
    #[tokio::test]
    async fn a_delegation_ends_once_in_order() {
        use crate::session::domain::Delegation;
        use crate::session::store::SessionStore as _;

        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let session = storage
            .create_session(None, None, None, None)
            .await
            .unwrap();
        let delegation = storage
            .create_delegation(Delegation {
                isolation: Default::default(),
                id: 0,
                public_id: String::new(),
                session_id: session.id,
                task_id: None,
                target_agent_id: "coder".into(),
                objective: "work".into(),
                objective_hash: Default::default(),
                context: None,
                constraints: None,
                expected_output: None,
                verification_spec: None,
                planning_summary: None,
                status: DelegationStatus::Running,
                retry_count: 0,
                created_at: time::OffsetDateTime::now_utc(),
                completed_at: None,
            })
            .await
            .unwrap();
        let id = delegation.public_id;
        let fanout = Arc::new(EventFanout::new());
        let mut events = fanout.subscribe();
        let stream =
            SessionEventStream::new(&session.public_id, storage.event_journal(), fanout.clone());
        let running = [DelegationStatus::Running];

        stream.emit(stored(1));
        {
            let completed = AgentEventKind::DelegationCompleted {
                delegation_id: id.clone(),
                result: Some("the result".into()),
            };
            let mut end = std::pin::pin!(stream.end_delegation(completed, &running));
            assert!(futures_util::poll!(end.as_mut()).is_pending());
        }
        let cancelled = AgentEventKind::DelegationCancelled {
            delegation_id: id.clone(),
            reason: None,
        };
        let lost = stream.end_delegation(cancelled, &running).await;
        assert!(lost.unwrap().is_none(), "the first end stands");
        stream.emit_persisted(stored(4)).await.unwrap();

        let published: Vec<_> = std::iter::from_fn(|| events.try_recv().ok())
            .map(|event| (event.session_seq(), event.kind().tag()))
            .collect();
        assert_eq!(
            published,
            [
                (1, "assistant_message_stored"),
                (2, "delegation_completed"),
                (4, "assistant_message_stored"),
            ]
        );
        let row = storage.get_delegation(&id).await.unwrap().unwrap();
        assert_eq!(row.status, DelegationStatus::Complete);
    }

    #[tokio::test]
    async fn stream_continues_after_existing_journal_events() {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let fanout = Arc::new(EventFanout::new());
        let first = SessionEventStream::new("s-resume", storage.event_journal(), fanout.clone());
        first.emit_persisted(stored(1)).await.unwrap();
        first.emit_persisted(stored(2)).await.unwrap();
        drop(first);

        let second = SessionEventStream::new("s-resume", storage.event_journal(), fanout);
        let persisted = second.emit_persisted(stored(3)).await.unwrap();
        assert_eq!(persisted.session_seq, 3);
    }

    #[tokio::test]
    async fn failed_write_does_not_block_later_events() {
        struct FailOnce {
            inner: Arc<dyn EventJournal>,
            failed: AtomicBool,
        }
        #[async_trait::async_trait]
        impl EventJournal for FailOnce {
            async fn append_durable(&self, event: &NewDurableEvent) -> SessionResult<DurableEvent> {
                if !self.failed.swap(true, Ordering::SeqCst) {
                    return Err(SessionError::Other("boom".into()));
                }
                self.inner.append_durable(event).await
            }
            async fn load_session_stream(
                &self,
                s: &str,
                a: Option<i64>,
                l: Option<usize>,
            ) -> SessionResult<Vec<DurableEvent>> {
                self.inner.load_session_stream(s, a, l).await
            }
            async fn load_global_stream(
                &self,
                a: Option<i64>,
                l: Option<usize>,
            ) -> SessionResult<Vec<DurableEvent>> {
                self.inner.load_global_stream(a, l).await
            }
            async fn delete_session_events_range(
                &self,
                s: &str,
                f: i64,
                b: Option<i64>,
            ) -> SessionResult<usize> {
                self.inner.delete_session_events_range(s, f, b).await
            }
            async fn append_durable_from_source(
                &self,
                e: &NewDurableEvent,
            ) -> SessionResult<Option<DurableEvent>> {
                self.inner.append_durable_from_source(e).await
            }
            async fn latest_source_seq(&self, s: &str, n: &str) -> SessionResult<Option<i64>> {
                self.inner.latest_source_seq(s, n).await
            }
            async fn remote_sync_cursor(&self, s: &str, n: &str) -> SessionResult<Option<i64>> {
                self.inner.remote_sync_cursor(s, n).await
            }
            async fn advance_remote_sync_cursor(
                &self,
                s: &str,
                n: &str,
                q: i64,
                c: bool,
            ) -> SessionResult<()> {
                self.inner.advance_remote_sync_cursor(s, n, q, c).await
            }
            async fn load_remote_session_stream(
                &self,
                s: &str,
                n: &str,
            ) -> SessionResult<Vec<DurableEvent>> {
                self.inner.load_remote_session_stream(s, n).await
            }
            async fn max_stream_seq(&self, s: &str) -> SessionResult<i64> {
                self.inner.max_stream_seq(s).await
            }
        }

        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let journal: Arc<dyn EventJournal> = Arc::new(FailOnce {
            inner: storage.event_journal(),
            failed: AtomicBool::new(false),
        });
        let fanout = Arc::new(EventFanout::new());
        let mut rx = fanout.subscribe();
        let stream = SessionEventStream::new("s-fail", journal, fanout);

        // The announcement of a failed write (seq 1) is never published.
        let first = stream
            .emit_persisted_announced(vec![delta(0)], stored(1))
            .await;
        assert!(first.is_err());
        stream.emit(delta(2));
        // A persisted write publishes its announcement right before it.
        let second = stream
            .emit_persisted_announced(vec![delta(5)], stored(3))
            .await
            .unwrap();
        assert_eq!(second.session_seq, 5);

        let mut seen = Vec::new();
        for _ in 0..3 {
            let envelope = rx.recv().await.unwrap();
            seen.push((envelope.session_seq(), message_id(&envelope)));
        }
        assert_eq!(seen, vec![(3, 2), (4, 5), (5, 3)]);
        assert!(rx.try_recv().is_err(), "nothing else is published");
        assert!(stream.is_idle());
    }

    /// Journal double whose first read of the highest number fails.
    struct FailFirstMax {
        inner: Arc<dyn EventJournal>,
        failed: AtomicBool,
    }

    #[async_trait::async_trait]
    impl EventJournal for FailFirstMax {
        async fn append_durable(&self, event: &NewDurableEvent) -> SessionResult<DurableEvent> {
            self.inner.append_durable(event).await
        }
        async fn max_session_seq(&self, s: &str) -> SessionResult<i64> {
            if !self.failed.swap(true, Ordering::SeqCst) {
                return Err(SessionError::Database(crate::session::error::DbError::new(
                    std::io::Error::other("disk I/O error"),
                    crate::session::error::DbErrorKind::Other,
                )));
            }
            self.inner.max_session_seq(s).await
        }
        async fn load_session_stream(
            &self,
            s: &str,
            a: Option<i64>,
            l: Option<usize>,
        ) -> SessionResult<Vec<DurableEvent>> {
            self.inner.load_session_stream(s, a, l).await
        }
        async fn load_global_stream(
            &self,
            a: Option<i64>,
            l: Option<usize>,
        ) -> SessionResult<Vec<DurableEvent>> {
            self.inner.load_global_stream(a, l).await
        }
        async fn delete_session_events_range(
            &self,
            s: &str,
            f: i64,
            b: Option<i64>,
        ) -> SessionResult<usize> {
            self.inner.delete_session_events_range(s, f, b).await
        }
        async fn append_durable_from_source(
            &self,
            e: &NewDurableEvent,
        ) -> SessionResult<Option<DurableEvent>> {
            self.inner.append_durable_from_source(e).await
        }
        async fn latest_source_seq(&self, s: &str, n: &str) -> SessionResult<Option<i64>> {
            self.inner.latest_source_seq(s, n).await
        }
        async fn remote_sync_cursor(&self, s: &str, n: &str) -> SessionResult<Option<i64>> {
            self.inner.remote_sync_cursor(s, n).await
        }
        async fn advance_remote_sync_cursor(
            &self,
            s: &str,
            n: &str,
            q: i64,
            c: bool,
        ) -> SessionResult<()> {
            self.inner.advance_remote_sync_cursor(s, n, q, c).await
        }
        async fn load_remote_session_stream(
            &self,
            s: &str,
            n: &str,
        ) -> SessionResult<Vec<DurableEvent>> {
            self.inner.load_remote_session_stream(s, n).await
        }
        async fn max_stream_seq(&self, s: &str) -> SessionResult<i64> {
            self.inner.max_stream_seq(s).await
        }
    }

    /// A session with three stored events (numbers 1 to 3) and a journal whose
    /// first read of the highest number fails.
    async fn failing_max_setup() -> (Arc<SqliteStorage>, Arc<dyn EventJournal>) {
        let storage = Arc::new(SqliteStorage::connect(":memory:".into()).await.unwrap());
        let seed = SessionEventStream::new(
            "s-open",
            storage.event_journal(),
            Arc::new(EventFanout::new()),
        );
        for n in 1..=3 {
            seed.emit_persisted(stored(n)).await.unwrap();
        }
        let journal: Arc<dyn EventJournal> = Arc::new(FailFirstMax {
            inner: storage.event_journal(),
            failed: AtomicBool::new(false),
        });
        (storage, journal)
    }

    #[tokio::test]
    async fn stream_open_fails_when_the_highest_number_cannot_be_read() {
        let (storage, journal) = failing_max_setup().await;
        let fanout = Arc::new(EventFanout::new());
        let mut rx = fanout.subscribe();
        let stream = SessionEventStream::new("s-open", journal, fanout);

        let err = stream.emit_persisted(stored(4)).await.unwrap_err();
        assert!(
            matches!(err, SessionError::Database(_)),
            "the storage error is returned, got {err:?}"
        );
        assert!(err.to_string().contains("disk I/O error"), "{err}");
        assert!(stream.is_failed());
        // Nothing is numbered, stored or published by the failed stream.
        stream.flush().await;
        assert!(rx.try_recv().is_err(), "no event is emitted");
        let stored_events = storage
            .event_journal()
            .load_session_stream("s-open", None, None)
            .await
            .unwrap();
        assert_eq!(
            stored_events
                .iter()
                .map(|e| e.session_seq)
                .collect::<Vec<_>>(),
            vec![1, 2, 3]
        );
        // Later writes on the same failed stream fail too, still as database errors.
        let again = stream.emit_persisted(stored(5)).await.unwrap_err();
        assert!(matches!(again, SessionError::Database(_)), "{again:?}");
    }

    #[tokio::test]
    async fn stream_opens_normally_after_the_failure_clears() {
        let (_storage, journal) = failing_max_setup().await;
        let failed =
            SessionEventStream::new("s-open", journal.clone(), Arc::new(EventFanout::new()));
        assert!(failed.emit_persisted(stored(4)).await.is_err());

        let fanout = Arc::new(EventFanout::new());
        let mut rx = fanout.subscribe();
        let reopened = SessionEventStream::new("s-open", journal, fanout);
        let event = reopened.emit_persisted(stored(4)).await.unwrap();
        assert_eq!(event.session_seq, 4, "first event is numbered N + 1");
        assert_eq!(rx.recv().await.unwrap().session_seq(), 4);
    }

    /// A prompt response must not wait for an ephemeral event that a failed
    /// stream never publishes.
    #[tokio::test]
    async fn failed_stream_reports_no_ephemeral_tip() {
        let (_storage, journal) = failing_max_setup().await;
        let stream = SessionEventStream::new("s-open", journal, Arc::new(EventFanout::new()));
        let tip = tokio::time::timeout(
            std::time::Duration::from_secs(5),
            stream.emit_ephemeral_seq(delta(1)),
        )
        .await
        .expect("the tip is returned once the open has failed");
        assert!(stream.is_failed());
        assert_eq!(tip, 0, "no tip to wait for on a failed stream");
        // The run's tip (`with_event_tip` in the prompt reply) is not a
        // relative number that is never published either.
        stream.emit(stored(4));
        stream.flush().await;
        assert_eq!(stream.resolved_tip().await, 0);
    }

    /// Ephemeral events emitted before or after the open failed are dropped,
    /// not held forever for a publication that never comes.
    #[tokio::test]
    async fn failed_stream_holds_no_ephemeral_events() {
        let (_storage, journal) = failing_max_setup().await;
        let fanout = Arc::new(EventFanout::new());
        let mut rx = fanout.subscribe();
        let stream = SessionEventStream::new("s-open", journal, fanout);
        stream.emit_ephemeral(delta(1));
        stream.flush().await;
        assert!(stream.is_failed());
        assert!(
            stream.shared.state.lock().ready.is_empty(),
            "slots held before the failure are dropped"
        );
        for n in 0..10 {
            stream.emit_ephemeral(delta(n));
        }
        assert!(
            stream.shared.state.lock().ready.is_empty(),
            "later ephemeral events are not held"
        );
        assert!(rx.try_recv().is_err(), "nothing is published");
    }

    /// The sink replaces a failed stream on the next ordinary use, without a
    /// retirement, once the read succeeds again.
    #[tokio::test]
    async fn sink_replaces_a_failed_stream_on_next_use() {
        let (_storage, journal) = failing_max_setup().await;
        let sink = crate::event_sink::EventSink::new(journal, Arc::new(EventFanout::new()));
        let failed = sink.session_stream("s-open");
        assert!(failed.emit_persisted(stored(4)).await.is_err());

        let next = sink.session_stream("s-open");
        assert!(
            !Arc::ptr_eq(&failed, &next),
            "the failed stream is replaced"
        );
        let event = next.emit_persisted(stored(4)).await.unwrap();
        assert_eq!(event.session_seq, 4, "numbering continues after N");
        assert!(Arc::ptr_eq(&next, &sink.session_stream("s-open")));
        assert_eq!(sink.session_stream_count(), 1);
    }

    /// A failed stream is released when its session retires, and the next
    /// stream continues after the journal's highest number.
    #[tokio::test]
    async fn failed_stream_is_retired_and_replaced() {
        let (_storage, journal) = failing_max_setup().await;
        let sink = crate::event_sink::EventSink::new(journal, Arc::new(EventFanout::new()));
        let failed = sink.session_stream("s-open");
        assert!(failed.emit_persisted(stored(4)).await.is_err());
        failed.emit(stored(5));
        drop(failed);

        assert!(
            sink.retire_session_stream("s-open").await,
            "the failed stream is released"
        );
        assert_eq!(sink.session_stream_count(), 0);

        let event = sink
            .session_stream("s-open")
            .emit_persisted(stored(4))
            .await
            .unwrap();
        assert_eq!(event.session_seq, 4, "numbering continues after N");
    }

    // ── Page cost of the reference model step: today's writer against a
    // grouped write (`reduce-journal-write-amplification`, design D6) ──

    use querymt::chat::ChatRole;
    use querymt_agent_core::accounting::samples::{sample_settlement, sample_start};
    use querymt_agent_core::events::ExecutionMetrics;
    use querymt_agent_core::model::{AgentMessage, MessagePart};
    use querymt_agent_sqlite::test_support::{WalStats, read_wal};
    use std::path::PathBuf;

    /// The nine durable events of the reference model step, in production
    /// order (design D6): attempt start, request start, attempt settlement,
    /// request end, stored message, then two tool calls with a start and an
    /// end each.
    struct ReferenceStep {
        attempt_started: AgentEventKind,
        request_start: AgentEventKind,
        attempt_settled: AgentEventKind,
        request_end: AgentEventKind,
        assistant_stored: AgentEventKind,
        call_start: [AgentEventKind; 2],
        call_end: [AgentEventKind; 2],
    }

    impl ReferenceStep {
        fn new() -> Self {
            let call_start = |n: usize| AgentEventKind::ToolCallStart {
                tool_call_id: format!("call-{n}"),
                tool_name: "read_tool".into(),
                arguments: format!("{{\"path\":\"src/file_{n}.rs\"}}"),
            };
            let call_end = |n: usize| AgentEventKind::ToolCallEnd {
                tool_call_id: format!("call-{n}"),
                tool_name: "read_tool".into(),
                is_error: false,
                result: format!("contents of file {n}"),
                image_preview: None,
            };
            Self {
                attempt_started: AgentEventKind::LlmAttemptStarted {
                    start: sample_start(),
                },
                request_start: AgentEventKind::LlmRequestStart { message_count: 3 },
                attempt_settled: AgentEventKind::LlmAttemptSettled {
                    settlement: sample_settlement(),
                },
                request_end: AgentEventKind::LlmRequestEnd {
                    usage: None,
                    tool_calls: 2,
                    finish_reason: None,
                    cost_usd: Some(0.01),
                    cumulative_cost_usd: Some(0.01),
                    context_tokens: 1000,
                    metrics: ExecutionMetrics { steps: 1, turns: 1 },
                    accounting: None,
                    prefix_change: None,
                    idle_secs: None,
                },
                assistant_stored: stored(1),
                call_start: [call_start(1), call_start(2)],
                call_end: [call_end(1), call_end(2)],
            }
        }

        /// The six events that are not awaited and follow the request end,
        /// in production order.
        fn tail(&self) -> Vec<AgentEventKind> {
            vec![
                self.request_end.clone(),
                self.assistant_stored.clone(),
                self.call_start[0].clone(),
                self.call_end[0].clone(),
                self.call_start[1].clone(),
                self.call_end[1].clone(),
            ]
        }
    }

    fn step_message(session_id: &str, id: &str, role: ChatRole, texts: &[&str]) -> AgentMessage {
        let mut message = AgentMessage::new(session_id.to_string(), role);
        message.id = id.into();
        for text in texts {
            message.parts.push(MessagePart::Text {
                content: (*text).into(),
            });
        }
        message
    }

    fn assistant_message(session_id: &str) -> AgentMessage {
        step_message(
            session_id,
            "assistant-1",
            ChatRole::Assistant,
            &["I will read both files."],
        )
    }

    fn results_message(session_id: &str) -> AgentMessage {
        step_message(
            session_id,
            "results-1",
            ChatRole::User,
            &["contents of file 1", "contents of file 2"],
        )
    }

    /// A fresh database file in `dir` with one session, auto-checkpoint off
    /// and an empty log: what the log holds afterwards is the step alone.
    ///
    /// The background maintenance task is not started; its work is run to
    /// completion here instead, before the log is emptied. A fresh database
    /// has free pages left by the migrations, so the task's first step runs
    /// an incremental vacuum and a `PASSIVE` checkpoint. When a loaded machine
    /// delays that step into the middle of a run, the next write restarts the
    /// log and the commits before it no longer count (3 of 6 instead of 6).
    async fn reference_database(
        dir: &std::path::Path,
        name: &str,
    ) -> (Arc<SqliteStorage>, PathBuf, String) {
        let path = dir.join(name);
        let storage = Arc::new(
            SqliteStorage::connect_without_maintenance_task(path.clone())
                .await
                .unwrap(),
        );
        storage.run_maintenance_to_completion().await.unwrap();
        let session_id = storage
            .session_store()
            .create_session(None, None, None, None)
            .await
            .unwrap()
            .public_id;
        {
            let conn = storage.conn_for_test();
            let conn = conn.lock();
            conn.execute_batch("PRAGMA wal_autocheckpoint = 0").unwrap();
            conn.query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))
                .unwrap();
        }
        assert_eq!(
            read_wal(&path).unwrap(),
            WalStats::default(),
            "the log is empty before the step"
        );
        (storage, path, session_id)
    }

    fn new_event(session_id: &str, seq: i64, kind: AgentEventKind) -> NewDurableEvent {
        NewDurableEvent {
            session_seq: Some(seq),
            session_id: session_id.to_string(),
            origin: EventOrigin::Local,
            source_node: None,
            source_node_id: None,
            source_seq: None,
            kind,
        }
    }

    /// Run A: today's writer. The driver lets the writer commit wherever the
    /// reference step awaits something and leaves the two unchecked gaps
    /// (stored message to first start, first end to second start) back to
    /// back, which favours today's writer.
    async fn run_reference_step_today(storage: &Arc<SqliteStorage>, session_id: &str) {
        let step = ReferenceStep::new();
        let store = storage.session_store();
        let stream = SessionEventStream::new(
            session_id,
            storage.event_journal(),
            Arc::new(EventFanout::new()),
        );
        stream
            .emit_persisted(step.attempt_started.clone())
            .await
            .unwrap();
        stream.emit(step.request_start.clone());
        stream.flush().await;
        stream
            .emit_persisted(step.attempt_settled.clone())
            .await
            .unwrap();
        stream.emit(step.request_end.clone());
        stream.flush().await;
        store
            .add_message(session_id, assistant_message(session_id))
            .await
            .unwrap();
        stream.emit(step.assistant_stored.clone());
        stream.emit(step.call_start[0].clone());
        stream.flush().await;
        stream.emit(step.call_end[0].clone());
        stream.emit(step.call_start[1].clone());
        stream.flush().await;
        stream.emit(step.call_end[1].clone());
        stream.flush().await;
        store
            .add_message(session_id, results_message(session_id))
            .await
            .unwrap();
    }

    /// Run B: the same rows as the six commits of design D6.
    async fn run_reference_step_grouped(storage: &Arc<SqliteStorage>, session_id: &str) {
        let step = ReferenceStep::new();
        let store = storage.session_store();
        let journal = storage.event_journal();
        journal
            .append_durable(&new_event(session_id, 1, step.attempt_started.clone()))
            .await
            .unwrap();
        journal
            .append_durable(&new_event(session_id, 2, step.request_start.clone()))
            .await
            .unwrap();
        journal
            .append_durable(&new_event(session_id, 3, step.attempt_settled.clone()))
            .await
            .unwrap();
        store
            .add_message(session_id, assistant_message(session_id))
            .await
            .unwrap();
        store
            .add_message(session_id, results_message(session_id))
            .await
            .unwrap();
        let tail: Vec<NewDurableEvent> = step
            .tail()
            .into_iter()
            .enumerate()
            .map(|(i, kind)| new_event(session_id, 4 + i as i64, kind))
            .collect();
        for result in journal.append_durable_batch(&tail).await {
            result.unwrap();
        }
    }

    async fn assert_step_rows(storage: &SqliteStorage, session_id: &str) {
        let events = storage
            .event_journal()
            .load_session_stream(session_id, None, None)
            .await
            .unwrap();
        let seqs: Vec<i64> = events.iter().map(|event| event.session_seq).collect();
        assert_eq!(seqs, (1..=9).collect::<Vec<i64>>(), "nine events in order");
        let messages = storage
            .session_store()
            .get_history(session_id)
            .await
            .unwrap();
        assert_eq!(messages.len(), 2, "two stored messages");
    }

    /// Compares the log pages that today's writer takes for the reference
    /// step (run A) with a grouped write of the same rows in six commits
    /// (run B), and asserts that B takes at most 80% of A. It measures the
    /// writer as it is: no grouped writer exists. It is the evidence behind
    /// design D6 for the user's decision not to build grouping.
    #[tokio::test]
    async fn reference_step_pages_grouped_vs_today() {
        let dir = tempfile::tempdir().unwrap();

        let (storage_a, path_a, session_a) = reference_database(dir.path(), "today.db").await;
        run_reference_step_today(&storage_a, &session_a).await;
        assert_step_rows(&storage_a, &session_a).await;
        let a = read_wal(&path_a).unwrap();

        let (storage_b, path_b, session_b) = reference_database(dir.path(), "grouped.db").await;
        run_reference_step_grouped(&storage_b, &session_b).await;
        assert_step_rows(&storage_b, &session_b).await;
        let b = read_wal(&path_b).unwrap();

        let ratio = b.pages as f64 / a.pages as f64;
        eprintln!(
            "reference step, log: run A (today) {} commits, {} pages, {} distinct; \
             run B (grouped) {} commits, {} pages, {} distinct; B/A pages {:.3}",
            a.commits,
            a.pages,
            a.distinct_pages.len(),
            b.commits,
            b.pages,
            b.distinct_pages.len(),
            ratio,
        );
        assert_eq!(a.commits, 9, "today's writer takes 9 commits");
        assert_eq!(b.commits, 6, "the grouped step takes 6 commits");
        assert!(
            b.pages * 10 <= a.pages * 8,
            "grouped writes {} pages, today's writer {}: {:.1}% is above 80%",
            b.pages,
            a.pages,
            ratio * 100.0
        );
    }

    /// A selection that is not due takes its number but publishes nothing, and
    /// does not hold back the events around it.
    #[tokio::test]
    async fn a_repeated_selection_is_skipped_in_order() {
        let (stream, fanout) = make_stream("s1").await;
        let mut live = fanout.subscribe();
        let selection = || AgentEventKind::ProviderChanged {
            provider: "mock".into(),
            model: "m".into(),
            config_id: 1,
            context_limit: Some(8),
            provider_node_id: None,
            model_id: None,
            compact_at: None,
        };
        stream.emit(stored(0));
        drop(stream.emit_selection(selection(), SelectionRepeat::SameEvent));
        let repeat = stream.emit_selection(selection(), SelectionRepeat::SameEvent);
        stream.emit(stored(1));
        assert!(repeat.await.unwrap().is_none());
        stream.flush().await;

        let mut seqs = Vec::new();
        while let Ok(envelope) = live.try_recv() {
            seqs.push(envelope.session_seq());
        }
        assert_eq!(seqs, [1, 2, 4]);
    }
}
