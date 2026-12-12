# Demo 6: foreign dialect

Both the Codex and Claude ACP adapters advertise `_meta.sessionRead.supported`.
This demo turns their `_session/read` extension into two typed qmacp commands,
then uses them to read a transcript from a second process. OpenCode does not
advertise the extension, so the same command is refused before it sends a
session request.

From the repository root, after [setup](../README.md) and signing in to the
Codex and Claude adapters:

```sh
demos/qmacp/06-dialect/run.sh
demos/qmacp/record.sh 06-dialect
asciinema play target/qmacp-demos/06-dialect.cast
```

The default order is Codex, then Claude. `QMACP_DEMO_AGENTS` can limit the
run to one of them. A run uses one short model turn per selected adapter;
recording reruns the demo. OpenCode is needed for the gate, not for inference.

## Commands shown

The script uses these commands in disposable worktrees outside the checkout.
`AGENT`, `WORKTREE`, `SESSION_ID`, `CURSOR`, and `MANIFEST` stand for the
selected alias, lab path, IDs from the preceding results, and the absolute
path of `adapters.toml`. The terminal hides local paths and opaque IDs.

```sh
qmacp --agent "@$AGENT" caps --raw
qmacp --agent "@$AGENT" ext list
qmacp --agent "@$AGENT" --permission reject-once \
  prompt --new --cwd "$WORKTREE" --timeout "$T" - < task.md
qmacp --agent "@$AGENT" call _session/read --param "sessionId=$SESSION_ID" \
  --param 'replayFrom[type]=start'
qmacp --ext "$MANIFEST" ext describe adapters session read
qmacp --ext "$MANIFEST" --agent "@$AGENT" exec "ext adapters session read '$SESSION_ID'"
qmacp --ext "$MANIFEST" --agent "@$AGENT" exec "ext adapters session poll '$SESSION_ID' '$CURSOR'"
qmacp --ext "$MANIFEST" --agent @opencode --trace gate.trace ext adapters session read "$SESSION_ID"
```

`caps --raw` and `ext list` show what's advertised and that no installed
command covers `_session/read`. The writer starts in the background so the
raw call and reader can use its first `session` event. `exec` streams the
replayed updates. The reader uses the most recent cursor, polls every three
seconds, and restarts from `session read` on `-32602` from a cursor poll.
It can drain the transcript after the writer finishes. The terminal prints
event types and whether any replayed events arrived before the writer's
prompt response; it does not print transcript text or adapter diagnostics.

`PASS` requires a start read returning a cursor and replayed events, a later
successful poll on at least one adapter, and the OpenCode gate returning
exit 3 with `kind: "unsupported"` and only `initialize` sent. Seeing updates
while the writer is running is an observation, not a pass condition: adapters
can persist different events at different times. This is transcript reading,
not steering or attaching to the writer's in-memory turn.

## Manifest Keys

| Key | Purpose |
| --- | --- |
| `version` | Selects version 1 of the qmacp manifest format. |
| `namespace` | Makes these commands available under `ext adapters`. |
| `description` | Summarizes the namespace. |
| `[[command]]`, `name`, `about` | Define each subcommand's words and help text. |
| `method` | Sends `_session/read` for both commands, as a request by default. |
| `params` | Maps typed arguments to `sessionId` and optional `cwd`. The read template sets `replayFrom.type` to `start`; the poll template sets it to `cursor` and adds `cursorId`. |
| `[command.requires]`, `initialize` | Require the advertised JSON pointer `/_meta/sessionRead/supported` before sending the request. |
| `[[command.arg]]`, `name`, `positional`, `required`, `help` | Declare required string positionals `session_id` and (for poll) `cursor`, plus an optional `--cwd` string for read. An omitted `--cwd` leaves `cwd` out of the request. |

See the [extension manifest reference](../../../skills/qmacp/extensions.md).
`--ext` loads the manifest strictly, without modifying qmacp or installing a
plugin. The run writes per-agent summaries under `target/qmacp-demos/06-dialect/`.
Raw traces stay in the private lab and are removed after success. A retained
failure lab can contain account metadata; do not share its traces.
