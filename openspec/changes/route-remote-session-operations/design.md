# Design

## Context

See proposal.md (Why). The current code paths:

- **Two ways to resolve a session.**
  - `crates/agent-runtime/src/agent/handle/session_control.rs` `LocalAgentHandle::session_ref_for_agent_session` returns the actor registered on this agent (or on the bound profile runtime). It never looks at bookmarks.
  - `crates/agent-runtime/src/agent/handle/session_operation.rs` `session_ref_for_operation` resolves the session's location (`resolve_session_location`). For a remote bookmark it reuses a verified attachment or calls `connect_remote_session` with `RemoteConnectReason::OperationRecovery`.
- **The routing engine.** `with_remote_attachment` runs a call through the attachment and replaces a stale attachment once. `execute_session_operation` is the closure-over-`&SessionActorRef` form of it. The whole `session_operation` module is `#[cfg(feature = "remote")]` (`handle/mod.rs`).
- **Duplicated handlers.** Because the engine only exists with `remote`, these handlers are written twice:
  - `prompt` and `cancel` (`send_agent_impl.rs`);
  - `submit_input` and `discard_queued_input` (`ext_session_ops.rs`);
  - `apply_control_change` (`send_agent_config.rs`).
  
  The non-remote half calls `session_ref_for_agent_session`.
- **Callers that only check the registry.** These still use the registry-only lookup:
  - `set_llm_config`, `undo`, `redo` (`session_config.rs`);
  - `Session::steer` and `Session::queue` (`api/session.rs`);
  - `slash_command_catalog` and `set_session_bridge` (`core.rs`);
  - `WorktreeHost::is_local`, the cwd resolution, and the reply-stream retirement check (`ext_worktree_ops.rs`).
- **The engine's error type.** It is typed on `AgentError`. Retry decisions use `AgentError::transport_failure`. `UndoError` is a separate error, but already implements `RemoteCallError` (`agent/remote/remote_call.rs`) and has a `Transport(RemoteTransportFailure)` variant.
- **Mismatched errors for a stored local session that is not loaded.** With `remote`, `session_ref_for_operation`'s `SessionLocation::Local` arm maps the lookup error to `SessionOperationError::Storage`, which becomes `-32603 session_resolution_failed`. Without `remote`, the same call returns `-32602 "unknown session"`. So the two builds already disagree, and `cancel` fails with `remote` but succeeds without it.
- **Landed in main with 413b5eba4:**
  - `ControlChange` and `apply_control_change`;
  - `config_options_for_state`;
  - `SessionOperation::SetReasoningEffort`;
  - `DHT_LOOKUP_BUDGET_DIVISOR` in `remote_connect.rs`;
  - the stale-serve warning in `model_registry.rs`;
  - tests `model_change_connects_an_unattached_remote_session`, `reasoning_effort_change_connects_an_unattached_remote_session` and `config_change_of_an_unknown_session_is_invalid_params`.

```mermaid
flowchart TD
  H["Handler (ACP / ext / Rust API)"] --> ESO["execute_session_operation<br/>(built in every configuration)"]
  ESO -->|"cfg(remote)"| WRA["with_remote_attachment"]
  ESO -->|"cfg(not remote): resolve, invoke once"| SRO
  WRA --> SRO["session_ref_for_operation"]
  SRO -->|"Local"| LSR["local_session_ref<br/>(renamed, registry only)"]
  SRO -->|"Remote bookmark<br/>cfg(remote)"| CONNECT["reuse verified attachment<br/>or connect_remote_session"]
  SRO -->|"Remote bookmark<br/>cfg(not remote)"| NOREMOTE["RemoteUnsupported error"]
  SRO -->|"NotFound"| NF["session_not_found"]
  WRA -->|"transport failure, cfg(remote)"| REPLACE["replace attachment once, retry per SessionOperation::safety"]
```

## Goals / Non-Goals

**Goals:**
- One routing path per operation, compiled in every build. `cfg(feature = "remote")` appears only inside the routing module, for the remote arms.
- Every registry-only caller is either routed, switched to a location check, or kept local-only with the reason documented.
- The two builds return the same error for a given session state.
- The changed code follows the workspace rust-skills rules. Each decision below names the rules it applies.

**Non-Goals:**
- Making the engine generic over every error type (see Decision 4).
- Replacing `#[async_trait]` on `SendAgent`.
- Feature gates outside session routing (mesh access, remote profiles, roster, remote lifecycle, prompt records).

## Decisions

