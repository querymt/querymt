# Design

## Context

- Prior investigation identified the clipped-prompt behavior and produced [#985](https://github.com/querymt/querymt/issues/985), [#986](https://github.com/querymt/querymt/issues/986), and [Tauri desktop #195](https://github.com/querymt/querymt-desktop/issues/195). Main has part of #985 via [PR #999](https://github.com/querymt/querymt/pull/999), but no client rename handler, title model, or GPUI title actions. #986 proposed a heuristic model choice and ACP opt-in; this change uses an explicit profile-supplied pair and owner-controlled opt-in instead. The old Tauri issue remains a downstream client follow-up, not the GPUI implementation target.
- `crates/agent-runtime/src/agent/session_actor.rs` `maybe_update_session_intent` stores a clipped first user prompt as an intent summary. This is planning data, used beyond display. `crates/agent-sqlite/src/session/sqlite_storage/view_store.rs` `truncate_title` supplies the 80-character fallback; `crates/agent-runtime/src/api/sessions.rs` currently prioritizes `name` for ACP list results, but the mesh listing path in `crates/agent-runtime/src/agent/remote/node_manager.rs` currently tries initial intent first.
- `crates/agent-runtime/src/agent/handle/send_agent_config.rs` `LocalAgentHandle::set_session_title` writes `name` then emits `SessionMetadataUpdated`. `crates/agent-runtime/src/acp/shared.rs` already handles its live and replay translation. The existing setter emits the raw input, which is not the effective title on reset. It is the seam to extend, not a second title transport.

## Goals / Non-Goals

Keep naming a small service inside the owner runtime. Reuse normal provider credentials, ordinary session metadata, storage-side search, and the same GPUI store for all entry points. Do not repurpose the intent projection or chat model, install hidden middleware, introduce a settings page or service process, or add a new mesh mutation protocol.

## Decisions

### D1. A title service on the owning runtime

Use an optional `SessionTitleConfig` under `AgentSettings` (`crates/agent-runtime/src/config/single.rs`) and pass it through `crates/agent/src/api/agent.rs` and `AgentConfigBuilder` into the owner `AgentConfig`. Use the session's profile binding when explicit requests arrive at a front handle, following `profile_session_op_handle` in `crates/agent-runtime/src/agent/handle/ext_session_ops.rs`. Do not choose the currently selected chat model or instantiate an extra agent/profile for this operation. With no table the service performs no background dispatch; `automatic = false` enables manual regeneration only. Use strict serde/schema validation and normal provider/account configuration; there is no title credential field.

```toml
[agent.session_title]
provider = "anthropic"
model = "claude-sonnet-4-6"
reasoning_effort = "low" # Optional; omit to keep the title model's default.
automatic = true
```

Parse the optional effort with QueryMT's existing `ReasoningEffort` enum and schema (`crates/querymt/src/chat/mod.rs`). Use `GenerationOptions` to apply the override on the shared automatic/regeneration request path. Pass no override when omitted; do not inherit chat effort even when the title service and chat select the same model. Check the resolved provider's per-request capability before dispatch so an explicit override is not silently discarded. If the provider advertises support but rejects the level for the selected model, surface that error without a retry. Preserve the current title on failure; return a clear error for explicit regeneration and log a safe diagnostic for automatic generation.

Reuse `SessionProvider::build_local_provider_snapshot` and `ProviderRequest` in `crates/agent-runtime/src/session/provider.rs`. The off-session branch of `SessionHandle::build_compaction_model` is a useful precedent for resolution and billing, not for chat-binding fallback. Supply independent request parameters; do not copy the profile/chat system prompt, conversation parameters, or API-key override into the title request. Resolve through the existing registry, model defaults and provider auth, with mesh fallback explicitly disabled even in a `remote` build. Add the configured pair's provider to `AgentBuilder::non_root_model_references` in `crates/agent/src/api/agent.rs` so `ensure_profile_providers_resolvable` in `crates/agent/src/profiles.rs` applies existing locked/overlay profile rules. A provider configured on the owner can still be a cloud endpoint; this is a data egress decision and belongs in the config documentation.

### D2. Dispatch as bounded auxiliary work after the turn

Use the successful-completion boundary near `start_run` / `PromptFinished` in `crates/agent-runtime/src/agent/session_actor.rs`. Capture the eligibility and turn identity (or a small title context) before dropping the turn. Start work outside the actor mailbox, run lease and prompt response delivery barrier, once successful completion is recorded. Use a storage claim for the one-shot on a post-upgrade local interactive root; exclude peer-granted turns, scheduled work, delegation children, maintenance/slash actions, and turns lacking eligible user text. Do not attach this to session list/load or to first-token delivery. Manual regeneration on a local stored session can read history without activating its actor.

Use a bounded history selection for explicit regeneration: read recent effective history (respect undo/rewind and the user-visible message projection), select up to three recent visible turns, keep only direct user text and final assistant text, then cap the combined conversation payload to 4,096 Unicode scalar values. Bound message/part reads as well as payload construction; do not materialize the full transcript. Use a fixed instruction to produce one short descriptive title in the conversation language; treat transcript text as data. Use the existing tool-free single-request path with a bounded output budget: keep it small for non-reasoning models, but account for reasoning tokens where the provider counts them against the same cap. Build the title provider with an internal config-level `max_tokens` (one cap large enough for reasoning models, passed as a build parameter as `DelegationSummarizer::from_config` does) so providers that honor it can cap output even without a per-request override; where a per-request cap is advertised, the request may tighten it. Codex sends no `max_output_tokens` on the wire, and some provider config schemas drop `max_tokens`; for such providers the output is bounded only by the 15-second deadline and title validation. This is not a user-facing key and does not change the chat provider's parameters. Keep the 15-second deadline and title-length validation independent of the configured effort. Accept only a finished, non-empty, plain single-line title fitting the spec; trim whitespace and optional outer quotes, reject controls/line separators, output-limit replies, and non-title items rather than making a second request or saving a refusal. Provider resolution, input selection and dispatch share a 15-second deadline. Keep only one in-flight job per session per process and bound title work across sessions; no retries, new run leases, automatic backlog, or hidden transcript messages.

Use `AttemptOperation` in `crates/agent-services/src/accounting/dispatch.rs`, following `crates/agent-runtime/src/agent/execution/maintenance.rs` for an explicitly bound recorder. Add `AttemptPurpose::SessionTitle` in `crates/agent-protocol-types/src/accounting/mod.rs`. Carry the original cycle for automatic work, even after the next turn starts; explicit regeneration starts maintenance accounting for the owning session. Apply the existing price gate/billing basis and record dispatched attempts even if the resulting title is invalid or loses the write race. Do not count them as `MainResponse`, context occupancy or chat steps. Release concurrency slots on timeout/error and log only safe diagnostics, not the transcript or model result.

### D3. Persist two titles, project one, protect explicit edits

Use `sessions.name` for manual/inherited names and a nullable `generated_title` for model output. Add a title-only revision and a persisted one-shot claim; initialize existing sessions as claimed and new sessions as unclaimed. Extend the title-specific `SessionStore`/`SessionRepository` methods in `querymt-agent-core` and implement them in `querymt-agent-sqlite`, alongside `SqliteSessionRepository::set_session_name` in `crates/agent-sqlite/src/session/repo_session.rs`. Keep storage opt-in by capability, with unsupported defaults for other stores. Keep the existing public handle signature where possible; return the authoritative title state internally. Do not introduce a second session store.

- Claim/decide once using a short write transaction. Skip generation if a manual name or generated title already exists. The claim is not a conversation activity update. Take the title revision before an asynchronous request and compare it atomically at commit. A stale completion, deleted session or conflicting write never recreates or changes the session. All shared writer paths, including existing name setters, advance the title revision on a committed manual intent, even on a reset that reveals the same title. Do not use `updated_at` as the revision: ordinary messages also change it.
- Automatic generation writes only the generated title and only while no manual name is set. Manual edit/reset never touches the generated title. Explicit regeneration is a replacement action and clears the override only in the same commit that installs valid output. No write on error. Keep existing manual title activity semantics; explicit regeneration can use the same timestamp update. Background generation does not bump conversation recency.
- Centralize precedence `manual > generated > initial intent excerpt` across title writes, list/group/child/search rows, snapshot and replay/load metadata, and the owner-side mesh list/lookup paths. Keep the existing fallback truncation only on the displayed fallback; the search index holds only the effective title, with the fallback untruncated so existing intent matches keep working. Update the session FTS triggers and incremental reindex paths in `session/schema.rs`, `session/repo_intent.rs` and `session/sqlite_storage/session_store.rs`, so a new title is searchable and an overwritten name/old generated title does not stick in the index. Use the persisted row as current title authority if journal history and current state disagree; keep replay's existing metadata contract, not a new update type. A local `session/load` response carries the persisted effective title and activity time in `_meta.title` and `_meta.updatedAt` (the key remote loads already use); the typed history snapshot is unchanged. Replay still emits `session_info_update` only when the journal holds a metadata patch, and then takes its values from the persisted row.
- Publish `SessionMetadataUpdated` only after a committed effective change, with the effective title (including explicit null only when no title remains). Keep successful response values sourced from the commit. Attached clients get the existing ordered ACP metadata updates; clients that only browse can read the fresh persisted title on their next list/search.

### D4. Thin ACP commands and one desktop action path

Register the two extensions through `ext_method_handler` in `crates/agent-runtime/src/agent/handle/ext.rs` and the `methods` capability list in `crates/agent-runtime/src/control/capabilities.rs` (wire names start `_querymt/`). They advertise implementation support, not that every profile has a model configured. A store with no title support advertises neither. Use a distinct `title_generation_disabled` error for an unconfigured owner; use specific errors for no context, timeout, invalid result, contention/stale write and storage failure. Existing errors handle invalid input and unknown sessions. Preserve null vs omitted for `setTitle`. Reuse `resolve_session_location` as `patch_session_lifecycle_unloaded` does in `crates/agent-runtime/src/agent/handle/session_lifecycle.rs`; reject remote bookmarks and location conflicts before any persistence or provider work. An ACP client directly connected to the owner sees that owner's local support. Keep the read projections correct for remote sessions without adding remote mutation routes.

In `querymt-gpui` use `QmtApp::render_side_menu` (`src/ui/sidebar.rs`), `QmtApp::session_menu` (`src/ui/sessions.rs`), and the action dropdown in `QmtApp::session_chrome` (`src/ui/session_view.rs`). Share a dialog and one store command path keyed by `(agent_id, session_id)`. Prefer existing menu, text input and sheet components, and normal dialog focus, Enter-to-save and Escape-to-cancel. Open the editor with the effective title and a separate **Use automatic title** reset action. Label regeneration as a replacement, not a hidden reset. Unsupported agents and replicas offer neither operation; an unconfigured owner returns an explanation including the config section, without leaving a stuck pending indicator.

Use the committed RPC result to update/invalidate the initiating catalog row even if it is unloaded. For live sessions feed the existing `session_info_update` projection and reconcile open/pinned/sidebar rows, search/quick-open and header from the same authoritative metadata. Ensure `SessionView::refresh_header` (`src/session/view.rs`) distinguishes explicit null from absent so it can clear a stale title back to the existing GPUI untitled/short-id display. Avoid applying an older list/response snapshot over a newer observed patch. This is store/projection plumbing, not a client-side title cache or a transport-specific implementation.

```mermaid
sequenceDiagram
    participant UI as ACP client
    participant Owner as Session owner
    participant Model as Configured title model
    participant DB as Session store
    Owner-->>UI: Prompt finishes (automatic path)
    Owner->>DB: Claim automatic attempt and read title revision
    Owner->>Model: Bounded, tool-free request
    UI->>Owner: setTitle (optional concurrent edit)
    Owner->>DB: Persist manual name and advance revision
    Model-->>Owner: Generated title and usage
    Owner->>DB: Commit only if revision still matches
    Owner-->>UI: session_info_update only for committed changes
```

## Risks / Trade-offs

- Sending text to a second provider is an explicit opt-in. Tool data and hidden context are excluded, but visible conversation text can still contain sensitive data. Use a configured local provider where appropriate and keep provider request/response content out of title-service logs.
- A background task can die after the durable claim and before the result. Leave the fallback and allow explicit regenerate instead of adding a durable queue with retry semantics.
- SQLite metadata and the event journal are distinct. Commit metadata first; never emit success for an uncommitted title. If notification delivery is interrupted, load/list must recover from persisted metadata.
- A separate runtime service avoids coupling display naming to intent or chat binding; the cost is a small storage and accounting extension. The added accounting variant requires tolerant consumers to read it. No provider ABI, plugin WASI build, Python/mobile FFI surface, or extra dependency is required; GPUI's native and WASM builds exercise the same wire contract.

## Migration Plan

Append a new migration in `crates/agent-sqlite/src/session/sqlite_storage/migrations.rs` and mirror fresh schema definitions. Add the nullable generated title, title revision and auto-attempt column, mark already-stored sessions ineligible for automatic backfill, and update FTS writers/index definitions without losing existing rows. Preserve names, timestamps, intent and effective fallback on upgrade. Cover upgrade/fresh parity with a temporary DB and keep deployed migrations immutable. Disable `[agent.session_title]` to stop new title-model calls without deleting names or generated titles; a binary downgrade is not a supported migration rollback.
