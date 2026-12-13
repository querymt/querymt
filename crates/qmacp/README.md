# qmacp

JSON CLI for any ACP agent: a running QueryMT server (`qmtcode --acp-ws`), another agent over WebSocket, or a local agent started over stdio.

Each invocation connects, does one job, and exits. The server owns session state. Keep the returned `sessionId`. JSON goes to stdout. Connection logs go to stderr.

Default endpoint: `ws://127.0.0.1:3030/acp/ws`.

## Install

Skill, for agents: [`skills/qmacp`](../../skills/qmacp/SKILL.md) in the QueryMT
repository.

```sh
npx skills add querymt/querymt --skill qmacp
```

Binary: download the `qmacp` archive for your platform from the QueryMT
[releases](https://github.com/querymt/querymt/releases), or install it with Nix or Cargo:

```sh
nix profile install github:querymt/querymt#qmacp
cargo install --locked --git https://github.com/querymt/querymt qmacp
```

From a QueryMT checkout:

```sh
cargo install --locked --path crates/qmacp
```

`--version` and `--help` do not connect. `--version` prints `qmacp <crate-version> (<short-git-sha>)`.

## Use

```sh
qmacp --quiet caps
qmacp --quiet prompt --new --cwd "$PWD" --timeout 900 'fix the build'
qmacp --quiet prompt --timeout 900 "$SESSION_ID" 'run the tests'
qmacp --quiet runtime "$SESSION_ID"
qmacp --quiet follow "$SESSION_ID"
```

Globals come before the subcommand: `--url`, `--allow-insecure`, `--pretty`, `--permission`, `--quiet`.
Explicit `--cwd` values must be absolute paths on the QueryMT host. POSIX and Windows paths are sent unchanged.

`--permission` defaults to `allow-once`. `reject-once` rejects one tool call. `cancel` selects nothing.

## Connecting

qmacp talks to any ACP agent, not only QueryMT. `--agent`/`-a ADDR` takes one of:

| Form | Meaning |
|---|---|
| `ws://HOST:PORT/PATH`, `wss://…` | A full URL, used exactly as given (no port or path is added). A missing port means the scheme default (80 or 443). |
| `HOST[:PORT][/PATH]` | Shorthand for a QueryMT server: `ws://`, port 3030 and path `/acp/ws` are filled in. |
| `stdio:PROGRAM ARGS` | Start the agent as a child process and speak newline-delimited JSON over its stdin and stdout. |
| `@NAME` | The `[agent.NAME]` entry of the config file. |

`--url`/`-u ADDR` accepts the same forms, and `--spawn 'PROGRAM ARGS'` is `--agent 'stdio:PROGRAM ARGS'`. At most one of the three may be given. Without a flag, the address is `QMACP_AGENT`, then the config's `default_agent`, then `127.0.0.1` (`ws://127.0.0.1:3030/acp/ws`).

```sh
qmacp --quiet --agent ws://127.0.0.1:3030/acp/ws caps
qmacp --quiet --agent 10.0.0.5:3031 caps
qmacp --quiet --agent 'stdio:my-agent --acp' caps
qmacp --quiet --spawn 'my-agent --acp' prompt --new --cwd /work/repo 'hello'
qmacp --quiet --agent @staging caps
qmacp --quiet --connect-timeout 5 -H 'Authorization: Bearer TOKEN' --cacert ca.pem --agent wss://agent.example.com/acp caps
```

**BREAKING:** a full `ws://` or `wss://` URL is no longer completed with port 3030 and `/acp/ws`. Spell them out, or use the shorthand.

WebSocket options: `--connect-timeout SECS` (1-300, default 10), `-H`/`--header 'Name: value'` (repeatable; a later header of the same name replaces an earlier one; values are never printed), `--cacert PATH` (PEM roots added to the native trust store; the native store may then be empty), `--allow-insecure` (plaintext `ws://` to a non-loopback host). `-H`, `--cacert` and `--allow-insecure` with a `stdio:` address exit 1.

### Stdio agents

The program is split like `exec` lines (see Output), run without a shell, and put in its own process group (a job object on Windows). Its stderr is copied to qmacp's stderr (`--agent-stderr null` discards it; `--quiet` does not silence it), and its last 4 KiB is kept for errors. A line on its stdout that is not JSON is skipped with a diagnostic (`--quiet` discards qmacp's own diagnostics, including this one). If it exits before answering, the command fails with `kind: "agent_exited"` (exit 2) and `agentExit` holds `status`, `signal` and `stderrTail`.

