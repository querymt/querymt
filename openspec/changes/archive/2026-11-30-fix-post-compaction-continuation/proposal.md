# Proposal

## Why

A `coder` delegate (session `01a22609-…`, delegation 112, `anthropic/claude-sonnet-5-5`) compacted its history automatically and then failed on its next request. That request was `[user: compaction prompt, assistant: summary]`, which ends on an assistant message. Anthropic rejected it as unsupported assistant prefill (`invalid_request`, not retryable). The delegation failed one second after a good summary of nearly finished work was stored. The planner re-delegated by `handoff_from`, but the new delegate started without that summary.

The same failure happened again in the same planner while this change was being written (delegation 121, session `01a22679-4caf-…`, re-delegated as 122), and earlier in session `019cdd8e-…` (`claude-opus-4-6`). In every case the delegate stored `compaction_request (user)`, `compaction (assistant)`, `tool_baseline (user)`. The tool baseline has role User but is never sent as a message, so the stored history looks like it ends on a user turn while the request does not.

The request ended on the summary because automatic compaction is the only "continue the run" path that queues no user-role notice. The Stop hook, the task-completion guard and the token-limit Stop hook all queue one. A user turn after the summary existed only by accident: a re-queued mode reminder, restored repository cards, notices left pending, or a request tail. Other providers handle the same shape in their own ways:

- llama-cpp keeps writing the summary (`add_generation_prompt` is off when the last message is not a user message).
- OpenAI Chat Completions and Responses accept a turn with no instruction. Codex sessions in the local store sent 2-message post-compaction requests that were accepted silently.
- Mistral and Google behaviour was not verified. Mistral is believed to reject a trailing assistant message without `prefix: true`.

The call-path analysis found further defects in the same area:

- The two compaction triggers handle unsent notices differently.
- No check runs on the shape of the outgoing request.
- Context hooks are told a compacted request follows a `user_prompt`.
- The handoff summary skips the compaction hooks.
- The delegation-brief shortcut that reuses a compaction summary almost never applies.
- A delegation handoff discards the previous delegate's summary.

## What Changes

- **Automatic compaction continues with a stored notice.** After an automatic compaction, the run stores a continuation notice (new notice source `compaction`) before its next request. The notice is merged with any other queued notice into one user message. This follows the pattern of the other continuation paths, holds for every provider, and needs no provider code. Manual `/compact` stores no continuation notice.
- **Restored repository cards stay at the boundary.** Cards restored after a compaction are still committed as one user message right after the summary, so they are never lost when a run ends before its next request. The continuation and any other notices follow as one more user message. Two consecutive user messages are already allowed by the notice contract (providers merge adjacent user messages).
- **Unsent notices survive compaction under both triggers.** Notices stored for a request that was never sent (the case where the prepared request is over the context window) are carried past the boundary verbatim, the same as notices still in the queue when the step-start threshold fires. They are no longer folded into the summary.
- **Every model request ends with a user turn (runtime check in three layers).** The run is never failed for this shape. It is repaired and reported:
  - A context hook whose replacement messages newly end on an assistant message is rejected like any other invalid replacement, with a control notice. User hook code never trips an assertion.
  - After the queued notices are stored, a stored history whose request would follow a compaction summary or an assistant reply without tool calls gets a stored continuation notice. This is an internal bug, so it logs an error, emits an error notice event clients can see, and trips a debug assertion.
  - After the request tail, a request that still does not end on a user message gets a request-scoped continuation (never stored), an error log and the error notice event. This is the last line of defence.

  The provider is never asked to continue an assistant message.
- **One definition of "what the next request follows".** A single helper on the stored history classifies the last message the request answers: user prompt, tool results, compaction summary, notice, or assistant reply. Tool records are skipped. The context-hook trigger, the tool-change gate, the delegation-brief shortcut and the new request check all use it.
- **BREAKING (hooks): new context hook trigger `after_compaction`.** The context hook's `trigger` is `after_compaction` for the first request after a compaction boundary. It was `user_prompt`.
- **BREAKING (hooks): worktree handoff summaries run the compaction hooks.** A `/worktree handoff` summary (every management surface) goes through the same pipeline as `/compact`:
  - `pre_compaction` can block it or supply it. A block refuses the handoff with `summary_blocked` and creates nothing.
  - `post_compaction` can append to it.
  - The active-task section is added.
  - The hooks receive the new `trigger` value `handoff`.
  - When the previous owner's latest compaction summary is current (nothing but notices or tool records follow it), that summary is reused and no request is sent.
