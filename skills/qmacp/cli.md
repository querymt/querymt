# CLI setup and I/O

Use this reference for installation, endpoint selection, global flags, permissions,
output handling, and batching. For work in a session, see [live control](control.md).

## Install

If `qmacp` is not on `PATH`, install it with the method that fits the current
system. A missing binary is not a server failure. Download the `qmacp` archive
for the platform from the QueryMT
[releases](https://github.com/querymt/querymt/releases) (`nightly` or a stable
tag), or install it with Nix (preferred when available) or Cargo. Inside a QueryMT
checkout, use
`cargo install --locked --path crates/qmacp` instead.

```sh
nix profile install github:querymt/querymt#qmacp
cargo install --locked --git https://github.com/querymt/querymt qmacp
```

`--version` / `-V` and `--help` / `-h` do not connect. Version output is
`qmacp <crate-version> (<short-git-sha>)`.

## Globals and endpoints

All global flags come before the subcommand:

```sh
qmacp [--agent ADDR | --url ADDR | --spawn CMD] [--allow-insecure] [--pretty] [--permission allow-once|reject-once|cancel|ask] [--quiet] <command>
```

- `--agent` / `-a`, `--url` / `-u`: `ws://`/`wss://` URL (used as given), `host[:port][/path]`
  shorthand, `stdio:PROGRAM ARGS` or `@NAME`; `--spawn` starts a stdio agent. See
  [connecting](connecting.md). Default: `ws://127.0.0.1:3030/acp/ws`.
- `--allow-insecure`: required for plaintext `ws://` to non-loopback hosts.
  It does not authenticate the endpoint. Use a trusted tunnel or an authenticated
  deployment with `wss://` for remote access; do not expose public agent control.
- `--pretty`: pretty JSON. Do not use on NDJSON streams.
- `--quiet`: hide qmacp's own stderr lines (connection logs and diagnostics such
  as an unhandled request or a skipped non-JSON line). A spawned agent's own
  stderr is still shown; `--agent-stderr null` hides it.

## Output

- Most commands: one JSON object on stdout (`ok` is set).
- `prompt`, `follow`, `exec`, and opt-in `new --stream`: NDJSON.
  `watch` emits `runtime` events, then a final JSON object.
  Connection logs go to stderr.
- Command success requires exit 0 and JSON `ok` not false. `prompt`, `follow`, and
  `new --stream` also require a terminal `"type":"done"`. `exec` emits individual
  command results, not a global `done`.
- Exit codes: 0 success, 1 usage, 2 connection, 3 RPC, 4 timeout/cancel.

