# QueryMT Agent - Hooks

Hooks let you run configured local commands at specific points in the agent lifecycle. They are useful for policy checks, audit logging, approval automation, ordered tool input and result transformation, non-destructive request projection, compaction control, delegation control, and stop-time validation.

## Overview

Hooks are configured at the agent/profile level through `[agent.hooks]`. A hook command receives JSON on stdin and returns JSON on stdout. QueryMT validates the wire format with generated schemas.

Hooks are a good fit for:

- enforcing local tool policies without recompiling QueryMT
- review or planning profiles with stricter approval rules
- custom shell safety checks
- stop-time verification before a turn ends
- schema-backed lifecycle command hooks

## Security Model

Hooks execute arbitrary local commands.

- Hooks run whenever an agent config declares any; set `enabled = false` under `[agent.hooks]` to switch them off.
- Use hooks only in trusted agent configs or profiles.
- Hook commands receive prompt and tool metadata on stdin.
- For now, QueryMT supports config/profile-level hooks only (`[agent.hooks]` and `[[delegates]]` `hooks`).
- Automatic `~/.qmt/hooks` or project `.qmt/hooks` discovery is not implemented yet.

## Configuration

Hooks are configured under `[agent.hooks]`.

```toml
[agent]
provider = "anthropic"
model = "claude-sonnet-4-5-20250929"
cwd = "."

[agent.hooks]
enabled = true

[[agent.hooks.pre_tool_use]]
matcher = "^shell$"

[[agent.hooks.pre_tool_use.hooks]]
type = "command"
command = "sh ./hooks/check-shell.sh"
timeout_sec = 5
id = "shell-policy"
status_message = "Checking shell command"
additional_context_limit = 2500

[[agent.hooks.pre_compaction]]

[[agent.hooks.pre_compaction.hooks]]
type = "command"
command = "sh ./hooks/check-compaction.sh"
timeout_sec = 5

[[agent.hooks.pre_delegation]]
matcher = "^coder$"

[[agent.hooks.pre_delegation.hooks]]
type = "command"
command = "sh ./hooks/check-delegation.sh"
timeout_sec = 5

[[agent.hooks.stop]]

[[agent.hooks.stop.hooks]]
type = "command"
command = "sh ./hooks/stop-verify.sh"
timeout_sec = 5
```

Because hooks live in `[agent.hooks]`, they work well with QueryMT profiles. For example, a review profile can enable stricter `stop` hooks while a coding profile can enable shell-policy hooks. See `crates/agent/examples/confs/hook_guarded_coder.toml` and the companion scripts in `crates/agent/examples/hooks/` for a complete runnable example.

Handlers may also invoke an already-connected MCP tool directly:

```toml
[[agent.hooks.context]]

[[agent.hooks.context.hooks]]
type = "mcp_tool"
id = "memory-retriever"
server = "memory"
tool = "retrieve_context"
timeout_sec = 10
input = { query = "$event.model", messages = "$event.messages" }
```

MCP hook handlers are bound to both `server` and `tool`, bypass the model-visible tool loop, and therefore cannot recursively trigger tool hooks. Template strings must be exact `$event.<field>` paths into the event payload; arbitrary interpolation is not supported. MCP handlers currently require an execution-scoped event (`pre_tool_use`, `permission_request`, `post_tool_use`, or `context`) where connected tool state is available. The MCP tool's text content is parsed with the same output contract as a command hook.

### Matchers and paths

- A tool matcher is a regex that may match the plain tool name (`place_order`) or the server-qualified name (`ibkr.place_order`) for MCP tools. An invalid regex fails the config load instead of silently never matching.
- Hook commands run in the session's working directory. Use `$QMT_PROFILE_DIR`, the folder of the config file the hooks came from (not set for inline configs), to reference scripts: `command = "sh \"$QMT_PROFILE_DIR/../hooks/check-shell.sh\""`.
- `pre_tool_use` and `post_tool_use` input carries `mcp_server` (`null` for built-in tools).

### Failure behavior

- A failing, crashing or timed-out `pre_tool_use` hook blocks the call (fail closed).
- A failing `post_tool_use` hook cannot undo a call that already ran: the tool result is kept and a `hook_notice` is emitted, so the model does not retry an action that took effect.

