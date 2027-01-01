---
id: pilot-sessions
title: Session storage and history
description: Session persistence traits, the SQLite backend, the three compaction layers, run leases and session location.
tags: sessions, storage, sqlite, compaction, pruning, leases
knowledge_paths: ["crates/agent-core/src/session/**", "crates/agent-kernel/src/session/**", "crates/agent-services/src/session/**", "crates/agent-sqlite/src/session/**"]
knowledge_sources: ["crates/agent-services/src/session/run_lease.rs", "crates/agent-core/src/session/storage_backend.rs", "crates/agent-services/src/session/pruning.rs", "crates/agent-core/src/session/location.rs", "crates/agent-kernel/src/session/provider.rs"]
---

# Session storage and history

## Storage traits

`StorageBackend` (`crates/agent-core/src/session/storage_backend.rs`, re-exported from `backend.rs`)
separates the command side from the query side: `session_store()` (messages, model configuration,
undo; `SessionStore` in `crates/agent-core/src/session/session_store.rs`, re-exported by `store.rs`),
`event_journal()` (durable events, `EventJournal` in `event_journal.rs`) and an optional
`view_store()` (projections for observability views, `ViewStore` in `view_store.rs`, projection
types in `crates/agent-core/src/session/projection.rs`). Optional extras default to `None`:
`schedule_repository()`, `knowledge_store()` and the dotagents task-state and automation
repositories. Every query of a database-backed store must be scoped by
session ID so one session never reads another's data. Last-turn previews use
`EventJournal::preview_tail`: the SQLite read bounds the event count and payload bytes,
includes the active undo target, and `last_turn_preview` discards the result if the history
epoch changes.

`SqliteStorage` (`crates/agent-sqlite/src/session/sqlite_storage/`) implements all three: `session_store.rs`,
`view_store.rs`, `event_journal.rs`, with schema migrations in `migrations.rs`. The domain
entities (tasks, intents, decisions, progress, artifacts, delegations) are defined in
`crates/agent-protocol-types/src/session/domain.rs` (re-exported as `agent_core::session::domain`),
schedules in `crates/agent-core/src/session/domain_schedule.rs`, and they are persisted by the
`crates/agent-sqlite/src/session/repo_*.rs` repositories.

### Content store, journal keys and maintenance

The SQLite backend stores long text once. `content_store.rs` moves strings of 256 bytes or more
(`SHARE_MIN_BYTES`; 1,024 bytes, `SHARE_ALWAYS_BYTES`, in projection events) and each tool
definition into `content_blobs`, and leaves a reference string (`U+001E` followed by `qmt-blob:` or
`qmt-json:` and an id) in the JSON of the part or event, so the field keeps its JSON type. A row is
valid inline or shared, so old rows convert lazily. Fields that SQL compares (`call_id`, `run_id`,
`tool_name`, `provider`, `model`, `accounting`, ...) are never shared. Readers resolve references
through `content_store` (`content_store/decode.rs` is a single-pass typed fast path that falls back
to the reference path when it cannot decode a row identically).

`maintenance.rs` converts rows written before the content store existed in bounded steps and
returns free pages (the file uses `auto_vacuum = INCREMENTAL`; an existing database adopts it
through a `VACUUM` after migrations). A background task owned by `SqliteStorage` runs it;
`connect_without_maintenance_task` (tests) and `open_read_only` (reporting tools, no migrations
and no task) skip it. `connect_with_options(path, false)` and `open_read_only` refuse a database
whose journal has not been re-keyed.

The event journal is keyed by `journal_sessions`: `event_journal.session_ref` points at the
`journal_sessions` row whose `public_id` is the session id, so a session's events are read through
that unique index and the per-session order indexes. `EventJournal::max_session_seq` returns a
`SessionResult`, since a failed read must not look like "no events" and make the stream reuse
numbers. A stored value that cannot be decoded is `SessionError::SerializationFailed`, which
names the row and keeps the decode error as its source. The `sessions_fts` index is contentless with
`contentless_delete=1` and is updated only when `public_id`, `name` or `cwd` change.

### Deleting a session and its stored copy