When the command is done qmacp closes the agent's stdin and waits 5 s, then sends SIGTERM to the group, waits 2 s and sends SIGKILL. The same happens on SIGINT, SIGTERM and SIGHUP, after which qmacp re-raises the signal. The Windows job-object path is not exercised by the test suite.

`--permission` still defaults to `allow-once`, so a locally started agent's tool calls are approved without asking. Use `--permission reject-once` or `cancel` (or the config's `permission`) for unattended runs you do not trust.

### Config file

`config.toml` in `QMACP_CONFIG_DIR`, or else in `<user config dir>/qmacp` (on macOS and Windows this ignores `XDG_CONFIG_HOME`; set `QMACP_CONFIG_DIR` to move it). `--config PATH` reads another file (a missing file is an error); `--no-config` reads none. A missing default file is fine. Keep the file readable by its owner only: it may hold header values. Unknown keys, wrong types and out-of-range values exit 1 naming the key; `--help` and `--version` never read it.

```toml
version = 1
default_agent = "local"

[defaults]
permission = "reject-once"
request_timeout_secs = 60
connect_timeout_secs = 5

[agent.local]
address = "127.0.0.1"

[agent.staging]
address = "wss://staging.example.com/acp"
headers = ["Authorization: Bearer TOKEN"]
cacert = "ca.pem"

[agent.tool]
address = "stdio:my-agent --acp"
permission = "cancel"
```

| Key | Type | Default | Limits and invalid values |
|---|---|---|---|
| `version` | integer | required | must be `1` |
| `default_agent` | string | none | must name an `[agent.NAME]` entry |
| `[agent.NAME]` | table | none | `NAME` is 1-64 characters of `A-Za-z0-9_.-` |
| `address` | string | required in an agent entry | non-empty, not an `@NAME` reference |
| `headers` | array of `"Name: value"` | none | WebSocket only; an error in a `stdio:` entry; command-line `-H` replaces a saved header of the same name |
| `cacert` | string path | none | WebSocket only; an error in a `stdio:` entry |
| `permission` | `"allow-once"`, `"reject-once"`, `"cancel"`, `"ask"` | `allow-once` | `"ask"` prompts on the terminal, like `--permission ask`; without a terminal it exits 1 |
| `request_timeout_secs` | integer | 30 | 1-86400 |
| `connect_timeout_secs` | integer | 10 | 1-300 |
| `meta`, `advertise` | table | empty | carried now; used by the raw RPC and handshake options |
| `client_name`, `client_version`, `authenticate` | non-empty string | none | carried now; used by the handshake options |
| `ext` | array of paths | none | relative paths are relative to the config file; carried now |

The same keys (without `address`) may appear in `[defaults]`. Precedence, highest first: command-line flag, `QMACP_AGENT` (address only), the agent entry, `[defaults]`, built-in default. `headers` merge across layers; other keys replace. `[defaults]` `headers` and `cacert` are ignored for a `stdio:` agent.

## Mock agent

`qmacp serve --script FILE` is a scripted ACP agent, a fixture for testing clients (including qmacp itself). It listens on its own stdin and stdout (`--listen -`, the default) or on a WebSocket (`--listen ws://127.0.0.1:0`; the bound port is printed in a `listening …` line on stderr; a non-loopback address needs `--listen-public`). A script is rejected before anything is read or listened on if it is invalid.

```toml
version = 1

[initialize]
protocolVersion = 1
[initialize.agentCapabilities]
loadSession = true

[[rule]]
method = "session/new"
result = { sessionId = "s1" }

[[rule]]
method = "session/prompt"
notifications = [
  { jsonrpc = "2.0", method = "session/update", params = { sessionId = "s1", update = { sessionUpdate = "agent_message_chunk", content = { type = "text", text = "hi" } } } },
]
result = { stopReason = "end_turn" }

[[rule]]
method = "_querymt/*"
error = { code = -32601, message = "Method not found" }
```

