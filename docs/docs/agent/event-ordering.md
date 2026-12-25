# QueryMT Agent - Session Event Ordering

A session's events reach clients in the order the session produced them, and a `session/prompt` response is sent only after the requesting connection has delivered the updates the prompt produced. This page describes the guarantees, how they work, and what to do when upgrading.

## Guarantees

- **Production-order delivery.** Every attached connection (WebSocket, stdio, relayed remote sessions) receives a session's durable and ephemeral events in the order the session produced them, including events produced concurrently within one session.
- **Replay matches live order.** `session/load` replays durable events in the same order they were delivered live.
- **Prompt response follows its updates.** For local and remote-hosted sessions, the `session/prompt` response is sent after every `session/update` the prompt produced on the requesting connection. A slow second connection never delays the response to the requesting one.
- **Bounded wait.** A response is never withheld indefinitely. If delivery is lost (relay disconnect, connection close, lag that cannot be fully recovered, or the 30 second safety limit) the response is sent and a warning is logged that ordering could not be guaranteed.
- **Lossless durable delivery.** A connection that falls behind the live buffer, or sees a gap in the sequence, recovers the missed durable events from the journal and keeps receiving later events. For remote-hosted sessions, the host's forwarder also tells the attached node when it fell behind, so a loss at the end of a burst is recovered without waiting for a later event. Ephemeral streaming deltas missed while lagging are not recoverable; the recovered durable event (for example the stored assistant message) supersedes them.

Ordering across different sessions (including a parent and its delegated child) is not guaranteed.

## `session_seq`

Each session numbers its events at the point of production with a strictly increasing `session_seq`. Durable and ephemeral events share one counter, so streaming deltas are ordered relative to durable events without waiting for storage.

| Field | Meaning |
|---|---|
| `session_seq` | Per-session production order, assigned by the producer. Identifies an event in the journal, in live delivery and on every node that relays the session. `0` means unsequenced (older payloads and connection annotations). |
| `stream_seq` | Insert-order cursor of the journal, used by global-stream consumers and by remote dedup and backfill. |

Relayed events keep the host's `session_seq` on the attached node, so one cursor describes a session wherever it is observed.

## How it works

1. `SessionEventStream` (one per session) assigns `session_seq` synchronously when an event is emitted.
2. Durable events go through one ordered writer per session, persisted in batches (up to 64 events per transaction) and published only after they are persisted.
3. Ephemeral events publish immediately, unless an earlier durable event is still being persisted; they wait only for events with a lower `session_seq`, never for later ones.
4. Each connection tracks, per session, the highest `session_seq` it has delivered. The prompt reply carries `event_tip` (the last `session_seq` of the run, in `_meta.querymt.eventTip` between nodes). The transport holds the response until the connection has delivered `event_tip`, then strips the internal field before answering the client. A reply without a tip (an older node) is sent immediately.

## Storage

- The event journal gains `session_seq` and a unique index on `(session_id, session_seq)` that covers locally produced rows only. Relayed rows keep the host's numbers, which are a separate sequence deduplicated by source identity, so they never collide with local numbering. Migration `0024_event_journal_session_seq` backfills locally produced rows from their existing order. Relayed legacy rows stay unnumbered, and replay falls back to the previous order for them.
- Pages served to other nodes (backfill and gap recovery) are read in raw journal insert order (`stream_seq`), which the receiving node uses as its cursor.
- File databases now run in WAL mode with `synchronous=NORMAL`. This keeps streaming latency low while batching durable writes. After a power loss the most recent commits can be lost, but the database cannot be corrupted. In-memory databases are unchanged.

## What the journal holds