`SessionStore::delete_session` removes the session's messages, journal events (cost and accounting
events included), history epoch, remote sync state, profile binding, todo plan and revert states in
one transaction, and returns `SessionNotFound` before removing anything when the id is unknown.
`remove_remote_session_bookmark` removes the bookmark and, unless a local session has the same id,
this node's journal copy and per-session rows; it returns a `RemoteCopyRemoval`
(`LocalSessionKept`, `Removed`, `NothingStored`). `delete_session_with_remote_copy` removes the
bookmark, the local row and the journal copy in one transaction (`remove_session_journal_state`
in `sqlite_storage/mod.rs`). `SessionStore::delete_message` deletes one message by id regardless of
position. Both removal paths run through `remove_stored_copy`
(`crates/agent-kernel/src/session/local_copy.rs`), which holds the session's remote-sync lock
(`EventSink::lock_remote_sync`) in one spawned task, so a cancelled caller cannot release the lock
mid-transaction. For a permanent delete it closes the ordered event stream first and reopens it
if the delete fails; afterwards it drops the cached sync state, which also stops live appends
through an older attachment. The remote-sync state (`crates/agent-services/src/session/remote_sync.rs`)
supports this: `RemoteSyncRegistry::lock_session` takes the per-session apply lock,
`forget_locked` drops the cached states and marks them superseded (`is_superseded`), a superseded
state's `append_current` fails and `claim` returns `Claim::Cancelled`. Calling the store's
`remove_remote_session_bookmark` directly, without this lock, has a known gap: a sync already in
flight can write afterwards and recreate the local journal and cursor for the id.

## Three compaction layers

1. **Tool output truncation** cuts one tool result before it is stored (see the tool
   output limits in execution policy).
2. **Pruning** (`crates/agent-services/src/session/pruning.rs`) soft-deletes old tool outputs: the most recent
   40,000 tokens are protected (`PRUNE_PROTECT_TOKENS`), pruning happens only when at least
   20,000 tokens are prunable (`PRUNE_MINIMUM_TOKENS`), and the `skill` tool's outputs are
   never pruned (`PRUNE_PROTECTED_TOOLS`).
3. **AI compaction** (`crates/agent-kernel/src/session/compaction.rs`) asks the model for a continuation
   summary when a request would pass the compaction ceiling (`session/context_budget.rs`) or the provider
   refuses one as too long; the summary request is itself shortened to fit the summarizing model's window
   (`session/summary_fit.rs`). Both are described in
   [execution.md](../../agent-kernel/knowledge/execution.md), "Stages and steps" and "Compaction". `filter_to_effective_history`
   (`crates/agent-core/src/history.rs`) returns
   the messages from the last compaction onward; that suffix is what the model sees and
   what delivery state is rebuilt from.

## Run leases and abandoned runs

A local run holds an exclusive OS file lock on `<root>/<session_id>.lock`
(`crates/agent-services/src/session/run_lease.rs`). The operating system releases it when the process dies, so
an acquirable lease means no live process runs that session. `crates/agent-kernel/src/session/run_reconcile.rs`
closes a run that started but never completed, and whose lease is free, by journaling
`run_completed` with outcome `interrupted` while holding the lease.

## Where a session lives

`crates/agent-core/src/session/location.rs` resolves a session ID to exactly one authoritative location,
local storage or a remote bookmark, from durable data only. A local row and a remote
bookmark for the same ID is a typed `Conflict`, never silently resolved. The batched
`SessionStore::lookup_session_references` read applies the same rule while returning only
reference metadata; it does not attach to a session or read its history.

## Providers

`ModelSelectionSnapshot::read` (`src/session/mod.rs`) reads the effective model and
inference route from the same control record when available. `/btw` uses the session's
in-flight selection if pinned and captures committed history through the last complete
step without repairing unfinished exchanges. Its independent accounting cycle records
usage, not side-question or answer content.