Top-level keys: `version` (must be 1), `initialize` (a table used as the initialize result; default: protocol version 1, no capabilities, agent name `qmacp-serve`), `[[rule]]`. Rules are tried in file order and the first whose `method` and `match` fit wins; a method no rule matches gets `-32601`. A rule has `method` (exact, or a prefix ending in `*`), `match` (table of JSON pointer to expected value, all must be equal), exactly one outcome — `result` (any JSON), `error` (`{code, message, data?}`), `no_reply = true`, `close = true` (drop the connection) or `exit = N` (end serve with status 0-255) — and the side effects `delay_ms` (0-600000), `raw` (lines written verbatim first), `notifications` (tables sent before the result) and `requests` (agent-to-client requests; serve waits up to 10 s for each answer). Exact-placeholder strings `"{id}"` and `"{params:/pointer}"` inside results, notifications and requests are replaced by the request's id or a value from its params.

An agent without QueryMT extensions is a script whose rules answer `_querymt/*` with `-32601`; `qmacp --spawn 'qmacp serve --script FILE' …` runs a client against it.

## Raw RPC

`call` and `notify` send any request or notification, so qmacp needs no built-in knowledge of an agent's extension methods.

```sh
qmacp --quiet call _com.example/workspace/buffers '{"language":"rust"}'
qmacp --quiet call session/list
qmacp --quiet call _x/m --param session_id=s1 --param limit:=5 --param 'filter[pinned]:=true'
qmacp --quiet call _x/m @request.json
qmacp --quiet notify _com.example/file_opened '{"path":"/a"}'
qmacp --quiet --meta '{"traceparent":"00-abc-01"}' --request-timeout 60 call _x/slow
qmacp --quiet --advertise 'com.example/workspace=true' --client-name my-tool caps --raw
qmacp --quiet --protocol-version 2 --authenticate token call _x/m
```

