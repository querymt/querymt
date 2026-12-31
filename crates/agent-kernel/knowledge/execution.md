---
id: pilot-execution
title: Agent execution loop
description: The execution stages, tool-call lifecycle, parallel waves, LLM retry and compaction trigger behind one prompt turn.
tags: execution, stages, tool-calls, retry, compaction
knowledge_paths: ["crates/agent-kernel/src/agent/execution/**"]
knowledge_sources: ["crates/agent-kernel/src/agent/execution/stage.rs", "crates/agent-kernel/src/agent/execution/turn.rs", "crates/agent-kernel/src/agent/execution/transitions.rs", "crates/agent-kernel/src/agent/execution/tool_calls.rs", "crates/agent-kernel/src/agent/execution/wait.rs", "crates/agent-kernel/src/agent/execution/error.rs", "crates/agent-kernel/src/agent/execution/wave_plan.rs", "crates/agent-kernel/src/agent/execution/llm_retry.rs", "crates/agent-kernel/src/agent/execution/maintenance.rs", "crates/agent-kernel/src/session/provider.rs", "crates/agent-kernel/src/session/context_budget.rs", "crates/agent-kernel/src/session/summary_fit.rs"]
---

# Agent execution loop

A prompt turn is driven by `run_turn` in `crates/agent-kernel/src/agent/execution/stage.rs`,
started by the session actor (`SessionActor::start_run`) in a task of its own so the actor
stays responsive to cancel and mode changes while a turn runs.

## Stages and steps

The run's model (its provider and the facts about it) is resolved once before `run_turn` is
called (`execution::resolve_model`, `provider_init` retry, see "Run state"); `run_turn` runs the
first middleware hook, then moves a `Stage` until a step returns the run's `CycleOutcome`. A `Stage` is a loop
position that owns the data its step consumes (`stage.rs`): `BeforeRequest`,
`CallModel(request)`, `AfterReply(reply)`, `ToolCalls { calls, results }`, `Waiting(wait)`,
`Ending` and `Stopping(stop)`. `Stage::advance` takes the stage by value and returns a
`Step`, which is `ControlFlow<CycleOutcome, Stage>`: the next stage, or the end of the run
(`Completed`, `Cancelled` or `Stopped`). Cancelled is an outcome and not a stage, so there is
no placeholder value, and cancellation is checked at the top of each iteration except in
`ToolCalls`, which must store one result per pending call first.

```mermaid
stateDiagram-v2
  [*] --> BeforeRequest
  BeforeRequest --> CallModel: request prepared
  BeforeRequest --> Stopping: middleware stop / request over the compaction ceiling
  CallModel --> AfterReply
  CallModel --> Stopping: provider refused the request as too long (once per run)
  AfterReply --> BeforeRequest: middleware retry
  AfterReply --> ToolCalls: reply has calls
  AfterReply --> Ending: reply ended the turn
  AfterReply --> Stopping: length / filter / middleware stop
  ToolCalls --> BeforeRequest: results stored
  ToolCalls --> Waiting: delegation started
  Waiting --> BeforeRequest: outcome / steering
  Waiting --> Stopping: event stream closed
  Ending --> BeforeRequest: steering / middleware / Stop hook / completion guard
  Ending --> Waiting: delegations suspended by steering
  Ending --> Stopping: middleware stop
  Stopping --> BeforeRequest: compaction / recovery / Stop hook
  Ending --> [*]: Completed
  Stopping --> [*]: Stopped
  BeforeRequest --> [*]: Cancelled (any stage but ToolCalls)
```

`Ending` holds what a finished reply leads to (drain steering, wait for suspended delegations,
end-of-run middleware, the Stop hook, the task-completion guard, pruning). Delegations that
steering suspended during a wait (`Turn::suspended_delegations`) still owe the run their results,
so a run that would end with any (not on a restricted mesh turn) moves them into a
`Waiting(WaitCondition { reason: Delegation, .. })` instead of completing, and sets
`Turn::run_end_wait`. The wait (`transition_waiting_for_event`, `wait.rs`) consumes that flag;
under the `any` delegation-wait policy it ends on the first outcome, and `resuspend_unreported`
puts the delegations it did not report back into the suspended set, so the next run end waits
for them again. A new steer during that wait suspends them again as usual. The wait has no
timer: it ends on an outcome, steering or cancellation, and a delegate that goes silent is
cancelled by the orchestrator's stall watchdog (delegation note).