- **Delegation brief reuses a current compaction summary.** The shortcut that reuses the parent's latest compaction summary for the planning brief now applies whenever only notices or tool records follow it. It previously required the summary to be literally the last message.
- **Delegation handoff seeds the latest compaction summary when the work is being continued.** A delegate that takes over a worktree by `handoff_from` starts with the previous owner's latest compaction summary when one exists and either the previous owner's delegation failed or was cancelled, or the new delegate runs the same agent as the previous owner. No model request is made. When messages follow that summary, the seeded text says so. The ownership-transferred event reports `summary_seeded = true` in that case. A handoff to a different agent after a completed delegation (for example coder → reviewer, 7 of the 9 handoffs in the incident planner) is unchanged, because the summary's objective is the previous agent's.

## Non-goals

- **No provider changes.** No provider's request conversion changes, and no `assistant_prefill` capability is added. Prefill is not a feature QueryMT uses. The runtime guarantees the request shape for all providers.
- The double `auto_compact` check (the context middleware copies `[agent.execution.compaction] auto`, and the stop stage checks it again) is kept. The pre-dispatch window check does not go through middleware, so both gates are needed.
- The retry classification of `invalid_request` is unchanged; it stays non-retryable.
- No LLM summary for a delegation handoff whose previous owner never compacted.
- No change to manual `/compact` beyond sharing the summary pipeline with handoff.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `run-history-consistency`: requests end with a user turn, automatic compaction stores a continuation notice, unsent notices survive compaction, and restored repository cards stay at the compaction boundary.
- `session-compaction`: the context hook reports `after_compaction`, and handoff summaries run the compaction hooks with trigger `handoff` and reuse a current summary.
- `agent-delegation`: the planning brief reuses a compaction summary followed only by notices or tool records.
- `git-worktree-workspaces`: a delegate handoff successor that continues the previous owner's work is seeded with its latest compaction summary, and an ownership-handoff summary can be refused by a `pre_compaction` hook or reused from a current compaction summary.
- `isolated-delegation`: a delegation by worktree handoff that continues a failed or cancelled delegation, or runs the same agent, starts with the previous delegate's latest compaction summary.

## Impact

- **Packages:**
  - `querymt-agent-core`: new `NoticeSource::Compaction`, and a "what the request follows" helper in the projection module.
  - `querymt-agent-runtime`: execution maintenance, stage, transitions, tool history; hooks engine (context replacement validation); delegation summarizer and core; handle `ext_worktree_ops`; session materializer.
  - `querymt-agent-services`: worktree ops `HandoffHost` summary outcome (`summary_blocked`).
  - `querymt-agent` is checked as the facade.
  - No feature-gated code changes (the auto-compaction path is skipped on restricted mesh turns, as before). Validate with the CI feature sets (`cargo t-runtime`, `cargo t-core`, `cargo t-services`, `cargo t-agent --no-run`).
- **Persisted state:**
  - A new stored notice source value `compaction` in message parts. Older builds load it as `unknown` and still send its text. No migration.
  - Eligible delegation-handoff successors now store a seeded compaction pair.
- **Hook behaviour (BREAKING):**
  - context hook `trigger` gains `after_compaction`;
  - `pre_compaction`/`post_compaction` now also run for worktree handoff summaries, with `trigger = "handoff"`.
  - Hooks that match these values exhaustively must be updated. Document this in `docs/docs/agent/hooks.md` and in CHANGELOG "Unreleased".
- **ACP / extension error codes:** worktree handoff gains the refusal code `summary_blocked`. `summary_seeded` on `WorktreeOwnershipTransferred` can now be `true` for delegation handoffs. The event shape is unchanged.
- **Public Rust API:** `HandoffHost::summarize` (querymt-agent-services) can return the blocked outcome. The new `NoticeSource` variant is additive (`#[non_exhaustive]`).
- **No change:** provider wire shapes, the Extism contract, the TOML config, the DB schema, Python bindings, typeshare types.
- **Clients:** a new error `HookNotice` can appear when the runtime repairs a request shape; it reaches clients that advertise the ACP `notices` capability as an error `Notice` (live only, like every `HookNotice`). Delegate sessions can open with a seeded compaction that has no live compaction events: clients build compaction rows from `compaction_*` events, so a seeded pair shows no compaction row, as for a `/worktree handoff --summary` successor today. No querymt-gpui code changes: it does not branch on notice source or the handoff refusal code, does not advertise `notices`, and does not render a stored compaction. The querymt-desktop follow-up (showing `summary_blocked` and seeded summaries) is dropped.

## Delivery

The failure recurred while this change was planned, so it is delivered in two steps from one change:

1. Task groups 1–3 (shared classification, continuation notice and carry-over, request-shape check) land first as their own PR. They fix the incident and carry the `after_compaction` breaking change only.
2. Task groups 4–6 (handoff summary pipeline, brief reuse, delegation-handoff seeding) follow. They carry the hook breaking changes and `summary_blocked`.