`SessionProvider` (`crates/agent-kernel/src/session/provider.rs`) builds the model provider.
Each `SessionHandle` builds its provider once, on first use, through `snapshot()` and
`build_provider_snapshot`, and shares the result across its clones. Nothing is cached across
handles, so a model switch or a credential change takes effect on the next turn, not in the
middle of one. Sharing a loaded model, and freeing the one it replaces, is up to the provider
plugin: the llama.cpp factory keeps the model asked for last (`ModelCache`) and remembers
replaced ones while a request still holds them. Opening a provider (`LLMProviderFactory::from_config`, which can load
a model and download files for a native plugin, taking minutes) is synchronous, so
`open_provider` runs it on a blocking thread (`spawn_blocking_in_span`) instead of an async
worker. The run building the provider can then see its cancellation before the open returns.
Dropping the future leaves the open running on its own thread. Opens of one factory instance
are serialized by a per-factory gate (`open_gate`, shared by every `SessionProvider`) that the
open holds until `from_config` returns, also after the future was dropped, so a run started
after a cancelled one waits (cancellably) for that open instead of loading the same model a
second time. What an open produces after its caller has gone, the provider or the error, is
not dropped: it is kept as an orphan for `ORPHANED_OPEN_TTL` (30 seconds), keyed by factory
and configuration string, and the next `open_provider` of the same factory and configuration
takes it once it holds the gate instead of calling `from_config` again. A caller that asks
again after giving up on a slow load (a mesh peer, for instance) therefore gets that load,
also from a plugin that keeps no model of its own. The result has one owner, settled under one
lock between the caller's end (`Opening`) and the open (`Handoff`); a result is claimed once,
an unclaimed one is freed after the time limit (immediately when there is no tokio runtime to
time it), and a result delivered to its caller is not kept. An open of another model of the
same factory first frees the providers kept so (`take_orphans_of_other_models`), because each
holds its model in memory; kept errors stay. The cache-hint probe
(`with_default_cache_hints`) opens through the same path. The native-HTTP fallback that
attaches the key resolver still calls `from_config` directly.

The kernel's provider has no mesh code of its own. Routing to another node goes through the
`ProviderRoute` port (`crates/agent-kernel/src/extension/provider_route.rs`), installed with
`set_provider_route`; the mesh package installs its `MeshRoute` the first time it reads its
shared state (`crates/agent-mesh/src/mesh_provider.rs`). Without a route every build is local.
With one, `is_local_node` decides whether `provider_node_id` names this node, `build_on_node`
builds on the named peer, `fallback` looks for a provider missing locally on the mesh (only when
mesh fallback is on), and `has_mesh` sets the template's mesh flag. The mesh quota estimate for a
request (`quota_inputs` on `ProviderSnapshot`, in `crates/agent-mesh/src/mesh_provider.rs`,
and `QuotaEstimate::for_chat` in `querymt-remote`) caps its reservation at the window the built provider
reports in its capabilities, else the catalog's limit (the profile fallback applies only when the
catalog has no entry for the model); never at a value
read from the provider's name or its raw configuration.

Model selection is a port too: the recipes extension (`crates/agent-providers/src/ext_recipes.rs`)
registers the trusted pinned builds as providers at install, before any session resolves a
provider, and hands itself to the provider as its `ModelSelection`
(`set_model_selection`, shared by clones; `crates/agent-kernel/src/extension/model_selection.rs`).
The provider asks it which pinned artifact a host-added provider stands for
(`pinned_artifact_of`). A session on such a host-added provider whose trust was later withdrawn does not resolve: `explain_pinned_failure`
turns the unknown-provider error into one naming the pinned artifact and asking to trust it
again, and `withdrawn_pin` also keeps that session from falling back to a mesh peer, since a
pinned build runs nowhere else. `is_profile_model` tells whether a provider and model are the
agent's own configured model.

`SessionHandle::build_compaction_model` returns a `CompactionModel`: the provider, its name and model, the
billing basis, the output caps resolved with that provider (`output_caps`, the configured `max_tokens` among
them, `None` when unknown) and `is_session_model`. For the session's own model it reuses the handle's
snapshot, so its caps are the session's and its token counts calibrate the session's estimate margin; any other
model is built on its own and gets the uncalibrated margin. The compaction fit reads those two fields.

When a session is created (`configure_new_session`), the session's template variables (cwd,
datetime, provider, model, agent id, mesh) are rendered into the system prompt once, and the
rendered config is what is stored as the session's LLM config. Building the template context
and rendering may run subprocesses (git, `sw_vers`, the `sh -lc` command probe), so it runs
off the async executor in `spawn_blocking_in_span`, under an
`agent.session.template.resolve` span. That helper carries the caller's tracing subscriber
into the blocking thread, so the span (and the `context_build` / `command_probe` spans under
it) closes and is exported as part of the caller's trace. Before that blocking step, the
user-declared `vars` (`SessionProvider::template_vars`, from `[agent.vars]`) that the
configured prompt parts reference are resolved on the async side
(`template::resolve_template_vars`: env, file and command sources) and handed to the template
context; parts appended after the configured ones do not see them. See
[config.md](../../agent-config/knowledge/config.md), "System prompts".

Related: [execution.md](../../agent-kernel/knowledge/execution.md) for when pruning and compaction run.