The steering inbox stays open through all of `Ending`'s checks, because each of them can send
the run round again: `ending` drains without closing, and only `Run::complete`, once nothing
continues the run, closes it with `SteeringInbox::close_if_empty` (atomic with a concurrent
push: waiting steering is taken and applied and the inbox stays open; an empty inbox closes),
then reports `RunPhase::Closing` and prunes. Closing earlier made a run that went on (for
example into the run-end delegation wait) refuse every steer while it still reported itself
steerable (issue #1300). A steer that arrives after the close, while the run finalises (pruning,
post-turn snapshot, until `PromptFinished`), is not refused: the session actor queues it
**first** (`SessionActor::queue_late_steer`, on phase `Closing` or on the inbox's `RunClosing`),
so it is the next turn, ahead of input queued earlier, and the client gets a `Queued` receipt
at position 1. So a run reports `steerable` until it ends unless it was cancelled; only a
cancelled run refuses a steer (`RunClosing`). A steer the run accepted and has not applied yet
can be withdrawn by id through `querymt/session/discardQueuedInput` (advertised as
`features.steering_discard`): when no queued input has that id, `SessionActor::withdraw_steer`
takes it out of the inbox with `SteeringInbox::withdraw`, which holds the inbox while the
durable `SteeringDiscarded` (`removed_by_user`) is recorded, so a concurrent drain or close
either took the steer first (`NotPending`) or never sees it, and a failed record leaves it in
place. Only the run's own authority (or the local owner) can withdraw it; anyone else gets
`NotPending`, as for a queued input. `Stopping` holds what a stop leads to (automatic
compaction, stop recovery, the token-limit Stop hook, publication). The step functions are in
`transitions.rs` (`transition_before_llm_call`, `transition_call_llm`, `transition_after_llm`,
`transition_processing_tool_calls`) and `wait.rs`. Every one returns `Result<Step, TurnError>`
(`error.rs`): `TurnError::Provider` carries the provider's error, `Middleware` names the
middleware that failed and keeps its source, `History` carries a failed read or write of the
stored conversation with the store's error as its source, and `Other` wraps anything else. The session
actor classifies a failed run by matching on it (`provider_failure_from_execution_error`).

`transition_before_llm_call` measures the request against the context window from
`KernelContext::context_window(&env.model.profile, ..)`: the window the built provider reports in
its capabilities, else the model catalog's limit (`ModelProfile::context_window`,
`middleware/state.rs`). The `context` hook receives that window. The request that is about to go
out is sized by `RequestFit::assess` (`transitions.rs`), not from the usage the previous reply
reported, because that leaves out the tool results appended since. The kernel's `RequestBudget`
resolves the policy and reserve; the pure ceiling and output-fit arithmetic lives in
`querymt-agent-services` (`session/context_budget.rs`):

- **Prompt**: `PromptSize` is the provider's own count of the run's last request
  (`Turn::prompt_basis`: input plus cache reads and writes, set after each counted reply, `None` before the
  first one and after a compaction) plus an estimate of only what was appended after it. The estimated part is
  scaled by the session's margin (`Calibration`, `SessionRuntime::token_calibration`, so it outlives a run): at least 1.15 and at most
  1.5, learned from each counted request (up at once, down slowly) and raised a step by a refused request. A
  request that shrank below the counted one (a context hook dropped messages) is all estimated.
- **Output reservation**: `output_reserve` is the per-request `max_tokens` the provider honours, else the
  session's initial output cap.
