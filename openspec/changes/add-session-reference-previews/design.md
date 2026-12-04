# Design

## Context

The uncommitted GPUI port already has UUID detection, Markdown link rendering, a title tooltip, copy actions, and same-pane navigation (`crates/querymt-gpui/src/ui/md.rs` `PreparedReferences` and `LinkMenu::configure`; `crates/querymt-gpui/src/ui/session_pane.rs` `SessionPane::open_reference`). `AgentsStore::discover_delegate_references` in `crates/querymt-gpui/src/store.rs` pages `session/list`. The accepted behavior will cover the entire feature, not only the replacement discovery path. The current port is a starting point, not an already accepted requirement or proof that all scenarios pass.

## Goals / Non-Goals

- Preserve the original transcript and use existing local, remote, and delegate navigation without activating a session merely to resolve or preview it.
- Bound resolution by the number of input UUIDs and preview reads by a small explicit budget. Do not fetch history from other peers just to locate IDs.
- No model summaries, storage projection table, standard ACP changes, or provider ABI changes.

## Decisions

### D1. Render verified UUIDs as native GPUI links

Keep the current Markdown-aware pass (`PreparedReferences::collect`) on user and assistant conversation text. Do not attach references to reasoning, tool output, existing links, or block code. Detect standalone full hyphenated UUIDs without changing their visible text or the underlying message. Keep generated targets internal and out of external URL handling and clipboard/source actions. Preserve normal selection, wrapped text, inline code and table source copying. Reuse `LinkMenu::configure` and the existing pane path: both click and the context-menu action recheck the resolved target, while Back returns to the originating session. Use the existing local/remote/delegate icon and title conventions. Keeping everything in the Markdown renderer avoids duplicating transcript layout or changing persisted text.

### D2. Advertise one additive ACP method with two read modes

Advertise `querymt/session/lookup` via `crates/agent-runtime/src/control/capabilities.rs` and dispatch it from `ext_method_handler` in `crates/agent-runtime/src/agent/handle/ext.rs`. Wire types belong in `querymt-agent-protocol-types`, shared by `querymt-agent-runtime` and `querymt-gpui` without a SQLite dependency.

The request contains `sessionIds` and opt-in `includeLastTurn`, default `false`. Accept at most 64 input UUIDs before deduplication in metadata mode and exactly one input UUID in preview mode. The response is `{ "sessions": [...] }`, ordered by first occurrence of each distinct canonical ID. Entries contain `sessionId` and `status` (`found`, `notFound`, `ambiguous`). Found entries add `title`, `cwd`, `location`, optional `forkOrigin`, and an `owner` object with `nodeId` and optional `label` for remote targets. Only a found preview-mode response adds `lastTurn`, either `null` or an object containing `completedAt` and optional `promptExcerpt` and `replyExcerpt`. The same response can include `glanceStatus` with optional lifecycle flags, pin state, and task counts, read independently of whether a turn exists. Read persisted lifecycle and the todo projection without attaching or sending task descriptions. Metadata-only lookup is unchanged.

Reuse `SessionStore::resolve_session_locations` in `crates/agent-core/src/session/session_store.rs` and the batched exact-ID lookup in `crates/agent-sqlite/src/session/sqlite_storage/session_store.rs`. Keep owner and metadata coherent in a single storage snapshot, using the existing `public_id` index and bookmark identity. No schema migration. `session/load`, `getLifecycle`, and `session/list` are unsuitable because they respectively load history, return different metadata, or cost pages of unrelated data.

### D3. Project a bounded excerpt from visible history

Reuse run boundaries from `crates/agent-services/src/session/turns.rs` (`turn_start_indices`) and prompt projection from `crates/agent-core/src/session/prompt_records.rs` (`user_prompt_records`) where applicable. Use transcript undo visibility rules and guard against concurrent rewrites with a consistent read and `EventJournal::history_epoch` or equivalent. Select the most recent normally completed conversation run, not the last assistant row or model call. Use its opening prompt and final visible reply, not steering or intermediate text. If old records cannot establish the turn, omit the preview.