### Asking the user

A `pre_tool_use` hook may print `permission_decision: "ask"` with a `permission_decision_reason`. QueryMT then shows the user a permission prompt with the reason as its title and "Allow once" / "Reject" options, whatever the approval lists say, and runs the tool only after "Allow once". An earlier "Allow for this session" does not satisfy it. Reject, cancel, timeout (`[agent.permissions] timeout_sec`) or a transport failure all mean the tool does not run. `permission_decision: "allow"` skips the prompt even for tools listed in `[agent.permissions]`. See [Tool approval](configuration.md#tool-approval).

### Delegate hooks

A `[[delegates]]` entry accepts `hooks`, a table with the same keys and validation as `[agent.hooks]`:

```toml
[[delegates]]
id = "coder"
provider = "anthropic"
model = "claude-sonnet-4-5"
tools = ["shell", "edit"]

[[delegates.hooks.pre_tool_use]]
matcher = "^shell$"

[[delegates.hooks.pre_tool_use.hooks]]
type = "command"
command = "sh \"$QMT_PROFILE_DIR/hooks/check-shell.sh\""
```

- Every session of the delegate runs these hooks, with the same inputs, outputs and failure behavior as the root's. This holds for shared and isolated delegations and for a delegation by `handoff_from`: the hooks of the delegate that was asked for run, not those of the delegate whose worktree it continues.
- Hook commands run in the delegate session's working directory, so an isolated delegate's hooks run in its worktree checkout. `QMT_PROFILE_DIR` is the configuration file's folder.
- Hooks can implement rules a mesh peer's grant does not know, so a delegation that comes from a mesh peer is refused when the root or the target delegate has active hooks.
- A delegate does not inherit `[agent.hooks]`: the root's hooks are written for the root's tools. A delegate without `hooks` runs none.
- An invalid entry (unknown event, invalid matcher regex, empty command) fails loading with an error naming the delegate.
- `querymt/agents/add` refuses `hooks` with the error "`hooks` is only supported for configured delegates" and leaves the roster unchanged, because hooks run commands on the host. `.agents` profiles do not declare hooks either.

## Hook Command Protocol

Each command hook:

- runs as a local process
- receives one JSON object on stdin
- returns one JSON object on stdout
- may return an empty JSON object (`{}`) when it has no action to take

Common input fields include:

```json
{
  "session_id": "session-id",
  "turn_id": "3f2b8c1e-9d4a-4e6b-8a57-1c0d2e9f4b36",
  "transcript_path": null,
  "cwd": "/workspace",
  "hook_event_name": "pre_tool_use",
  "model": "claude-sonnet-4-5-20250929",
  "permission_mode": "plan"
}
```

`turn_id` is always a UUID string, never empty. A hook fired inside a run gets that run's id, the same one on the run's events, steering replies and snapshot records, so a hook can be correlated with the run it belongs to. This includes native `/compact` and maintenance compaction, which run as part of a run. Delegation hooks (`delegation_start`, `post_delegation`, `delegation_failure`) are not tied to an execution context and get a freshly generated UUID that no run shares.

`permission_mode` is derived from the agent mode captured when the turn starts. If the user changes mode while a turn is running, hooks for that turn continue using the captured mode; the next turn uses the new mode.

Current values are:

- `default`: Build mode
- `plan`: Plan mode
- `accept_edits`: Review mode

## Events

QueryMT currently supports these hook events:

| Event | Matcher | Effect |
|---|---|---|
| `session_start` | none | Gate the next run and contribute context to the next user turn |
| `user_prompt_submit` | none | Block a prompt or persist provenance-labeled context with it |
| `pre_tool_use` | tool name regex | Block, approve/defer permission, or chain tool-input rewrites |
| `permission_request` | tool name regex | Allow or deny permission prompts; deny wins |
| `post_tool_use` | tool name regex | Chain model-visible content/error patches without changing execution facts |
| `context` | none | Replace the current request projection or add request-only context |
| `pre_compaction` | none | Block compaction or provide a complete custom summary |
| `post_compaction` | none | Append context to the stored compaction summary |
| `pre_delegation` | target agent regex | Block or rewrite a delegation request before it is recorded |
| `delegation_start` | target agent regex | Observe delegation start and append planning context for the child session |
| `post_delegation` | target agent regex | Append context to the delegate summary injected back into the planner |
| `delegation_failure` | target agent regex | Append context to the failure message injected back into the planner |
| `stop` | none | Request another LLM step (bounded by `execution.max_stop_hook_continuations`) |
| `session_end` | none | Observe explicit session close or deletion |
| `subagent_added` | subagent ID regex | Observe a subagent joining the roster (not tied to a session) |
| `subagent_removed` | subagent ID regex | Observe a subagent leaving the roster (not tied to a session) |

Handlers run in configuration order. Transform-capable events rebuild each handler's input from the last accepted value. A pre-operation block is sticky. Invalid JSON and invalid replacements emit a durable `hook_notice` and retain the last valid value.

Command exit behavior is:

- exit `0`: parse stdout; empty stdout is a no-op
- exit `2`: block with trimmed stderr as the reason; stdout does not control the operation
- other non-zero exits, signals, and timeouts: hook infrastructure errors
- `system_message`: emitted as a non-error durable notice and never inserted into model context

`additional_context` defaults to an approximate 2500-token limit, configurable per handler with `additional_context_limit`. Prompt and tool contributions are persisted as typed, provenance-labeled message parts. Tool contributions are placed after every `tool_result` block in the combined result message. `context` contributions exist only in the prepared request and never mutate stored history. They are sent in one trailing user message placed after the last cache breakpoint, so they never change the cached prefix.

### Subagent change hooks

`subagent_added` and `subagent_removed` run after a subagent is added to or removed from a running agent, by any path (the Rust or Python API, `querymt/agents/add`, `querymt/agents/remove`). A profile's own `[agent.hooks]` run for changes to that profile's runtime. They are observe-only and are not tied to a session: there is no `session_id`, and a failure, timeout, block request or invalid reply is logged and never undoes the change. `mcp_tool` handlers are rejected for these events. The only accepted output field is `system_message`.

Input fields: `hook_event_name`, `subagent_id`, `name`, `description`, `capabilities`, `origin` (`config`, `protocol` or `runtime`), `location` (`local` or `remote`), `generation`, `profile_id` (or `null`) and `cwd`.

```toml
[[agent.hooks.subagent_added]]
matcher = "^review"

[[agent.hooks.subagent_added.hooks]]
type = "command"
command = "sh ./hooks/audit-subagent.sh"
```

## Examples

### pre_tool_use block

Example script for `crates/agent/examples/hooks/check-shell.sh`:

```sh
#!/bin/sh
input="$(cat)"

case "$input" in
  *"rm -rf"*|*"git reset --hard"*)
    printf '{"decision":"block","reason":"Dangerous shell command blocked by local policy"}'
    ;;
  *)
    printf '{}'
    ;;
esac
```

Expected hook output:

```json
{
  "decision": "block",
  "reason": "Shell command touches a protected path"
}
```

### pre_tool_use rewrite

```json
{
  "hook_specific_output": {
    "hook_event_name": "pre_tool_use",
    "permission_decision": "allow",
    "updated_input": {
      "command": "cargo test -p querymt-agent --lib"
    }
  }
}
```

Multiple matching `pre_tool_use` handlers see this rewritten object in order. A rewrite is accepted only with `permission_decision: \"allow\"`; `ask` follows the approval prompt described above.

#### Tool input uses canonical parameter names

`pre_tool_use` handlers receive the tool input with canonical `snake_case` names, after
alias and shape normalisation. For the edit tools this means `file_path`, `old_string`,
`new_string` and `replace_all` (and `new_text` / `expected_hash` for `replace_symbol`),
even if the model sent `filePath` or `newString`. **Hooks that read `filePath`,
`oldString` or `newString` must switch to the snake_case names.** An `updated_input`
replacement is normalised the same way (legacy spellings are still accepted) and is
validated before the tool runs. Hooks run once per call, and calls that follow a
stateful tool (such as a task update) are prepared after it completed, so their hooks see
its effects. See [Tool Argument Handling](configuration.md#tool-argument-handling) for
the raw versus effective argument rules.

### post_tool_use patch

```json
{
  "hook_specific_output": {
    "hook_event_name": "post_tool_use",
    "updated_output": {
      "content": [{ "type": "text", "text": "Redacted result" }],
      "is_error": false
    },
    "additional_context": "Sensitive values were removed."
  },
  "system_message": "Tool output was sanitized."
}
```

The `tool_response` input remains available as flattened text. The new `tool_result` input contains structured `content`, model-facing `is_error`, immutable `execution_is_error`, and `tool_source`. Post hooks run before final output truncation.

### context projection

```json
{
  "hook_specific_output": {
    "hook_event_name": "context",
    "messages": [],
    "additional_context": "Request-only retrieved memory"
  }
}
```

A `context` hook receives the durable history only: the stored messages of the session, including stored notices such as mode reminders and Stop-hook continuation messages. It does not receive the run objective or other hooks' `additional_context`, which are added to the request after the hook runs. `additional_context` from a `context` hook is sent in the trailing request message described above and is not stored; the hook must return it on every request it should apply to.

The input's `context_window` is the model's context window: the window its provider reports, else the models.dev limit, or `u32::MAX` when neither is known.

The input's `trigger` names what the request follows. QueryMT reads it from the newest stored message that is not a tool record and not a notice-only message (notices and hook context), so notices and tool records stored after that message do not change it:

| `trigger` | The request follows |
|-----------|---------------------|
| `user_prompt` | A user prompt, including the first prompt after a `/compact`, or any other message that is not one of the two below |
| `after_tool_batch` | The results of a tool batch |
| `after_compaction` | A compaction summary: the first request of a run after an automatic compaction |

Hooks that match `trigger` exhaustively must handle `after_compaction`; before it existed the first request after a compaction reported `user_prompt`.

On a provider that supports tool changes inside the conversation (see [Tools that change during a session](configuration.md#tools-that-change-during-a-session)), the messages a `context` hook receives can include tool-change messages: user messages whose only content is the tool definitions added or redefined and the tool names removed. A replacement must keep every one of them, unchanged and in the same order; a replacement that drops, edits or reorders one is ignored with a notice, because a tool change is stored once and a request without it would keep offering the old tools. Tool baselines are not sent as messages and never appear.

A `context` replacement affects one logical request only. QueryMT rejects malformed projections, unmatched tool calls/results, changes to existing tool-call identities, or changes to tool-change messages, then recomputes cache hints after transformation. Provider retries reuse the prepared projection and do not rerun the hook.

### permission_request allow

Example script for `crates/agent/examples/hooks/approve-safe-shell.sh`:

```sh
#!/bin/sh
input="$(cat)"

case "$input" in
  *"cargo test"*|*"cargo check"*)
    printf '{"hook_specific_output":{"hook_event_name":"permission_request","decision":{"behavior":"allow"}}}'
    ;;
  *)
    printf '{}'
    ;;
esac
```

Expected hook output:

```json
{
  "hook_specific_output": {
    "hook_event_name": "permission_request",
    "decision": {
      "behavior": "allow"
    }
  }
}
```

### custom compaction

```json
{
  "hook_specific_output": {
    "hook_event_name": "pre_compaction",
    "compaction": { "summary": "Externally generated summary" }
  }
}
```

For `pre_compaction` and `post_compaction`, `model` is the model the summary is requested from, and `provider` is the provider that serves it: the session's, unless `[agent.execution.compaction]` selects another (see its `provider` and `model` keys). They are the same pair the request, its cost accounting and its trace span use. When a `pre_compaction` hook supplies the summary no request is made, and both hooks still name the model that would have been asked. `post_compaction` also gets `summary_source`: `model` (the compaction model wrote it) or `hook` (a `pre_compaction` hook supplied it). A compaction whose policy names no usable model (a `provider` without a `model`, built in code: a configuration file is refused when it loads) fails before it starts and runs no hook.

Both hooks receive a `trigger` naming what started the summary: `context_threshold` (automatic compaction), `manual` (`/compact`) or `handoff`. `handoff` is the summary of a `/worktree handoff` (any management surface, with `summary`): it goes through the same steps as a compaction summary, with the previous owner's `session_id`, one `turn_id` shared by both hooks, and the previous owner's active task appended before `post_compaction` runs. No compaction events are emitted for it, since no boundary is stored. When the previous owner's latest compaction summary is current (only notices and tool records follow it), that summary is seeded as it is and neither hook runs. Hooks that match `trigger` exhaustively must handle `handoff`.

A non-blank custom summary skips the compaction model call. Each later handler receives the current candidate in `candidate_summary`; the last valid candidate wins. `pre_compaction.messages` contains the effective typed history used for compaction. QueryMT still owns token counts, message IDs, persistence, boundaries, and effective-history reload.

Command hooks are the portable lifecycle mechanism. MCP-backed handlers are intended for automatic retrieval, sanitation, and policy calls against connected services; ordinary MCP tools remain separately registered and model-visible. Compiled middleware remains the right choice for in-process state-machine behavior.

### pre_compaction block

```json
{
  "decision": "block",
  "reason": "Compaction requires manual review before context is collapsed.",
  "hook_specific_output": {
    "hook_event_name": "pre_compaction",
    "additional_context": "Tell the user which transcript region needs review."
  }
}
```

When `pre_compaction` blocks, QueryMT does not start compaction. The hook reason becomes the final stop message shown to the user for that context-threshold stop.

When `pre_compaction` blocks a handoff summary (`trigger = "handoff"`), the handoff is refused with the code `summary_blocked` and the hook reason, before any session is created; ownership is unchanged.

### pre_delegation rewrite and block

```json
{
  "decision": "block",
  "reason": "This task must stay in the planner session.",
  "hook_specific_output": {
    "hook_event_name": "pre_delegation",
    "updated_delegation": {
      "target_agent_id": "coder",
      "objective": "Narrow the task to implementation only"
    },
    "additional_context": "Keep verification requirements explicit."
  }
}
```

The `pre_delegation` command input includes the `delegate` call's fields (`target_agent_id`, `objective`, `context`, `constraints`, `expected_output`) and `handoff_from`: the earlier delegation whose worktree the delegate takes over by ownership handoff, or `null`. `handoff_from` is read-only. A hook can block a handoff delegation but `updated_delegation` cannot change it, and a handoff always runs isolated whatever `updated_delegation.isolation` says.

`pre_delegation` is the only delegation hook that can change behavior. If it blocks, QueryMT rewrites the delegate tool result so the model sees `Delegation blocked by hook: ...` instead of the original queued message.

### delegation_start planning context

```json
{
  "hook_specific_output": {
    "hook_event_name": "delegation_start",
    "additional_context": "Focus the delegate on minimal diffs and call out validation gaps."
  }
}
```

`delegation_start` is observe-only. Its `additional_context` is appended to the child session planning context, not used as a control signal.

### stop continuation

Example script for `crates/agent/examples/hooks/stop-verify.sh`:

```sh
#!/bin/sh
input="$(cat)"

case "$input" in
  *"validation"*|*"tests"*)
    printf '{}'
    ;;
  *)
    printf '{"continue":false,"reason":"The turn ended without describing validation.","hook_specific_output":{"hook_event_name":"stop","additional_context":"Ask the agent to summarize what validation was run or why it was skipped."}}'
    ;;
esac
```

Expected hook output:

```json
{
  "continue": false,
  "reason": "The turn ended without describing validation.",
  "hook_specific_output": {
    "hook_event_name": "stop",
    "additional_context": "Ask the agent to summarize what validation was run or why it was skipped."
  }
}
```

### stop reads the final reply

The `stop` input carries `last_assistant_message`: the text of the reply that ended the turn. It is the reply's text parts in order, without reasoning or tool calls, and an empty string when the reply has no text (a reply cut off while it was still reasoning, for example); it is never the text of an earlier reply. The field is always present, for both `stop_reason` values. This script continues the turn when the reply has no `STATUS:` line:

```sh
#!/bin/sh
input="$(cat)"

case "$input" in
  *'"last_assistant_message":"'*STATUS:*)
    printf '{}'
    ;;
  *)
    printf '{"continue":false,"reason":"End the run with a STATUS: line."}'
    ;;
esac
```

Fed `{"stop_reason":"EndTurn","last_assistant_message":"Merged 3.1. STATUS: DONE"}` it prints `{}`. Fed `{"stop_reason":"EndTurn","last_assistant_message":"Merged 3.1."}` it prints:

```json
{"continue":false,"reason":"End the run with a STATUS: line."}
```

The script matches the raw input, where the reply text is JSON-escaped. A hook that validates its input strictly against the `stop.command.input` schema must accept the field.

## Stop Hook Behavior

`stop` runs when a turn would normally complete (`stop_reason: "EndTurn"`). It also runs when a reply was cut off by the output-token limit and middleware recovery could not continue it (`stop_reason: "ModelTokenLimit"`), so hooks can keep unattended runs going after a cut-off. Each case has its own continuation counter against the same cap, so token-limit cut-offs do not use up the continuations available for normal end-of-turn stops. Hooks can read `stop_reason` from their input to tell the two apart.

If a `stop` hook returns `"continue": false` (or `"decision": "block"`), QueryMT runs another LLM step for that turn, up to the configured cap (see below). QueryMT stores a clearly labeled runtime control message (a `notice` message part with source `stop_hook`) in the session history before the next LLM call, wrapped as a `<system-reminder>` block and marked as generated by the hook runtime rather than by the user. It is stored once, so it is part of the cached prefix of every later request and is visible when the session is reloaded.

To avoid runaway loops, QueryMT allows at most `max_stop_hook_continuations` stop-hook continuations per turn (default `1`). When a hook asks to continue after the cap is reached, the request is ignored, the turn ends, and QueryMT publishes an error-level `hook_notice` (event `stop`) so the early end is visible. Raise the cap for long iterative runs, or set it to `0` to make stop hooks advisory only:

```toml
[agent.execution]
max_stop_hook_continuations = 50
```

## JSON Schemas

Generated schemas are committed in the repository and define the stdin/stdout contract for hook authors. QueryMT's snake_case schemas are the source of truth for this feature.

Relevant files include:

- `crates/agent-hooks/src/schema/generated/pre-tool-use.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/pre-tool-use.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/permission-request.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/permission-request.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/context.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/context.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/pre-compaction.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/pre-compaction.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/post-compaction.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/post-compaction.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/pre-delegation.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/pre-delegation.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/delegation-start.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/delegation-start.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/post-delegation.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/post-delegation.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/delegation-failure.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/delegation-failure.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/session-end.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/session-end.command.output.schema.json`
- `crates/agent-hooks/src/schema/generated/stop.command.input.schema.json`
- `crates/agent-hooks/src/schema/generated/stop.command.output.schema.json`

## Hooks vs Middleware

Hooks and middleware are complementary extension points.

Hooks are profile/config-level command integrations with JSON stdin/stdout contracts. Middleware is compiled Rust code that participates directly in the agent state machine.

A hook policy can often be reimplemented as middleware, but middleware is not a drop-in replacement for hooks. Rewriting a hook as middleware changes how it is authored, distributed, configured, validated, and trusted.

## Hook Notices

When a hook exits successfully but returns invalid or non-JSON stdout, QueryMT ignores that hook output for control-flow purposes and emits a durable `hook_notice` event instead.

`hook_notice` includes:

- `event_name`: the hook lifecycle event such as `pre_tool_use` or `stop`
- `message`: a human-readable warning describing the invalid hook output
- `is_error`: `true` when the notice represents an error condition

This lets dashboards, session timelines, and event subscribers surface hook problems without breaking the turn.

## Current Limitations

- Hooks are configured through agent configs and profiles only: `[agent.hooks]` for the root and `hooks` on a `[[delegates]]` entry for a delegate. Delegates do not inherit the root's hooks, and members added at runtime or from `.agents` profiles cannot declare hooks.
- Automatic global or project hook discovery is not implemented yet.
- `additional_context` is injected only for selected events today: `stop`, `post_compaction`, `delegation_start`, `post_delegation`, and `delegation_failure`.
- Hook input JSON is produced from typed Rust structs and not runtime-validated against JSON Schema; the generated schemas serve as the documented/tested contract.