- **Ceiling**: `ceiling` is the prompt size at which the request is compacted first. It is at most the usable
  window (99%) less the reply room (at least `OUTPUT_MIN`, and a reservation that cannot be fitted down). When the
  run can compact (`compaction.auto`, not a restricted mesh turn) it is also at most the context middleware's
  `compact_at_percent` share of the window and the window less `output_headroom` (at least 16,000 tokens on a
  window that can spare them). Otherwise only the hard limit stops a request. A window set by hand or published by
  the model is real; the middleware's fallback window (0 is none) is planned with but the output is never fitted
  to it.

The announcement resolves the window through the same provider-or-catalog lookup and constructs
`RequestBudget` with default generation options, so a one-off request override does not change the
reported session point. `compact_at_tokens` records it on `ProviderChanged` as tagged `compact_at`
(absent = unknown, `disabled` = auto off, `at` = tokens). A positive point requires the window and
resolved profile; an explicit auto-off does not. ACP sends `_meta.querymt.compactAtTokens`
(positive integer, JSON `null`, or omitted) on `usage_update` and the model-change
`session_info_update`. A restricted turn is not published as off.

A request at or above the ceiling is stopped before it is sent (`Stopping` with `StopType::ContextThreshold`);
the message names the counted and estimated parts, the margin, the reserve and the ceiling. Otherwise
`fitted_options` lowers the output cap (the request override, else the session's initial cap) to the room the
prompt leaves (`fit_output`), never raising it and only for a provider that takes a per-request `max_tokens`;
with no known cap the provider keeps choosing its own.

A request the provider refuses as too long (`LLMError::is_context_overflow`, also when it arrives as a stream error
or when a replacement stream fails to open, as long as no attempt of the request committed output) is answered once
per run (`TurnBudgets::take_overflow_recovery`) by raising the margin
(`note_overflow`) and stopping with `ContextThreshold`, so the run compacts and sends a smaller request
(`fail_llm_call`, `fail_stream`). That needs `compaction.auto` and no restricted mesh turn; a second refusal in the
same run, a refusal after output reached the client and every other failure map to their usual error
(`map_failed_llm_call`). Output counts as reached the client once any attempt of the logical request streamed it
(`request_output_seen`, not only the attempt that failed); response metadata alone (`response.created`,
`message_start`) only opens the response and does not (`stream_chunk_commits_output`). Usage that metadata
carries is still charged to the attempt, even when the accumulator rejects the chunk.

The labels that events and hooks carry are enums deriving `strum::IntoStaticStr`:
`SteeringBoundary`, `ContextTrigger`, `StopHookKind` and `ExecutionOrigin`.

Source: `crates/agent-kernel/src/agent/execution/stage.rs`, `crates/agent-kernel/src/agent/execution/error.rs`,
`crates/agent-kernel/src/agent/execution/transitions.rs`, `crates/agent-kernel/src/session/context_budget.rs`.

## Run slot

`SessionActor` holds `run: RunSlot` (`Idle` or `Running(ActiveRun)`) and a generation counter that
advances with each run, so a stale `PromptFinished` is ignored. The run's cancellation token is
`ActiveRun::cancellation`; an idle session has nothing to cancel. `SessionActor::start_run` is the
only place that fills the slot, for interactive, queued and scheduled prompts alike: it emits
`RunStarted` with the origin's label, spawns the execution task and one forwarder for the run's
phase. The run's `ExecutionOrigin` (`Interactive` or `Scheduled { .. }`) gives the `RunStarted`
label and decides what the run emits when it ends (an interactive run replies once its last event
is delivered, a scheduled run emits `ScheduledExecutionCompleted` or `ScheduledExecutionFailed`);
its `Completion` carries the reply and the queued input id. The execution runs under
`execute_prompt_guarded`, which turns a panic of the run into its failure (`run panicked: ...`):
everything that ends a run (reply, scheduled terminal events, `PromptFinished`) comes after
the execution returns, so a panic that escaped would leave the slot, the lease and the queued
prompts waiting for a run that is gone. This relies on `panic = "unwind"`. The run reports through a `watch` channel carrying a `RunSignal`
(phase and a revision), so a burst of changes reaches the actor as the latest phase.

Source: `crates/agent-kernel/src/agent/session_actor.rs`, `crates/agent-kernel/src/agent/turn_control.rs`.

## Run state: one owner per lifetime

The state of a run is split by mutability in `crates/agent-kernel/src/agent/execution/turn.rs`:

- `TurnEnv` is everything fixed for the run: session id, run id, the turn-pinned
  `SessionHandle`, the resolved model (`ResolvedModel`: the provider and its profile of
  capabilities, output caps and configured effort), tool configuration, cancellation token,
  steering inbox, cycle accounting and the run's `ToolSet`. It is built once the model is
  resolved, with one struct literal in `execute_prompt_inner` (`session_actor.rs`), so a
  missing field is a compile error and a `TurnEnv` always has a model; step functions take
  it as `&TurnEnv`, including the concurrent tool wave. For a prompt the model is resolved
  after the prompt is stored (a provider failure leaves the prompt in the history, takes no
  pre-turn snapshot and runs no middleware hook), so the steps before that (the
  `UserPromptSubmit` hook, which runs before the model is resolved, repository-knowledge
  orientation, storing the prompt) use the session's handle and locals, not a `TurnEnv`.
  Native `/compact` resolves the model once, without a retry, but a provider that cannot be
  built does not end it yet: the env then holds `ResolvedModel::unavailable`, and
  `compact_history_with` runs the `pre_compaction` hook first. A summary from the hook is
  stored without any provider, and so is a compaction policy that names another working
  provider; only a summary that has to come from the session's own provider fails with the
  provider-initialization error, before `CompactionStart`. What the run offers the model is not part of the
  model: the tools are collected for every request from the live MCP snapshot, so an MCP
  server's `tools/list_changed` takes effect between two requests of one run.
- `Turn` is everything that changes while the run executes: the `RuntimeContext`
  (active task, intent), the run objective, the `History`, the statistics, the queued
  notices, the request overrides, delegations suspended by
  steering, the repository-knowledge delivery budget, budget warnings, the pre-turn
  snapshot (`PreTurnSnapshot`: `None`, `Pending(task)`, `Ready(snapshot)`) and
  `TurnBudgets`, the counters that bound the run (Stop-hook continuations per reason,
  completion-guard and stop-recovery counts, model requests, the last compaction and
  progress-review positions, the one overflow recovery) and `prompt_basis`, the provider's count of the last
  request. It has one owner, the loop, and is borrowed `&mut` by the
  steps that change it. It holds no lock, atomic or cell, so a new run starts from
  `Turn::new` and nothing run-scoped is reachable from another session or a later run.
- The model is not run state: it never changes. It is `TurnEnv::model`, resolved by
  `execution::resolve_model` (`stage.rs`) under the `provider_init` retry, cancellable while
  it waits and while the provider opens (the synchronous `from_config` runs on a blocking
  thread, see `open_provider` in `session/provider.rs`, so a cancel is seen without waiting
  for a model load); `Run` holds only the middleware stack and the event receiver. Capabilities are
  read from `env.model.profile` at every place in the run loop, never from the provider.
- `SessionRuntime` keeps only session-scoped caches and grants (session grants, MCP tool
  state, accounting, cache prefix, the token-estimate calibration) behind short synchronous locks.

A tool wave shares `&TurnEnv` and `&Turn`: `execute_prepared_tool_call` only reads the
run's `RuntimeContext` store and active task, and writes (progress entries, artifacts,
delegations) go to the session store, not to `Turn`. Anything a wave produces for the run
(`snapshot_part`, `hook_contexts`) comes back in its `ToolResult` and is folded in after
the wave. `Turn` must stay `Sync` for that; `DelegationRecovery` wraps its future in a
`SyncWrapper` for this reason.