Stream event types: `session`, `submitted`, `text`, `tool`, `delegation`, `cursor`,
`mode`, `plan`, `input_state`, `permission`, `elicitation`, `runtime`, `update`,
`done`.
`delegation` is a separate lifecycle record built from the agent's
`subagent_update` (qmacp advertises the `subagents` capability), also delivered by
the exported `AcpClient::connect_with_events` channel. It carries `sessionId` (the
parent), `childSessionId`, `title` (target agent), `description` (objective) and
`state` (`running` or `idle`), plus `stage` (`verifying`, `finalizing`,
`cancelRequested`), `cancellable`, `delegationId`, `modelId`, `providerNodeId` and
the timestamps when the update carries them. An update is a patch: a field the
agent left out is left out here, nothing is defaulted. A `tool` event for the
delegate call names its child in `childSessionId` once the agent sent the
`session` reference. A completed `tool` can mean only successful dispatch while
its delegation is still running; if the delegation then fails or is cancelled the
agent sends a later `tool` update with status `failed`. Delegation ordering is
separate from self-runtime revisions; records are forwarded, not merged into a
client-side state cache.
`cursor` reports a position the agent announced in the session's timeline
(`sessionId`, opaque `cursorId`, `anchor`, `forkable`); see
[session management](sessions.md#fork-at-a-cursor).

Require exit 0 and JSON `ok: true` for command success. For `cancel`,
`cancellationState: "notification_sent"` confirms only the local notification
write/flush, not backend acceptance or execution termination. Inspect current
state after uncertain delivery rather than retrying blindly; see [live control](control.md).

`new --stream`/`prompt --new` emit `sessionId` before configuration. Default
`new` still returns one object. Queue/steer prompts emit `submitted` with
`clientInputId` and `receipt` before waiting; `done` retains them.

`--parent <session-id>` sets the parent on `new` and `prompt --new`.
Without explicit-parent support advertised by the agent, qmacp exits with code 3 before creating anything.

On failure, `recovery` preserves known IDs, the failing `stage`
(`create|configure|submit|open|observe`), and creation/delivery state. `not_submitted`
or `rejected` differs from `unknown`; `accepted` means a receipt was received,
not that the task completed. Inspect state before retrying an uncertain or
accepted submission. A lost creation response cannot provide a session ID.

`done` of a `prompt` carries `usage`, the token counts the agent reported for that
turn: `{"available": true, "totalTokens", "inputTokens", "outputTokens"}` plus
`thoughtTokens`, `cachedReadTokens` and `cachedWriteTokens` when reported. The
counts cover the one execution cycle that answered the prompt, not the session.
When the agent reports none (and for queue/steer, which have no prompt response)
it is `{"available": false}`, never zero counts.

Successful prompt `observationState` is `not_waited`, `idle`, or `prompt_returned`;
follow reports `idle`. None proves task success. Idle results retain `runtime`,
including backend observation health, run identity and direct delegation activity.
Self idle does not mean descendants finished or detached OS processes exited.
The prompt RPC `stopReason` is separate from idle evidence; it is also retained in
recovery when observation fails after the RPC returned. It does not describe a
later queued run. No terminal outcome is inferred from idle.

Open/observation failures emit no successful `done`; recovery reports
`observationState: "unavailable"` with the session ID and runtime evidence when
available. A retained runtime may be the last known observation, not current
liveness. Updated backend observation metadata is required for auto delivery and
waits; absent/unknown/unavailable health is not a usable busy or idle state.
`text` contains only assistant text observed on this connection.

## Permissions

`--permission` is global and must precede the subcommand:

- Default: `allow-once` (tools run). Passing it is redundant.
- `reject-once`: reject tool execution once.
- `cancel`: fail closed; do not select an option.
- `allow-once` and `reject-once` select an option of exactly that kind. If the
  request offers none (for example only `allow_always`), qmacp answers
  `cancelled` and emits a `permission` event with `cancelled: true`. It never
  falls back to another option kind.
- `ask`: prompt on the terminal for each request (see [Observe and respond](inbound.md));
  exit 1 with nothing sent when there is no terminal. `--reply*` responders can
  answer permission requests too.

Elicitation is always cancelled and emitted as `"type":"elicitation"` with
`cancelled: true`. Make unattended prompts self-contained.

## Batch commands

`exec` runs multiple commands over one connection and streams NDJSON:

```sh
qmacp --quiet exec <<EOF
status --cwd "$PWD" "$SESSION_ID"
runtime "$SESSION_ID"
get-lifecycle "$SESSION_ID"
set-lifecycle "$SESSION_ID" --resolved false
sessions --resolution open --archive excluded
inspect --cwd "$PWD" --messages 20 --tools false "$SESSION_ID"
fork "$SESSION_ID" --cursor "$CURSOR_ID" --cwd "$PWD"
EOF
```

Lines split on unquoted whitespace. Single quotes are literal; inside double
quotes `\"` and `\\` are escapes; every other backslash is literal, so Windows
paths need no escaping. A path with spaces is safest in single quotes
(`'\\server\share dir'`); inside double quotes each leading backslash of a UNC
path must be doubled (`"\\\\server\share dir"`). An unterminated quote is a
usage error and no line runs.
This is not a shell: no using an ID returned by an earlier line,
and no stdin payloads inside a stdin batch (including queue/steer). Such reads
are rejected before any batch command runs. Discover IDs before the batch.
See [session management](sessions.md) for lifecycle and capability requirements.