- **Snapshot events are live-only.** `snapshot_start` and `snapshot_end` of a tool call are ephemeral: attached connections receive them in production order (`snapshot_start` before the call's `tool_call_end`, `snapshot_end` after it), and they are not stored, so `session/load` does not replay them. Undo and redo read the snapshot records in message history, which are stored as before. Journals written earlier still hold these events and load, replay and export unchanged.
- **No per-call progress records.** The start of a tool call and the receipt of a model response no longer produce a `progress_recorded` event or a progress entry; `tool_call_start` and `llm_request_end` are the records. Progress of other kinds is recorded as before.
- **Model selection.** A load stores `provider_changed` only when the session's provider, model, configuration or provider node differs from its most recent `provider_changed`. A client that loads a session still learns the current model, and the context limit recorded with the most recent `provider_changed`, from the replayed history and the load summary. A run announces the context window its provider reports, before its first model request, only when it differs from the one recorded by the session's most recent `provider_changed` (or the selection differs from it, or there is none); a run with an unchanged window stores no event. Both are stored only while the selection is still the session's: a model switch that commits first is never followed by the selection it replaced. A provider-reported window (for example llama.cpp's fitted size) is not replaced by the catalog value on load. Journals written before this change may repeat the event; replay handles them as before.

## Accounting records

LLM attempt accounting reuses this journal. `llm_attempt_started` is appended through the awaited per-session stream before a provider call is dispatched, and `llm_attempt_settled` is appended once usage is known, before derived events such as `llm_request_end`. Both are durable. No accounting tables or migration are involved; the in-memory totals are rebuilt from these events.

- A start with no settlement is reported as unresolved. It does not prove a charge happened and does not mean the cost was zero.
- If a record cannot be written, no further paid request is dispatched.
- Because file databases use `synchronous=NORMAL`, the most recent commits can be lost after a power loss. Accounting is a supported token-cost estimate, not an invoice, and cannot promise exact billing after an unobservable crash.
- Do not run an older binary against a journal containing these event kinds. Roll back by restoring a preserved pre-upgrade database copy with the matching binary.

See the module documentation of `crates/agent-services/src/accounting.rs` for identity, retry, pricing-snapshot and uncertainty semantics.

### Retention, forks and historical coverage

- **Rewind and pruning keep spend.** Removing the tail of a conversation (undo followed by a new prompt) deletes conversation events but never `llm_attempt_started` / `llm_attempt_settled` records, nor `provider_changed` (undo does not revert the model selection, so the run after a rewind compares its window with the selection still in force), so a session keeps the cost of turns that no longer appear in its history. Retained records keep their sequence numbers; the gaps are valid. Deleting the whole session is the only operation that removes its accounting.
- **Forks start their own spend scope.** A fork copies conversation messages only. It does not copy attempt records or `llm_request_end` events, so inherited assistant messages create no fork charges, the source keeps its own spend, and new generation in the fork records attempts under the fork's session id. A delegated child is likewise separate and is not charged to the parent's budget.
- **Older sessions are reported as incomplete, not repriced.** A retained `llm_request_end` with no `accounting` field was written before attempt records existed. It is counted as unaccounted local generation: its recorded cost is not trusted, no current rate is applied to it, and the session reports `unaccounted_history` instead of a complete total. New spend recorded on such a session is still known and additive, but the lifetime total stays unavailable. Empty sessions, and forks that contain only inherited history, report no uncertainty.
- Reported spend can only be increased by new attempt records. There is no supported way to remove or edit an incurred charge, and none of the above requires rewriting an existing database.
- Rollback: restore a preserved copy of the pre-upgrade database together with the matching binary. Do not delete accounting events to make an older binary load a journal.

## Upgrade notes

- **All mesh nodes must be upgraded together.** The prompt reply and relayed events carry `session_seq` and `event_tip`. A node that does not send `event_tip` is treated as "no watermark" (the response is sent immediately), which is the only compatibility allowance; ordering across mixed versions is not guaranteed.
- **Downgrade requires restoring a backup.** An older binary ignores `session_seq` and assigns journal order itself, so roll back by restoring the pre-migration database together with the previous binary.
- The ACP `PromptResponse` is unchanged for clients: the internal `event_tip` is removed before the response is sent.