Source: `crates/agent-kernel/src/agent/execution/turn.rs`, `crates/agent-kernel/src/agent/session_actor.rs`.

## History: one writer, one projection

The run holds the messages the session store holds (`History` over `Vec<AgentMessage>`,
`turn.rs`). `History::load` reads them once, where the run is set up
(`execute_prompt_inner`); the loop, the native `/compact` and compaction read the run's
history and never the store. `History::commit` is the only way to grow it, the prompt of
the run included: it writes each message to the store and appends it only after the write
succeeded, so a request never carries a message the store does not hold and a failed write
fails the run. Undo/redo snapshot records are the one other write (`store_snapshot_record`):
they are not conversation and a load drops them. Everything the run reads from the history
(the tool baseline in effect, the latest mode reminder, the number of user turns) is looked
up in the messages when asked; nothing is cached in a field beside them. After a compaction
boundary was committed, `History::keep_effective` drops what it closed, as a load would.

`querymt_agent_core::projection::project_request` is the one place a stored history becomes
the messages of a request: a notice is user text, a tool baseline is the request's tool list
and never a message, a tool change after the baseline in effect is a message only for a
provider that takes them, native provider output is replayed only to the target it came
from, and prompt content is cut at the size limit. `projection::tool_baseline` is the one
lookup of the baseline in effect (the projection, `tool_history::offered` and the origin
check all use it). A model request, a compaction request and every token estimate
(`pruning::estimate_history_tokens`, with the provider's `tool_updates`) read the history
through the projection, so what a reload would send is what the run sends. Cache hints are
put on the messages as they are sent (`cache_hints.rs`), after any context hook.

The identity native replay is checked against is `SessionHandle::output_target(&env.model, …)`.
The session store records no protocol or endpoint, so it comes from the provider:
`ChatProvider::output_provenance` is what the provider stamps on its output for the
configuration it was built with (OpenAI in Responses mode, xAI on its Responses path and
Codex state it), read once into `ResolvedModel::provenance`. A reply stamped at another
endpoint is therefore sent in portable form. A provider that states nothing (Extism plugins,
remote and mesh providers, OpenAI in Chat Completions mode) falls back to completing the
identity from the latest stored output of the same provider and model, which is a gate and
not proof of the endpoint configured now; the provider re-checks every output's provenance
against its own configuration where it can.

Skipped results of a batch that steering interrupted are committed before the steering that
skipped them (`commit_steering` with the results as `preceding`), so the stored order is the
sent order. `commit_steering` persists the steering `PromptReceived` event with the per-block
`UserPromptBlock` events as ephemeral announcements (`emit_event_persisted_announced`): they take
the sequence numbers right before it and are published only once it is persisted, so a failed write
publishes no prompt blocks. The run does not reload its history when it completes: it already holds what a
load would give it. `TurnStack::stopped` drops what the middleware queued while consulted
when none of them recovers, so the loop and the test rigs share that rule.

Source: `crates/agent-kernel/src/agent/execution/turn.rs`, `crates/agent-core/src/projection.rs`,
`crates/agent-kernel/src/agent/execution/cache_hints.rs`.

## Tool-call lifecycle

Each call is prepared, then executed (`crates/agent-kernel/src/agent/execution/tool_calls.rs`).

1. Preparation rejects invalid outer JSON before any hook or permission check; it never
   degrades to empty arguments.
2. Arguments are normalized to *effective* arguments, pre-tool hooks run, a hook may
   replace the input or block the call, then the arguments are validated against the
   tool schema.
3. Execution emits the start event, optionally snapshots the workspace, checks the
   permission (a pre-tool hook's `allow` needs no approval, its `ask` always does,
   otherwise the session's permission lists decide), runs the tool, runs post-tool
   hooks on the complete output, and only then truncates the model-visible output
   (`truncate_model_tool_output`: the tool's own `truncate_result` when it has one, as `shell`
   does to keep the end of its output, otherwise the first lines and bytes). The resolved
   `ToolTarget` decides: only a built-in target uses its own cut and hint, so an MCP or
   provider tool that shares a built-in's name gets the generic cut.
   Every `ToolCallStart` gets exactly one end event, also when the run is cancelled
   mid-call.
4. Hook context contributions travel with the `ToolResult` and are stored after all
   result blocks, so call/result adjacency in the provider protocol is preserved.

A result that a hook blocked, suppressed or redacted must never regain information
through later enrichment.

A tool that asks the user (an elicitation, e.g. the `question` tool or a skill approval) goes
through the call's `ElicitationRelay`: it registers the form as pending, journals
`ElicitationRequested`, forwards the answer to the tool and journals `ElicitationResolved`. That
event's `selection` is set only for question forms (source `builtin:question`): every answer of
the `q0`, `q1`, … keys in question order. Other forms' values are never recorded as a selection.

## Parallel waves

All calls of one model response are planned by `plan_waves`
(`crates/agent-kernel/src/agent/execution/wave_plan.rs`), a pure function. Calls in one wave never conflict
on file access and may run concurrently; waves run one after another. A call that is not
`ParallelSafe` is a barrier and runs alone; no call moves across a barrier. Of two
conflicting calls the earlier one in model order lands in the earlier wave.

## Retry

Two retry paths, non-streaming request retry and stream recreation, share one
attempt budget, one backoff calculation and one set of events. Both live in
`crates/agent-kernel/src/agent/execution/llm_retry.rs`. Which errors are transient is decided by
`LLMError::is_retryable()` in the `querymt` crate; read it there rather than from this
note.

- **Non-streaming calls** share one loop with three entry points. `call_chat_with_retry`
  is the model request (`transitions.rs`): every attempt is also reported on the
  request's span (`RequestAttempts`). `call_chat_with_retry_if` lets the caller narrow
  which errors are retried and mark a returned reply as a rejected output (reported, never
  retried here); compaction uses it to never resend after a request timeout
  (`session/compaction.rs`). `call_with_retry` is for work that is not a request attempt,
  such as `provider_init` (`stage.rs`). The configured `max_retries` (read through
  `max_attempts()`, at least 1) counts the first request, so the default of 3 means three
  requests in total.
- **Streaming calls** rebuild the stream on failure (`handle_stream_failure`, a
  `StreamRetryBudget`). A recreation spends both `max_stream_retries` (default 2) and one
  of the shared `max_attempts`. If output was already emitted the retry still happens and
  may repeat visible text (`TODO(stream-retry-safety)`).
- **Delay** (`retry_delay_secs`): the provider's retry hint when present, capped at
  `max_wait_secs` and not jittered; otherwise a base wait times `backoff_multiplier` to the
  power of (retry number minus one), with proportional jitter (`jitter_ratio`), capped at
  `max_wait_secs`. The base is `transport_wait_secs` (default 10) for failures the provider
  never answered (`LLMError::Transport`, `HttpError`, `IoError`: connection failure,
  timeout, broken or undecodable stream) and `default_wait_secs` (default 60) for
  everything else, including `PluginError`, whose cause is unknown. The first retry waits
  the base.
- **Events:** each wait emits `RateLimited` or `LlmRetryWait` (streams also
  `StreamRecovering`) and each resume `RateLimitResume` or `LlmRetryResume`. The wait is
  a `select!` against the cancel token, so cancelling during a delay ends the turn
  without another attempt.

## Compaction

`crates/agent-kernel/src/agent/execution/maintenance.rs` holds both history maintenance
steps; the stages call them at different points (`stage.rs`). **Pruning**
(`run_pruning`) runs when a run completes in `Ending`, when `pruning.enabled` and the run
is not a restricted mesh turn; a failure is only logged. **AI compaction**
(`run_ai_compaction`) runs in `Stopping` for a `StopType::ContextThreshold` stop when
`compaction.auto` is on (again not on a restricted mesh turn); success continues the run
at `BeforeRequest`, and a failure falls through to stop recovery. Automatic compaction is
allowed once between two main model requests (`TurnBudgets::mark_automatic_compaction`);
a second attempt without progress fails the run with an explicit message instead of
looping. Post-compaction hooks may add context for the new window. A boundary clears
`Turn::prompt_basis`, so the next request is sized from scratch, and queued notices that the compaction made stale
are not carried over: the agent-mode reminder and the compaction continuation (stored again as needed) and a
context-usage warning (it described the context just emptied).

The summary request has to fit the window of the model that writes it, which may not be the session's.
`summarize_history` builds a `SummaryFit` (`summary_fit()` in `maintenance.rs`) from that model's window (the provider's
capabilities, else the catalog's; none known sends the history as it is), the session's margin when the summary model
is the session's own (else the uncalibrated minimum), and the least of the catalog's output limit and the configured
`max_tokens` (`CompactionModel::output_caps`). `CompactionService::process_fitted` (`session/compaction.rs`) then
shortens the history only as far as needed (`session/summary_fit.rs`): long tool outputs cut to head and tail, every
tool output replaced by the pruning placeholder, then whole oldest exchanges dropped (never splitting a call from its
result; the newest exchange and a leading summary stay). For a provider that takes a per-request `max_tokens` it caps
the reply (up to 16,000 tokens) to the room left (`reply_cap`), so the reserve may be clipped to keep room for the
history. A provider that does not sets aside its whole configured cap, so `prompt_target` reserves all of it (the
`output_limit`, else the summary's own cap) and a cap that fills the window leaves no room for history. A provider
that still refuses the request as too long gets one at 85%, 70%, 50% and 35% of the size it refused. A
summary written from a shortened history carries a `<summary_coverage>` note saying what its writer did not see and
that the session it was written in still stores it (`session_history`, in that session).

The compaction request goes where `[execution.compaction]` `provider` / `model` say, resolved by
`SessionHandle::compaction_target` / `build_compaction_model` (`session/provider.rs`): neither set is the session's own provider;
`model` alone is that model on the session's provider and node; `provider` needs a `model` (refused when the
configuration loads, and by `compaction_target` for a configuration built in code). It is resolved in two steps:
`compaction_target` names the pair (no provider is built; `compact_history` runs it before the hooks so
`pre_compaction` / `post_compaction` carry the compaction `provider` and `model`, and a policy with a `provider`
but no `model` is refused before `CompactionStart`; a policy that names neither is valid and uses the session's
model), then `build_compaction_model` builds the provider and its billing basis, only when no `pre_compaction`
hook supplied the summary. The run's cancellation stops that build (the compaction then ends with a cancelled
`CompactionFailed`), a request in flight and the stream it reads, and a summary that finishes after a cancel is
not stored. The same pair gives the ledger its provider, model and
billing basis, so the request, its accounting attempts and its span name one model. Compaction and the worktree
handoff summary share one pipeline, `summarize_history` (`maintenance.rs`): `pre_compaction` hook, model or hook
summary, validation, active-task section, `post_compaction` hook, final validation. `compact_history_with` adds the
compaction events and the boundary commit; the handoff summary (`summarize_in_runtime`) passes trigger `handoff`,
one fresh `turn_id` for both hooks, the owner's stored active task and a maintenance-cycle ledger, and emits no
compaction events. A `pre_compaction` block ends the handoff with `summary_blocked`; an owner whose latest
compaction summary is current (`request_follows(..).answered` is `CompactionSummary`) has that summary seeded with
no hook and no request. A delegation handoff seeds a summary the same way and adds a `<handoff_coverage>` block when
it is a shortened one (see [delegation.md](../../agent-delegation/knowledge/delegation.md)). It registers with `LocalAgentHandle::admin_cancels` (`handle/admin_cancel.rs`) for the owner
session, because the owner's actor is unloaded and `session/cancel` finds none: `cancel` stops the step (token plus
a `select!` against provider building and against the request) and the handoff ends with `summary_cancelled`.

Related: [sessions.md](../../agent-services/knowledge/sessions.md) for the stored history and the compaction layers,
[tools.md](../../agent-services/knowledge/tools.md) for scheduling inputs, [repository-knowledge.md](../../agent-knowledge/knowledge/repository-knowledge.md)
for card delivery that hooks into this loop.