- `call METHOD [PARAMS]` sends METHOD exactly as given (no `_` is added or removed) after `initialize`, and prints the JSON-RPC `result` verbatim as one JSON line: no `ok`, no unwrapping, key order kept. A JSON-RPC error is reported like any other error (`rpcError`, exit 3; `-32601` is `kind: "unsupported"`).
- `notify METHOD [PARAMS]` sends a notification (no `id`) and prints `{"ok":true,"method":…,"notificationState":"sent"}` once the frame is flushed. That confirms the write, not that the agent handled it.
- PARAMS is inline JSON, `@PATH` (a JSON file) or `-` (stdin); the default is `{}`. Instead, `--param KEY=VALUE` (string) and `--param KEY:=JSON` (typed) build an object; `a[b][c]` nests, dots and slashes in a key are literal. Mixing PARAMS and `--param`, a repeated key, a key used as value and as parent, or invalid JSON exits 1 before connecting.
- `--meta JSON|@PATH` (an object) is deep-merged into the `_meta` of every request and notification qmacp sends, `initialize` included; values qmacp generates itself win on a conflict. Params that are not an object exit 1 for that message. Frames passed on by `pipe` and `proxy` are never changed.
- `--request-timeout SECS` (1-86400, default 30; config `request_timeout_secs`) is how long each response is awaited. A command's own `--timeout` and `prompt --timeout` keep their meaning.
- Handshake: `--protocol-version N` (0-65535, default 1; an agent answering another version is not refused), `--client-capabilities JSON|@PATH` (replaces the advertised capabilities), `--advertise KEY=JSON` (sets `clientCapabilities._meta[KEY]`, repeatable), `--client-name`, `--client-version`, `--authenticate METHOD_ID` (sent after `initialize`, checked against the agent's `authMethods`: an unknown id exits 1 with nothing sent). Without them the handshake is unchanged.
- `caps --raw` prints the `initialize` result verbatim (unknown fields and `_meta` included) and sends nothing else.
- `call` and `notify` work inside `exec`; a line that reads stdin (`-`) is not allowed in a batch read from stdin.

## Observe and respond

`listen` prints what the agent sends, and responders answer what it asks, so a custom extension can be exercised in both directions with no new code.

```sh
qmacp --quiet listen --method '_com.example/*' --count 3 --timeout 60
qmacp --quiet listen --match '/params/sessionId="s2"' --method session/update --count 1
qmacp --quiet listen --attach s1 --method session/update --timeout 30
qmacp --quiet --trace t.ndjson call _x/m
qmacp --quiet --extension-events follow s1
qmacp --quiet --reply '_workspace/query=@ws.json' prompt s1 'hi'
qmacp --quiet --reply 'fs/*={"content":""}' --reply-error 'fs/write_text_file=-32000:read only' prompt s1 'hi'
qmacp --quiet --reply '_x/ask={"echo":"{params:/q}"}' prompt s1 'hi'
qmacp --quiet --reply-exec '_x/ask=jq -c .params' --reply-timeout 10 prompt s1 'hi'
qmacp --quiet --permission ask prompt s1 'hi'
```

- `listen [--method M]… [--match POINTER=JSON]… [--count N] [--timeout SECS] [--attach SESSION [--cwd PATH]]` initializes, then prints every inbound request and notification that matches, verbatim, one JSON line each. It never prints responses to its own requests. `--method` is an exact name or a prefix ending in `*`; `--match` compares the value at a JSON pointer. Nothing is dropped, however slowly stdout is read. Inbound requests are still answered by the normal rules (below), and a request is printed once it has been answered, or once its answer has been started when a responder is slow.
- `--count N` exits 0 after N matches. `--timeout SECS` also bounds the setup (`initialize` and `--attach`); it exits 4 when `--count` was not reached or when setup was still running, otherwise 0. A clean close by the agent exits 0, or 2 before `--count` is reached; a dropped connection exits 2. Errors go to stderr, never stdout. `--attach` opens the session with the methods the agent advertises, and frames that arrive meanwhile are printed if they match.
- `--trace PATH|-` (global) appends one record per frame sent or received: `{"conn","dir","ts","frame"}`, with `dir` `"in"` or `"out"`, `conn` `"agent"` (or `"client"` for the listening side of `serve`), `n` for the client number under a WebSocket listener, and `raw` in place of `frame` for text that is not JSON. `-` writes to stderr, never stdout. Header values never appear.
- `--extension-events` also emits every inbound `_`-prefixed notification on the event stream (`prompt`, `follow`, `exec`) as `{"type":"extension","method":…,"params":…}`. Off by default.
- `--reply METHOD=JSON|@PATH` and `--reply-error METHOD=CODE[:MESSAGE]` answer inbound requests for METHOD (an exact name, or a prefix ending in `*`) with that result or error; without MESSAGE the message is `request refused`. An exact name beats a prefix and a longer prefix beats a shorter one. A responder replaces the built-in permission and elicitation handling for the methods it matches. A METHOD given twice, across all responder flags, exits 1 before connecting. In a `--reply` result, a string that is exactly `"{params:/pointer}"` becomes the value at that pointer in the request params (`null` if absent) and exactly `"{id}"` becomes the request id; nothing else is interpolated.
- A request nothing answers gets `-32601`, and stderr gets one line naming the method (not with `--quiet`).
- `--reply-exec METHOD=PROGRAM` runs PROGRAM (split like `exec` lines, no shell) once per matching request, with `{"method","params"}` on stdin. Exit 0 with one JSON value on stdout is the result. A non-zero exit, output that is not one JSON value, or no exit within `--reply-timeout SECS` (1-86400, default 30; the program is killed) answers `-32603` and writes a diagnostic. A program still running when the command ends, or when qmacp gets SIGINT, SIGTERM or SIGHUP, is killed before qmacp exits. At most 8 programs run at once; the reader keeps reading meanwhile. **The agent controls the params and the program runs with your privileges: only name programs that treat their input as untrusted.**
- `--permission ask` (or `permission = "ask"` in the config) prompts on the controlling terminal for each `session/request_permission`: choose an option by number, an empty answer (or end of input) cancels. The terminal is opened before connecting; without one (`/dev/tty`, `CONIN$`/`CONOUT$`) qmacp exits 1 and sends nothing. Prompts never interleave. The same `permission` event as the other policies is emitted. A `--reply*` for `session/request_permission` wins over `ask`.

## Pipe and proxy

`pipe` and `proxy` move raw frames and do not run a client session. They send no `initialize` unless asked and their stdout carries protocol frames only; every diagnostic and error (one JSON line) goes to stderr. Neither is allowed inside `exec`. The full reference is in `skills/qmacp/transports.md`.

```sh
qmacp --spawn 'my-agent --acp' pipe --init --rpc
qmacp --agent ws://127.0.0.1:3030/acp/ws pipe --linger 5
qmacp --quiet --permission reject-once --spawn 'my-agent --acp' pipe --auto-reply
qmacp --agent ws://127.0.0.1:3030/acp/ws proxy
qmacp --spawn 'my-agent --acp' proxy --listen ws://127.0.0.1:9000/acp
```

- `pipe` sends each stdin line that is one JSON object to the agent as written, and prints each inbound frame on one line (same value and key order). Blank lines are ignored; any other line gets a stderr diagnostic and is not sent. Inbound requests are only printed, unless `--auto-reply` answers them with the permission policy and the responders.
- `pipe --rpc`: a line `METHOD [PARAMS]` is sent as a request with an integer id counting up from 1 (`PARAMS` is inline JSON, default `{}`; `#` lines are ignored; a line starting with `{` is sent as is). `pipe --init` sends `initialize` (and `--authenticate`) first with the handshake flags, prints the responses, and continues the ids; a failed handshake ends `pipe` with its exit code.
- After stdin ends, `pipe` waits until every request it sent is answered, up to `--linger SECS` (default 30, 0 = do not wait), then exits 0; requests still unanswered exit 4. If the agent closes first, `pipe` exits 0 when it was a clean close with nothing outstanding, else 2.
- `proxy` forwards frames between a client side and the agent and sends and answers nothing itself. `--listen -` (default) uses qmacp's own stdin and stdout: it exits 0 when stdin ends and 2 when the agent connection ends, even while stdin stays open. `--listen ws://HOST:PORT[/PATH]` accepts WebSocket clients, each with its own agent connection (a `stdio:` agent starts one process per client); one side leaving closes only that pair. `proxy` does not wait for outstanding responses, unlike `pipe`. It prints `listening ws://HOST:PORT/PATH` on stderr (the bound port when PORT is 0) unless `--quiet`.
- **`--listen-public`**: a non-loopback `--listen` address exposes the agent to the network without authentication, so it exits 1 unless this flag is given. Use it only on a network you trust.

## Extensions

A manifest (TOML) adds commands for an ACP extension without a qmacp release, and can carry the extension's `[advertise]`, `[[reply]]` and `[discovery]` tables. The embedded `querymt` manifest covers the `_querymt/*` methods that have no typed command; its commands take typed arguments from the server's request structs (for example `ext querymt worktree status WORKSPACE_ID`), and only `agents add`, `session set-delegate-model` and `schedules create` take one JSON argument as the whole request. The full reference (every key with its type, default and limits, the load order, an example for a non-QueryMT `_com.example/*` extension) is in `skills/qmacp/extensions.md`.

```sh
qmacp ext list --offline
qmacp ext describe querymt worktree list
qmacp --quiet ext querymt worktree list
qmacp --quiet --ext ./acme.toml ext --force acme sync
qmacp --quiet --ext ./acme.toml --use-ext acme prompt --new hi
qmacp --quiet ext list
```

- Sources, in order: embedded `querymt`; `<config dir>/ext/*.toml`; the config's `ext` paths; `QMACP_EXT_PATH`; `--ext PATH` (file or directory). A later source replaces a namespace entirely (stderr note unless `--quiet`). Never the working directory. `--no-ext` skips all but embedded and `--ext`. Only `--ext` is strict (exit 1 before connecting); other invalid manifests are skipped with a note and listed under `skipped`.
- `qmacp ext [--force] NAMESPACE NAME… [ARGS]` sends the command's request after `initialize` and prints the result verbatim (after `unwrap`); `requires` gates the call on advertised support (exit 3, `kind: "unsupported"`, nothing sent; `--force` skips it). Also available in `exec`.
- `[advertise]` and `[[reply]]` apply only for an active namespace: the command's own, `--use-ext NAMESPACE`, or a namespace used by a line of an `exec` batch. Command-line `--advertise` and `--reply*` win.
- `ext list` prints `commands`, `advertised` (every `_meta` key of the initialize result), `discovered` (per namespace with `[discovery]`, with manifest coverage) and `skipped`; `--offline` prints `commands` and `skipped` only. `ext describe` prints one command's definition. Neither offline form connects.

## Commands

Discover: `caps`, `profiles`, `models`, `account`

Account: `account [--provider <name>] [--refresh]` prints `querymt/auth/account`: one entry per provider with `status` (`ok`, `unsupported`, `unauthenticated`, `error`) and, for `ok`, the provider-reported `plan`, usage `limits` (percent used, window, reset time, scope) and `credits`. It fails explicitly when the server does not advertise `auth_account`.

Sessions: `new`, `sessions`, `find`, `inspect`, `status`, `set-title`, `close`

Lifecycle: `get-lifecycle`, `set-lifecycle`; `--resolution any|open|resolved` and `--archive any|excluded|only` filter `sessions` and `find` on the server before pagination. Pins: `pin`, `unpin`; `--pinned` (or `--pinned=false`) filters `sessions` and `find` on the server before pagination. Omitting a filter preserves the existing listing behavior.

Configure: `set-mode` (`build|plan|review`), `set-model`, `set-effort` (`auto|low|medium|high|max`)

Work: `prompt`, `follow`, `watch`, `steer`, `queue`, `discard-queued`, `exec`, `cancel`, `runtime`

### Verified model routing

```sh
qmacp --quiet mesh nodes
qmacp --quiet models --refresh --node "$NODE" --provider "$PROVIDER"
qmacp --quiet new --profile "$PROFILE" --node "$NODE"
qmacp --quiet prompt --new --profile "$PROFILE" --model "$MAIN_MODEL" --node local \
  --mode plan --effort high --delegate-node '*=<label>' --delegate-effort 'coder=high' 'text'
qmacp --quiet set-model "$SESSION_ID" "$MAIN_MODEL" --node "$NODE"
qmacp --quiet status "$SESSION_ID"
qmacp --quiet delegates "$SESSION_ID"
qmacp --quiet set-delegate-model "$SESSION_ID" coder "$DELEGATE_MODEL" --node "$NODE"
qmacp --quiet set-delegate-model "$SESSION_ID" coder --effort inherit
qmacp --quiet set-delegate-model "$SESSION_ID" coder --reset
```

Use discovered IDs and substitute a real delegate ID and node label in the example.
`--node` accepts the reserved `local` (the **connected ACP server**, not the CLI
machine or a remote session owner), an exact peer ID, or a unique case-sensitive
label, in that order. `models` lists separate node copies and combines `--node`
with `--query`, `--provider`, `--refresh`, and `--usage`. Inventory has `node_id`,
`node_label`, and `local`; session status and receipts pair `model` with
`node: {id, label, local}`, or `node: null` if it is unknown.

An explicit main model with no node pins `local`. On creation, `--node` alone
pins the profile's reported main model. Neither flag leaves the profile route
alone. Creation selects the profile, pins the main model, switches mode and
carries the pin into it if needed, sets effort, and verifies delegate assignments
before final main readback. Put creation flags before prompt text. Existing
session prompts accept `--cwd` to reopen a session, but not creation node or
delegate flags.

`--delegate-model AGENT=MODEL`, `--delegate-node AGENT=NODE`, and
`--delegate-effort AGENT=EFFORT` are repeatable on both creation commands.
Named values override `*` per field. A node-only assignment keeps that delegate's
model; a model without a node pins `local`. An effort-only assignment preserves
the route without looking it up. `inherit` uses parent effort; `auto` is an explicit
override. Only `--reset` restores the profile model and parent effort without a
node override; do not combine it with a model, node, or effort argument.

A pin requires strict routing v1 and an exact advertisement on the requested node
in a completed catalog refresh. Cached entries for an unavailable peer do not
count, and qmacp never falls back to another copy. Readback, not the write reply
or an event, confirms the effective pair (including any default recipe). The
first prompt waits for setup to be verified. Receipts do not reserve quota or
prove inference; mesh policy is checked again when the provider is used.

If setup fails after creation, keep `recovery.sessionId`; the first prompt was
not submitted. Delegate writes use successive revisions. On partial failure,
keep `confirmedDelegates` and the failed `agentId` and `expectedRevision`.
After a lost reply or unverified write, read `status` or `delegates` before
retrying. qmacp never retries a write or rolls back earlier confirmed assignments.

### Mesh access

`mesh nodes` lists discoverable nodes; the other `mesh` commands require the
server to advertise mesh access v1. Copy the peer ID from the node listing and
the revision from `outgoing.revision`. Use the revision returned by each
successful write for the next write.

ACP is unauthenticated. When the mesh access store is configured, every ACP
connection can read and change mesh sharing policy. Deployments may run ACP
behind a proxy if needed. Built-in ACP authentication is planned separately.

```sh
qmacp --quiet mesh nodes
qmacp --quiet mesh get "$PEER_ID"
qmacp --quiet mesh set-quota "$PEER_ID" --expected-revision "$REV" \
  --provider "$PROVIDER_ID" --model "$MODEL_ID" --tokens 2.5M --window daily --operation reconfigure
qmacp --quiet mesh set "$PEER_ID" --expected-revision "$REV" --grant '{"mode":"none"}'
qmacp --quiet mesh clear "$PEER_ID" --expected-revision "$REV"   # back to host defaults
qmacp --quiet mesh reset-quota "$PEER_ID" --expected-revision "$REV" --provider "$PROVIDER_ID"
qmacp --quiet mesh watch "$PEER_ID" --timeout 30
qmacp --quiet mesh account-usage "$PEER_ID" --provider "$PROVIDER_ID" --model "$MODEL_ID"
```

`models --usage` adds the usage behind the listed models, grouped as the
desktop model picker groups it. `providerUsage` has one entry per provider:
this node's `account`, or for a mesh peer's provider (`nodeId`) its
`hostAccount` and provider-wide `grantQuotas`. A model's own `modelUsage` is
only a grant quota set on that model. Anything a server or peer does not offer,
such as an older install, is listed in `usageUnavailable` instead; the model
list is never withheld.

`mesh account-usage` reads the plan, usage limits and resets of the peer's own
account for one provider, as the peer shares them with nodes that may use
`--model`. Any model of that provider works: the account is the provider's.
`usage` is absent when the peer shares none.

`--tokens` takes a positive whole-token count up to `9223372036854775807`. Use a bare
integer (`2500000`) or decimal notation with `k` (thousands) or `M` (millions),
for example `500k` or `2.5M`. A value that represents a fraction of a token is
rejected rather than rounded. For `--operation update`, omit `--window` to keep
the existing quota's cadence. The write still uses your `--expected-revision`.

Full includes shell access. A Custom grant accepts an optional boolean `shell`
(default `false`). Setting `shell` to `true` requires `filesystem: true`, and
filesystem access requires `sessions: true`.

`mesh watch` waits for one hint, not a state snapshot. Run `mesh get` after the
hint. On a conflict or uncertain write, refresh and review before retrying. See
[mesh sharing and quotas](../../docs/docs/agent/mesh.md#peer-sharing-and-quotas)
for persistence and downgrade behavior.

### Session workflows

`prompt --new TEXT` creates a session. `prompt SESSION_ID TEXT` continues one. `-` reads the prompt from stdin. `--delivery auto` prompts when idle, steers when the turn is steerable, otherwise queues. Auto delivery and idle waits require the updated backend observation metadata; unknown/unavailable status is not usable.

Prompt/follow/watch wait for self-session idle, including queued turns, not for
child workflows or detached processes. Idle is not task success. Idle results
retain runtime observation health and separate direct delegation activity.

`queue SESSION_ID -` and `steer SESSION_ID -` read stdin and return a submission
receipt without loading history. `prompt --delivery queue|steer --until-idle false`
also returns after submission; idle/direct prompt delivery still waits for its turn.

`discard-queued` takes the `inputId` from an `input_state` event. That is the same value as `clientInputId` from the submit response.

`cancel` sends a cancellation notification for the current turn. Its
`cancellationState: "notification_sent"` confirms the local write/flush, not run
termination or task success. It does not discard queued inputs or cancel children.

`find` reports `pagesScanned`, `truncated`, `pageCapReached`, and `stopReason`
so callers can distinguish a complete search from a result/page limit.

Lifecycle updates are explicit desired states, not toggles. At least one field is required; omitted fields remain unchanged. `caps` reports lifecycle feature/method support, and lifecycle commands/filters fail explicitly when the server does not advertise support. Session summaries preserve available lifecycle data in `_meta.querymt.lifecycle` and pin data in `_meta.querymt.pin`, omitting each when unavailable. Pin commands and filters fail explicitly when the server does not advertise pin support.

```sh
qmacp --quiet get-lifecycle "$SESSION_ID"
qmacp --quiet set-lifecycle "$SESSION_ID" --resolved true
qmacp --quiet set-lifecycle "$SESSION_ID" --resolved false --archived true
qmacp --quiet sessions --resolution open --archive excluded
qmacp --quiet find --query 'build' --resolution resolved --archive only
qmacp --quiet pin "$SESSION_ID"
qmacp --quiet unpin "$SESSION_ID"
qmacp --quiet sessions --pinned
qmacp --quiet find --query 'build' --pinned=false
```

Rename a local session with `set-title SESSION_ID TITLE`, or clear the saved
name with `set-title SESSION_ID --reset`. The command requires the agent to
advertise `querymt/session/setTitle` and returns `ok`, the effective `title`
(which may be `null` after reset), and the persisted `updatedAt`.

```sh
qmacp --quiet set-title "$SESSION_ID" 'Build investigation'
qmacp --quiet set-title "$SESSION_ID" --reset
```

`exec` runs several commands on one connection. It is not a shell. Lifecycle, pin, and title commands are supported in `exec` too:

```sh
qmacp --quiet exec <<EOF
get-lifecycle $SESSION_ID
set-lifecycle $SESSION_ID --resolved false
sessions --resolution open --archive excluded
pin $SESSION_ID
sessions --pinned
EOF
```

## Output

Most commands, including `new`, print one JSON object. `prompt`, `follow`, and
`exec` stream NDJSON. Opt in to `new --stream` for an early creation receipt and
a final `type: done` result. `watch` also emits `runtime` events.

Exit codes: 0 ok, 1 usage, 2 connection, 3 RPC, 4 timeout or cancel.

Errors are one JSON object `{"ok": false, "error", "code", "kind"}`. `kind` is
`usage` (exit 1), `connection` or `agent_exited` (2), `rpc`, `unsupported` or
`decode` (3), `timeout` or `output_closed` (4). `unsupported` means the agent
lacks something the command needs, such as a `-32601` answer. When the agent
returned a JSON-RPC error, `rpcError` holds its `code`, `message` and `data`;
failures without one omit it. The exit code follows the kind, never the message
text.

If stdout is closed (for example `qmacp follow ID | head -1`), the command stops,
writes `kind: "output_closed"` on stderr and exits 4. Remote work is not
cancelled.

`caps` reports `querymt: null` for an agent without the QueryMT extensions. If the
agent answers `_querymt/capabilities` with another RPC error, the error object is
in `querymtError`; a lost connection fails the command with exit 2.

`exec` lines split on unquoted whitespace. Single quotes are literal. Inside
double quotes `\"` and `\\` are escapes; other backslashes are literal, as are
backslashes outside quotes, so `status ID --cwd C:\work\repo` works. An
unterminated quote rejects the whole batch before anything runs:

```sh
qmacp exec 'status SESSION --cwd C:\work\repo' 'prompt --new "fix the build"'
```

Event types: `session`, `submitted`, `text`, `tool`, `delegation`, `mode`, `plan`, `input_state`, `permission`, `elicitation`, `runtime`, `update`, `done`.

`delegation` records describe workflow lifecycle separately from dispatch `tool`
status. Compact `inspect` includes snapshot `delegations`; successful dispatch
alone does not establish delegation success.

Submission receipts retain `clientInputId`; partial-failure errors include known
IDs and delivery state in `recovery`. Acceptance is not task completion. See
[CLI output and recovery](skills/qmacp/cli.md#output) for details.

Elicitation is cancelled and emitted as an event.

## Library

The `qmacp` crate also exports its native ACP client and shared session helpers.
Embedded callers can receive compact events without writing to stdout:

```rust,no_run
use qmacp::{client::AcpClient, policy::PermissionPolicy};

# async fn example() -> anyhow::Result<()> {
let (events_tx, mut events_rx) = tokio::sync::mpsc::channel(64);
let events = tokio::spawn(async move {
    while let Some(event) = events_rx.recv().await {
        // Forward or collect events; do not write them to an MCP stdout stream.
        drop(event);
    }
});
let client = AcpClient::connect_with_events(
    "ws://127.0.0.1:3030/acp/ws",
    "127.0.0.1:3030/acp/ws",
    PermissionPolicy::Cancel,
    events_tx,
).await?;
let initialized = client.initialize().await?;
assert_eq!(initialized.protocol_version, qmacp::protocol::schema::ProtocolVersion::V1);
drop(client);
events.await?;
# Ok(())
# }
```

The caller must continuously drain the bounded event receiver while operations
are running. Library-mode assistant text is limited to 1 MiB and reports
truncation alongside the text through `finish_assistant_text()`.
`connect(..., stream_events)` retains the CLI event sink and unbounded assistant
text behavior; `stream_events` does not affect explicit text capture. The CLI and library use
the same implementation of WebSocket RPCs, permissions, and event parsing.

Dropping a client aborts its reader/writer tasks and releases the connection;
it does not cancel remote work or close the remote session. Explicit
`cancel(session_id).await` waits until its ACP notification has been written,
not until the remote turn has stopped. URL normalization and endpoint redaction
are available in `qmacp::url`, and ACP schema types in `qmacp::protocol`.

Secure WebSockets use native trust roots and an explicit connection-local ring
provider. The library does not install or replace rustls's process-wide crypto
provider, even when an embedding application also enables AWS-LC.
