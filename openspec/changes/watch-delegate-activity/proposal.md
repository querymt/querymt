# Proposal

## Why

`[agent.delegation] wait_timeout_secs` is described and reported as an "inactivity" timeout, but the only thing that resets it is a delegation in the batch finishing. With one delegation pending it is a hard limit on the delegation's total running time. In session `01a23040…` a coder that was steadily working (129 messages, last tool call started 6 minutes earlier) was cancelled after exactly 2400 s, in the middle of a `sleep 400` benchmark poll. The planner then told the user the coder had "no activity". The timer also only exists under `wait_policy = "all"`: under `"any"` a stuck delegate is never timed out. And one deadline covers the whole batch, so delegations that only just left the parallel queue get cancelled along with stalled ones.

## What Changes

- **Activity watchdog per delegation.** The delegation orchestrator watches each delegation while its delegate runs. Every event of the delegate's session restarts its clock, including streamed model output and tool progress. When the delegate has been silent for `wait_timeout_secs`, the delegation is cancelled. There is no LLM involvement and nothing is added to any model's context. Each delegation has its own clock, which starts when the prompt is handed to the delegate, not when the delegation is queued.
- **Waiting for the user pauses the watchdog.** While a permission request or question from the delegate is unanswered, the watchdog does not cancel. The clock restarts with the next event of the delegate, normally the answer.
- **Same timeout under both wait policies.** The watchdog runs in the orchestrator, regardless of `wait_policy` and whether the parent is currently waiting. The parent's wait loop no longer has its own timer. It reports the watchdog's cancellation like any other outcome.
- **Accurate reporting.** A watchdog cancellation carries a reason that names the limit, its value and the delegate's last event. For example: `no delegate activity for 600s (wait_timeout_secs = 600); last event tool_call_start 600s ago`. A real tool call emits `progress_recorded` and, unless the snapshot policy is `none` or the tool is read-only, `snapshot_start` after `tool_call_start`, so a silent `shell` call names `snapshot_start`. The parent's wait message uses that reason instead of the generic "timed out after Ns of inactivity".
- **BREAKING (config behaviour):** `[agent.delegation] wait_timeout_secs` keeps its name and type but changes meaning. It was a per-batch limit on "no delegation finished" under `wait_policy = "all"` only. It becomes a per-delegation limit on delegate silence, under both policies. Its default rises from 120 to 600 s, because it now also applies under the default `"any"` policy. `0` still turns it off. Existing configs load unchanged. The deprecated `[quorum] delegation_wait_timeout_secs` maps to it as before, and its default rises to 600 s too.
- **Events/typeshare:** `AgentEventKind::DelegationCancelled` gets an optional `reason` field. On the wire the change is additive: the field is omitted when absent, so older readers still parse the event. **BREAKING (Rust):** code that constructs the variant, or destructures it without `..`, must be updated.
- **BREAKING (public Rust API):** `AgentConfigBuilder::with_delegation_wait_timeout_secs` and `with_delegation_cancel_grace_secs` are removed, together with the `AgentConfig` fields behind them. Nothing in the runtime reads them once the parent's timer is gone; the orchestrator takes both values from `DelegationSettings`.

## Non-goals

- A second, longer limit for long tool calls. One limit must therefore exceed the longest silent tool call a delegate runs; a stall between tool calls is caught after the same limit. A separate operation limit can be added later if slow detection becomes a problem.
- No limit on a delegation's total running time. A delegate that keeps producing events runs until it finishes.
- No change to how long a delegate may wait for a user's permission answer or question.
- No per-tool timeouts inside the delegate. Shell and MCP tools keep their current behaviour.
- Preparation before the prompt is not watched: admission, workspace allocation, child session creation and the planning summary. The planning summary keeps its own timeout.
- Verification and finalization after the delegate's prompt returns are not watched. They run in the orchestrator, not in the delegate session.
- A delegation that no orchestrator claims stays `requested`. Today the parent's timer cancels it under `wait_policy = "all"`; after this change nothing does, and the user has to cancel it. This is a known limit, recorded in the design's risks.
- Recording the effective delegation settings with the session. It is left for a separate change; the cancellation reason already names the limit and its value.
- Restructuring the parent's two wait loops. Only the timer is removed.
- querymt-desktop UI changes (see Impact).

## Capabilities

### New Capabilities
- None.

### Modified Capabilities
- `agent-configuration`: the delegation wait settings requirement changes the meaning and the default of `wait_timeout_secs`.
- `agent-delegation`: new requirements for the per-delegation activity watchdog: what restarts its clock, the pause while waiting for the user, per-delegation clocks, both wait policies and the cancellation reason.

## Impact

- **querymt-agent-runtime** (features `remote`, `oauth`, `plugin-loaders`, `api`):
  - `delegation/watchdog.rs` (new): the silence check, built on `tokio-stream`'s `StreamExt::timeout` over the existing fanout subscription. `tokio-stream` is already a dependency and its default `time` feature is already enabled, so `Cargo.toml` does not change.
  - `delegation/core.rs`: the run's cancel arm also ends on a stall and passes the reason on. `DelegationOrchestratorConfig::wait_timeout_secs` becomes `wait_timeout: Option<Duration>`.
  - `agent/execution/wait.rs`: the batch timer and `cleanup_timed_out_delegations` are removed, and the wait message uses the cancellation reason.
  - `config/delegates.rs` and `config/quorum.rs`: new default and description. `config/tests.rs`.
  - `AgentConfig` and `AgentConfigBuilder`: the two delegation fields and builder methods named above are removed. `delegation/root.rs` and `delegation/member.rs` stop setting them.
  - `knowledge/config.md` and `knowledge/delegation.md`, which describe the parent-side timer.
- **querymt-agent-protocol-types**: `DelegationCancelled { reason: Option<String> }`. This is a typeshare and ACP wire change, additive with `skip_serializing_if`.
- **querymt-agent**: no source change beyond following the event field. The example configs that set `wait_timeout_secs` keep loading; `coder_delegate.toml` and `coder_team.toml` change `2400` to `600`.
- **querymt-agent-services**: none. **Session DB schema**: none.
- **querymt-gpui**: compile check only (`cargo t-gpui`). It doesn't need to show the reason, but it must still build against the changed event type.
- **Public Rust API (BREAKING)**:
  - `DelegationSettings::default().wait_timeout_secs` is 600.
  - `DelegationOrchestratorConfig::wait_timeout_secs` is replaced by `wait_timeout: Option<Duration>`.
  - `AgentConfig::delegation_wait_timeout_secs`, `AgentConfig::delegation_cancel_grace_secs` and their two builder methods are removed.
  - `AgentEventKind::DelegationCancelled` gains a field.
- **Docs**:
  - `docs/docs/agent/configuration.md`: the `wait_timeout_secs` row, the examples and the quorum mapping table.
  - `docs/docs/agent/delegation.md`.
  - A CHANGELOG "Unreleased" entry.
- **querymt-desktop follow-up**: it may show `DelegationCancelled.reason` in its delegation views. No change is needed for it to keep working.
