# Proposal

## Why

A whole-change review of `add-model-recipes` (session `01a257f3-642d-73bf-b931-a86a8d76df30`, 2026-12-09) ran `cargo t-runtime 2>&1 | tail -6`. The shell tool shows nothing until the command exits, the Mac slept during the run, and the activity watchdog cancelled the delegation after 600 seconds without an event. Three things made that worse than it had to be:

- The cancellation reason reached the parent model without saying that the delegate's worktree was retained or how to continue in it. The model retried the delegation without `handoff_from`, so a second worktree was created from the same commit, and the first stayed behind with no changes in it.
- Two delegate worktrees could not be removed after their results were merged, because `.pytest_cache/` ignores itself with an inner `.gitignore` and every file inside counted as an ignored file.
- The `shell` tool never says it is still running, so a long quiet command looks exactly like a stalled delegate, and it has no limit of its own, so a hung command would hold a turn for good.

Models pipe long commands through `tail` to keep the context small. Telling them not to would cost tokens on every long check, so the tool has to cope with it instead.

## What Changes

- The `shell` tool emits a transient progress event every 10 seconds while a command runs. The watchdog needs no change: any event of the delegate restarts its clock.
- The `shell` tool takes an optional `timeout_secs` (default 1800). On expiry it kills the command and its children and returns the output so far as an ordinary result.
- A `shell` result over the tool output limits keeps its end instead of its start: the exit status and the last lines of stdout and stderr as valid JSON, the complete output saved as plain text. The generic byte cut no longer splits a character or returns less than the limit.
- A new `Tool::truncate_result` hook lets a tool cut its own result; the default keeps the generic head cut for every other tool. The Desktop shell card accepts the envelope followed by the truncation notice.
- The `delegation_cancelled` reason of an isolated delegation, and the failure message of a failed one, says what became of the worktree. A retained worktree is named with the delegation id to pass as `handoff_from`. A fresh worktree the delegate never changed is removed, and the reason says a retry starts from a new worktree. A worktree taken over by `handoff_from` is never removed on cancel.
- `.gitignore` ignores `.pytest_cache/`, `.ruff_cache/`, `.mypy_cache/` and `.hypothesis/` as whole directories.
- The `coder-team` orchestrator prompt tells the orchestrator how to retry a cancelled or failed delegation, and the reviewer prompt covers a retried whole-change review.

The retry is still chosen by the delegating model. The runtime does not reuse a worktree on its own, because a retry may deliberately start fresh; it makes the right choice visible in the text the model reads.

## Impact

- **Behaviour change:** a `shell` command that runs longer than 30 minutes is now killed and returns a partial result.
- **Behaviour change:** over-long `shell` output now keeps its end rather than its start, and the 2000-line limit now applies to it (before, the whole result was one line).
- The watchdog and its configuration are unchanged: an MCP tool that stays silent for longer than `wait_timeout_secs` is still cancelled.
- Specs: `agent-delegation` (cancellation reason, worktree outcome) and the new `shell-tool`.
- Code: `crates/agent-services/src/tools/{tool.rs,builtins/shell.rs,builtins/helpers.rs}`, `crates/agent-kernel/src/agent/execution/tool_calls.rs`, `crates/agent-delegation/src/core.rs`, `crates/querymt-gpui/src/session/result_view.rs`; docs and the `coder-team` example.