Add a bounded storage read behind a trait with a no-preview default for unsupported stores. Start at the visible tail; cap the search at 512 candidate events and 2 MiB of source payload per preview, checking sizes before decoding. Prefer indexed positions and a minimal text/boundary projection over reading tool payloads. If the read cannot prove the correct answer within the bounds, return `lastTurn: null`. `read_window` in `crates/agent-services/src/session/history_window.rs` promises at least one complete turn and can consume an oversized run; use its boundary rules, not that guarantee. `handle_ext_session_history` takes a prior page token and returns history, so GPUI must not call it for hover. Do not persist or log preview text.

### D4. Authorize remote excerpts at the owner

Use the bookmark offline for metadata-only requests. For previews, send a dedicated one-hop operation to the recorded owner under the runtime's `remote` feature. Apply the same owner-side authorization as remote history transfer, not the catalog/list grant. Reuse the local projections on the owner and send back only the excerpt and compact status. The receiving peer cannot forward the request again, and the routing side checks that ownership has not changed before returning the reply. A one-second owner deadline, denial, or unavailable or older peer yields title-only metadata, without mirror reads, attach, or event backfill. `read_remote_history_page` in `crates/agent-runtime/src/agent/handle/ext_session_history.rs` illustrates the history boundary but is not the preview transport.

### D5. Batch misses during render and read previews only on intentional hover

Replace `AgentsStore::discover_delegate_references` with demand batching and an in-memory lookup cache scoped to agent connection generation and ID. Check existing session and authoritative subagent metadata first. Prefer the owning connection; only use a unique already-known target elsewhere when the owner's result is not ambiguous. Do not broadcast IDs or add lookup results to the sidebar. An older agent that does not advertise lookup retains verified links without fallback discovery requests.

Show the title first, then a single compact row with a location icon and label, task progress, and quiet or active icons for resolution, archive, and pin state. Let the host name shrink before the indicators. Give the `You` and `Agent` excerpt labels and markers two theme palette accents while retaining neutral body text. Use already-known metadata immediately and request the status and excerpt together after 350 ms of hover. The progress bar is static and segmented for short plans, with a proportional fill for larger plans. Preserve native Markdown link layout, selection, and copying: use state scoped to the visible tooltip prepaint, not the cached tooltip view, to own the hover lifetime and discard late results. Use a short-lived bounded local cache; invalidate on known completion, rewrite, task or lifecycle changes, deletion, or reconnect. Do not reuse mesh preview results across hovers.

```mermaid
sequenceDiagram
    participant UI as GPUI
    participant A as Connected agent
    participant O as Mesh owner
    UI->>A: lookup(sessionIds), metadata only, on cache miss
    A-->>UI: Exact local or bookmarked metadata
    Note over UI: Hover shows title and location
    UI->>A: lookup(one ID, includeLastTurn), after dwell
    opt Mesh-routed target
        A->>O: Bounded preview request with current history authorization
        O-->>A: Excerpt or denial
    end
    A-->>UI: Last completed turn excerpt or null
```

## Risks / Trade-offs

- Very large or older turns may have no preview; the title and link remain usable. A hover is not a history fetch.
- A remote preview costs one round trip on each distinct hover to honor grant changes. The delay and deadline bound that cost.
- A saved bookmark can have no title or working directory. Use existing display and remote open fallbacks rather than fabricating metadata or bypassing pane validation.

## Migration Plan

No database or provider migration. Older agents retain known links and older mesh owners retain title-only tooltips. Rollback removes the advertised extension without rewriting data. Check core, protocol, SQLite, services, runtime with and without mesh, the facade with CI features, and GPUI on native and `wasm32-unknown-unknown`. No Python/mobile behavior or WASI plugin wire change is planned; verify affected packages compile if shared types reach them.