### 1. Build `session_operation` in every configuration; gate the remote arms inside it
- Remove `#[cfg(feature = "remote")]` from `mod session_operation` in `handle/mod.rs`.
- Inside the module, gate only these:
  - the `SessionLocation::Remote` arm's connect/reuse;
  - `with_remote_attachment` / `with_remote_attachment_until` with their recovery (`replace_failed_remote_attachment`), `ReplayRule`, `can_retry*` and `after_retry`. Every caller of the two engine functions is remote-only and passes remote types, so they are gated as a whole; `execute_session_operation` is built in every configuration and, without `remote`, resolves the session and invokes once (DEV-2);
  - `ResolvedSession::{connected, from_connected}`;
  - `SessionOperationError::Connect`;
  - `OutcomeUnknown` (only the remote recovery path, `after_retry`, produces it).
- Items read only by the remote paths (`SessionOperationSafety`, `SessionOperation::{safety, Read}`, `ResolvedSession::attachment_id`) carry `cfg_attr(not(feature = "remote"), allow(dead_code))` (DEV-4).
- Without `remote`, a remote bookmark resolves to a new `SessionOperationError::RemoteUnsupported { session_id }`. It maps to `-32602` with `code: "remote_unsupported"`, matching `session_lifecycle.rs`'s "requires the remote feature" handling.

Rules applied:
- **`proj-feature-additive`:** `remote` only adds the remote arms. The local behaviour is identical in both builds.
- **`pat-exhaustive-enum`:** `into_acp_error` and `SessionOperation::{as_str, safety}` stay exhaustive, with no `_` arm. Gated variants are matched under the same `cfg`.
- **`lint-cfg-check`:** cfg names stay limited to declared features.

Alternatives considered:
- A trait with a local and a remote implementation of the routing. Rejected: it doubles the code the duplicates already double, which is `anti-over-abstraction`.
- Leaving the pairs and only fixing callers. Rejected: the duplication is what put the model change on the wrong path.

### 2. Keep the original error for a local session that is not loaded
- The `SessionLocation::Local` arm currently converts the lookup's `agent_client_protocol::Error` into `Storage`. Instead, it stores it in a new `SessionOperationError::Local(agent_client_protocol::Error)` variant.
- `into_acp_error` returns that error unchanged: `-32602 "unknown session"`, or "unknown session for bound runtime".
- `Storage` stays for real store failures from `resolve_session_location`.
- `cancel` treats `Local` errors whose code is `-32602` like `NotFound` (accepted without effect), so both builds behave the same.

Rules applied:
- **`err-custom-type`:** a distinct variant per failure class.
- **`err-source-chain`:** the original error is kept, not re-stringified.
- **`anti-empty-catch`:** only the specific not-found class is absorbed by `cancel`.

Alternative considered: a new `session_not_loaded` code. Rejected because it would be a wire change with no client asking for it. Spec: `remote-session-operations` / "Stored local session that is not loaded".

### 3. Route the remaining operations; switch location checks to the bookmark

| Caller | New path | `SessionOperation` (safety) |
|---|---|---|
| `set_llm_config` (`session_config.rs`) | `execute_session_operation`. A remote session's `provider_node_id` defaults to this node, the same as `ControlChange::Model`. | new `SetLlmConfig` (NonIdempotent) |
| `undo` / `redo` (`session_config.rs`) | `execute_session_operation` (Decision 4) | new `Undo`, `Redo` (NonIdempotent) |
| `Session::steer` / `Session::queue` (`api/session.rs`) | `execute_session_operation` | existing `SubmitInput { has_key: false }` |
| `set_provider` (`session_config.rs`) | already `select_session_model` | `SetModel` |
| `slash_command_catalog` (`core.rs`) | "is remote" (`is_remote_session`) is an installed remote attachment or `remote_owner_bookmark(..).is_some()` (`cfg(remote)`; `false` otherwise), so an unattached bookmarked session counts (DEV-8) | — |
| `WorktreeHost::is_local` and the cwd resolution (`ext_worktree_ops.rs`) | same bookmark check | — |
| reply-stream retirement check (`ext_worktree_ops.rs`) | `owned_session_ref(..).is_none()`. It only looks and never builds a runtime, which is the intent ("a session without an actor"). | — |
| `set_session_bridge` (`core.rs`), `confirm_session_profile` (`send_agent_config.rs`) | unchanged: `local_session_ref`. Bridges and profile bindings only exist for local sessions; documented at the call site. | — |

- `session_ref_for_operation` resolves `SessionLocation::NotFound` through `local_session_ref` first: a live actor registered on this agent without a stored row is known. Only when no actor exists is the error `session_not_found` (DEV-8).
- The new `SessionOperation` variants are listed explicitly in `safety()`, with no wildcard (`pat-exhaustive-enum`).
- Undo, redo and LLM-config changes modify state on the owner. Marking them `NonIdempotent` means they are only repeated after a replacement when the transport proves the request was not delivered (`SessionOperation::can_retry_after_recovery`).

### 4. Undo/redo through the `AgentError` engine with a nested `Result`
- The engine decides on recovery from `AgentError::transport_failure`.
- The undo closure returns `Result<Result<UndoResult, UndoError>, AgentError>`:
  - `UndoError::Transport(f)` → `Err(AgentError::RemoteTransport(f))`, so it can be recovered;
  - `UndoError::AccessDenied` → `Err(AgentError::MeshAccessDenied)`;
  - every other `UndoError` → `Ok(Err(e))`, returned to the caller unchanged.
