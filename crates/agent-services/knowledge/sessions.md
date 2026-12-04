---
id: pilot-sessions
title: Session storage and history
description: Session persistence traits, the SQLite backend, the three compaction layers, run leases and session location.
tags: sessions, storage, sqlite, compaction, pruning, leases
knowledge_paths: ["crates/agent-core/src/session/**", "crates/agent-runtime/src/session/**", "crates/agent-services/src/session/**", "crates/agent-sqlite/src/session/**"]
knowledge_sources: ["crates/agent-services/src/session/run_lease.rs", "crates/agent-core/src/session/storage_backend.rs", "crates/agent-services/src/session/pruning.rs", "crates/agent-core/src/session/location.rs", "crates/agent-runtime/src/session/provider.rs", "crates/agent-sqlite/src/session/sqlite_storage/session_store.rs"]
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

SQLite session titles are an optional `SessionStore` capability. The effective title is the
manual `sessions.name`, then `generated_title`, then a clipped excerpt of the earliest intent
snapshot. The `session_titles` view in `crates/agent-sqlite/src/session/schema.rs` supplies this
precedence to title reads, list projections and FTS indexing. Manual reset only clears the
manual name; it never changes the generated title or planning intent. Every manual write
advances the title revision, even if the effective title is unchanged. Generated writes compare
against that revision, and the automatic claim and write leave conversation activity unchanged.
Migration `0043_session_titles` claims existing sessions so they are not automatically backfilled.
Local ACP loads and replay read the current title from storage, not from historical title patches.
The runtime publishes committed title and activity changes through `session_info_update`.
`SessionStore::recent_session_title_text` is a separate bounded projection for title input.
SQLite applies the latest successful undo frontier even before a rewind deletes the hidden
messages. It reads a capped recent window, stops at compaction, and extracts direct prompt
text and final assistant text for up to three turns without materializing the full history,
attachments, tool results, or reasoning. Plain user text counts as a prompt only in sessions
that predate prompt parts; newer sessions store injected run input (delegation wait results)
that way.

## Three compaction layers

1. **Tool output truncation** cuts one tool result before it is stored (see the tool
   output limits in execution policy).
2. **Pruning** (`crates/agent-services/src/session/pruning.rs`) soft-deletes old tool outputs: the most recent
   40,000 tokens are protected (`PRUNE_PROTECT_TOKENS`), pruning happens only when at least
   20,000 tokens are prunable (`PRUNE_MINIMUM_TOKENS`), and the `skill` tool's outputs are
   never pruned (`PRUNE_PROTECTED_TOOLS`).
3. **AI compaction** (`crates/agent-runtime/src/session/compaction.rs`) asks the model for a continuation
   summary when the context threshold is reached. `filter_to_effective_history`
   (`crates/agent-core/src/history.rs`) returns
   the messages from the last compaction onward; that suffix is what the model sees and
   what delivery state is rebuilt from.

## Run leases and abandoned runs

A local run holds an exclusive OS file lock on `<root>/<session_id>.lock`
(`crates/agent-services/src/session/run_lease.rs`). The operating system releases it when the process dies, so
an acquirable lease means no live process runs that session. `crates/agent-runtime/src/session/run_reconcile.rs`
closes a run that started but never completed, and whose lease is free, by journaling
`run_completed` with outcome `interrupted` while holding the lease.

## Where a session lives

`crates/agent-core/src/session/location.rs` resolves a session ID to exactly one authoritative location,
local storage or a remote bookmark, from durable data only. A local row and a remote
bookmark for the same ID is a typed `Conflict`, never silently resolved. The batched
`SessionStore::lookup_session_references` read applies the same rule while returning only
reference metadata; it does not attach to a session or read its history.

## Providers

`SessionProvider` (`crates/agent-runtime/src/session/provider.rs`) builds the model provider.
`build_provider_for_session` keeps a shared single-entry cache keyed by LLM config ID,
provider node and mesh-fallback policy. Each `SessionHandle` has its own per-handle cache: it
builds its provider once through `snapshot()` and `build_provider_snapshot`, without reading the
shared cache, and shares the result across its clones. A model switch therefore takes effect on
the next turn, not in the middle of one. Neither cache prevents a second model instance;
sharing a loaded model is up to the provider plugin (the llama.cpp factory keeps its own
single-slot model cache). Opening a provider (`LLMProviderFactory::from_config`, which can load
a model and download files for a native plugin, taking minutes) is synchronous, so
`open_provider` runs it on a blocking thread (`spawn_blocking_in_span`) instead of an async
worker. The run building the provider can then see its cancellation before the open returns.
Dropping the future leaves the open running on its own thread; the provider it builds is
dropped. Opens of one factory instance are serialized by a per-factory gate (`open_gate`,
shared by every `SessionProvider`) that the open holds until `from_config` returns, also after
the future was dropped, so a run started after a cancelled one waits (cancellably) for that
open instead of loading the same model a second time. The cache-hint probe
(`with_default_cache_hints`) opens through the same path. The native-HTTP fallback that
attaches the key resolver still calls `from_config` directly. The mesh quota estimate for a request (`ProviderSnapshot::quota_inputs`,
`QuotaEstimate::for_chat` in `querymt-remote`) caps its reservation at the window the built provider
reports in its capabilities, else the catalog's limit (the profile fallback applies only when the
catalog has no entry for the model); never at a value
read from the provider's name or its raw configuration.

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
[config.md](../../agent-runtime/knowledge/config.md), "System prompts".

Related: [execution.md](../../agent-runtime/knowledge/execution.md) for when pruning and compaction run.