- The split is one method, `UndoError::into_routed(self) -> Result<UndoError, AgentError>`. It sits in `agent/undo.rs` next to `UndoError::from_transport_failure`, because `remote_call.rs` is compiled only with `remote` and undo/redo are routed in every build (DEV-5).
- `undo_routed` / `redo_routed` return the routing failure (`SessionOperationError`) apart from the undo result. The ext handlers turn an unknown session into the `-32602` `session_not_found` error. The public `undo` / `redo` fold the failure into `UndoError` as before (DEV-6).

Rules applied:
- **`err-from-impl`:** a `From<UndoError> for AgentError` would erase the undo domain errors the ext response reports (`NothingToRedo`, `WorkspaceMismatch`), so it is not used. The explicit split keeps both types.
- **`type-result-fallible`:** the outer `Result` is the transport, the inner one is the domain.

Alternative considered: making `SessionOperationError`, `with_remote_attachment` and `execute_session_operation` generic over `E: RemoteCallError + TransportClassified`. Rejected because it touches every caller and the retry logic for two operations (`anti-over-abstraction`).

### 5. Keep `BoxFuture` closures in `execute_session_operation`
- `async-async-fn-bounds` recommends `AsyncFnMut` over a closure returning a boxed future.
- That doesn't work here. The callers are `SendAgent` methods under `#[async_trait]`, so their futures must be `Send`. On stable Rust an `AsyncFnMut` bound cannot require that the future it returns be `Send` (that needs return-type notation).
- So the `for<'a> FnMut(&'a SessionActorRef) -> BoxFuture<'a, _> + Send` signature stays, and its doc comment states the reason.
- Closures clone the `ControlChange` / request they own instead of borrowing across the boxed future (`async-clone-before-await`, `closure-move-capture`). The values are small and cloned once per attempt (`own-clone-explicit`).
- The `std::sync::Mutex` around `invoke` is only locked while the future is built, never across `.await` (`async-no-lock-await`).

### 6. Parse `session/set_config_option` into a typed change
- `handle_set_session_config_option` currently matches on the string `configId` inside the handler.
- Replace the match with `impl TryFrom<&SetSessionConfigOptionRequest> for ConfigOptionChange`. The enum has `Control(ControlChange)` and `Profile(String)`.
- Invalid ids and values become `-32602` errors at that boundary.
- This applies `conv-tryfrom-fallible`, `api-parse-dont-validate` and `type-no-stringly`, and lets the parsing be unit-tested without an agent.

### 7. Rename the registry-only lookup
- `session_ref_for_agent_session` → `local_session_ref`. It stays `#[doc(hidden)] pub` because `crates/agent` runtime tests use it.
- Its doc comment gets a `# Errors` section (`doc-errors-section`) saying it never consults bookmarks and never connects an owner, and pointing to `execute_session_operation`.
- The name states the limit (`name-funcs-snake`; `api-*`: the name should not suggest more than the function does).

### 8. Observability fixes on code applied earlier
- **DHT sub-budget fallback (`remote_connect.rs`):** it currently uses `log::info!` with values in the message. It becomes `tracing::info!(session_id, lookup_budget_ms, "dht lookup budget exhausted; resuming through the node manager")` (`obs-tracing-over-log`, `obs-structured-fields`).
- **Stale-serve warning:** it already uses structured fields. Its message stays stable and lowercase (`err-lowercase-msg` style).
- **`DHT_LOOKUP_BUDGET_DIVISOR`:** stays a `const` of type `u32`. `Duration / u32` cannot overflow, and the divisor is a non-zero literal (`num-overflow-explicit`, `const-vs-static`).

## Risks / Trade-offs

- **[Error codes change without `remote`].** Unknown sessions now carry `code: "session_not_found"` data where the error used to be a bare "unknown session". → Called out as **BREAKING** in the proposal. Covered by "Prompt for an unknown session without mesh support".
- **[Undo/redo latency on unattached sessions].** The first undo after a failed open now waits up to the operation connect budget (10 s by default) instead of failing at once. → It is the same budget prompts already use, and an owner in cooldown fails fast with `retry_after_ms`.
- **[DHT sub-budget].** A lookup that would have succeeded between one third and the full budget now falls back to the resume. → The resume is the direct path for bookmarked sessions. The lookup share is a `const`, not configuration, so it can be tuned in code if traces show regressions.
- **[Rename churn].** 22 references in two crates. → A mechanical rename in one task, done before the other edits, so later tasks use the new name.

## Migration Plan

- No persisted state or config changes.
- Rollback is reverting the change.
- Clients that matched the old non-remote error message should match the `-32602` code instead.
