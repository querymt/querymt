# qmacp-cli-contract Specification

## Purpose

Defines the stable command-line contract every qmacp command follows: how results and errors are printed, how exit codes are chosen, how batch lines are parsed, how permission requests are answered, how settings are saved, and how typed commands behave on agents without QueryMT extensions.

## Requirements

### Requirement: Typed command output is unchanged

Existing typed commands (for example `caps`, `profiles`, `sessions`, `prompt`, `mesh`) SHALL keep printing one JSON object with `ok: true` merged into it, or NDJSON for streaming commands. For QueryMT extension results tagged as `{status, data}`, they SHALL continue to report the `data` payload. Only the raw commands defined by `qmacp-raw-rpc` print results verbatim.

#### Scenario: Typed profiles output keeps the ok field
- **WHEN** `qmacp profiles` succeeds against a server that returns `{"profiles": []}`
- **THEN** stdout is one JSON object `{"profiles": [], "ok": true}` and the exit status is 0

### Requirement: Verbatim output keeps value and key order

Where a qmacp spec says a result or frame is printed or forwarded verbatim, qmacp SHALL emit the same JSON value with object keys in the received order, as compact JSON on one line, or indented where `--pretty` applies. qmacp SHALL NOT promise the received bytes: whitespace, the spelling of numbers and string escapes can differ.

#### Scenario: Key order of a result is preserved
- **WHEN** the server answers a `call` with `{"z":1,"a":{"y":2,"b":3}}`
- **THEN** stdout is exactly `{"z":1,"a":{"y":2,"b":3}}`

### Requirement: RPC errors are reported with their JSON-RPC structure

When a command fails because the peer returned a JSON-RPC error, the error JSON SHALL keep the `ok: false`, `error` (string) and `code` (exit code) fields. It SHALL add `rpcError` with the peer's `code`, `message`, and `data` when present. Failures without a JSON-RPC error object SHALL omit `rpcError`.

#### Scenario: Server error data is preserved in error output
- **WHEN** a command's request is answered with `{"code": -32000, "message": "conflict", "data": {"code": "mesh_access_conflict"}}`
- **THEN** stdout contains `"rpcError": {"code": -32000, "message": "conflict", "data": {"code": "mesh_access_conflict"}}`, `ok` is false and the exit status is 3

#### Scenario: Transport failures carry no rpcError
- **WHEN** the connection closes before a request is answered
- **THEN** the error JSON has no `rpcError` field and the exit status is 2

### Requirement: Error output names the failure kind

Every error JSON object SHALL carry `kind`, one of:

- `usage` (exit 1)
- `connection`, `agent_exited` (exit 2)
- `rpc`, `unsupported`, `decode` (exit 3)
- `timeout`, `output_closed` (exit 4)

`unsupported` SHALL mean the agent lacks something the command needs: a request the command needed was answered `-32601`, a needed capability is not advertised, or a manifest gate failed.

#### Scenario: Usage error carries kind usage
- **WHEN** a user runs `qmacp call _x/m '{bad'`
- **THEN** the error JSON has `kind: "usage"` and `code: 1`

#### Scenario: Peer error carries kind rpc
- **WHEN** a command's request is answered with error code -32000
- **THEN** the error JSON has `kind: "rpc"` and `code: 3`

#### Scenario: Method not found carries kind unsupported
- **WHEN** a user runs `qmacp call _x/missing` and the agent answers `-32601`
- **THEN** the error JSON has `kind: "unsupported"`, `rpcError.code` equal to -32601, and the exit status is 3

### Requirement: Exit codes are chosen by failure kind, not message text

qmacp SHALL keep its exit codes: 0 ok, 1 usage, 2 connection, 3 RPC, 4 timeout or cancel. A JSON-RPC error from the peer SHALL exit 3 whatever its message text. A local request deadline SHALL exit 4. A lost or failed transport SHALL exit 2. A response that cannot be decoded SHALL exit 3.

#### Scenario: An RPC error mentioning a timeout exits as an RPC error
- **WHEN** the peer answers with a JSON-RPC error whose message is `upstream WebSocket timed out`
- **THEN** qmacp exits 3, not 2 or 4

#### Scenario: Undecodable response exits as an RPC error
- **WHEN** the peer answers `session/new` with a result that does not match the ACP response shape and whose text mentions `WebSocket`
- **THEN** qmacp exits 3 with `kind: "decode"`

#### Scenario: Request deadline exits as timeout
- **WHEN** a request is not answered within its timeout
- **THEN** qmacp exits 4 and the error names the method that timed out

### Requirement: Stream commands keep errors off stdout

`listen`, `pipe`, `proxy` and `serve` SHALL write only protocol frames to stdout. When one of them fails, it SHALL write the error JSON object as one line on stderr and nothing on stdout. Every other command SHALL keep writing its error JSON on stdout.

#### Scenario: Pipe failure leaves stdout clean
- **WHEN** `qmacp --agent ws://127.0.0.1:1/ pipe` cannot connect
- **THEN** stdout is empty, stderr holds one error JSON line with `kind: "connection"`, and the exit status is 2

#### Scenario: Listen failure leaves stdout clean
- **WHEN** `qmacp listen` has printed one frame and the connection then fails
- **THEN** stdout holds only that frame, and the error JSON is on stderr

### Requirement: qmacp stops when stdout is closed

If writing to stdout fails because the reader has gone (broken pipe), qmacp SHALL stop the command, close its connection and exit with status 4 without writing to stdout again. It SHALL write an error JSON line with `kind: "output_closed"` to stderr. It SHALL NOT send a cancellation for remote work.

#### Scenario: Follow stops after the reader closes stdout
- **WHEN** `qmacp follow SESSION_ID` streams events into a pipe whose reader exits after the first line
- **THEN** qmacp exits 4 within one second of the next event, stderr holds an error with `kind: "output_closed"`, and the server receives no `session/cancel`

### Requirement: Caps distinguishes unsupported QueryMT extensions from failures

`caps` SHALL report `querymt: null` with no `querymtError` when the agent answers `_querymt/capabilities` with `-32601`. For any other JSON-RPC error it SHALL report `querymt: null` and `querymtError` holding the error object. It SHALL fail with exit 2 when the transport fails during that request.

#### Scenario: Caps against a non-QueryMT agent
- **WHEN** the agent answers `_querymt/capabilities` with `-32601`
- **THEN** `caps` exits 0 with `querymt: null` and no `querymtError`

#### Scenario: Caps reports a failing QueryMT capability request
- **WHEN** the agent answers `_querymt/capabilities` with `{"code": -32603, "message": "internal"}`
- **THEN** `caps` exits 0 with `querymt: null` and `querymtError.code` equal to -32603

#### Scenario: Caps fails when the connection drops during discovery
- **WHEN** the connection closes while `_querymt/capabilities` is outstanding
- **THEN** `caps` exits 2

### Requirement: Exec lines support quoting and escapes

`exec` SHALL split each line on unquoted whitespace. Text in single quotes SHALL be literal. Inside double quotes, `\"` SHALL produce `"` and `\\` SHALL produce `\`; any other backslash SHALL be kept. Outside quotes, backslashes SHALL be literal so Windows paths need no escaping. A line with an unterminated quote SHALL be a usage error, and no command in the batch runs.

#### Scenario: Exec passes JSON containing quotes
- **WHEN** an exec line is `call _x/echo "{\"a\": \"b c\"}"`
- **THEN** the `call` command receives the params `{"a": "b c"}`

#### Scenario: Exec keeps unquoted Windows paths
- **WHEN** an exec line is `status SESSION --cwd C:\work\repo`
- **THEN** the cwd argument is `C:\work\repo`

#### Scenario: Unterminated quote rejects the whole batch
- **WHEN** the second of two exec lines contains an unterminated `"`
- **THEN** qmacp exits 1 and sends no request for either line

### Requirement: Exec rejects commands that cannot share a batch

`exec` SHALL reject, as a usage error before any line runs, a batch that contains `listen`, `pipe`, `proxy`, `serve` or `mesh watch`. When the batch itself is read from stdin, it SHALL also reject a line whose command reads a payload from stdin (`-`).

#### Scenario: Exec rejects a pipe line
- **WHEN** an exec batch holds the lines `caps` and `pipe`
- **THEN** qmacp exits 1 and sends no request for either line

#### Scenario: Exec from stdin rejects a call reading stdin
- **WHEN** an exec batch read from stdin holds the line `call _x/m -`
- **THEN** qmacp exits 1 and sends no `_x/m` request

### Requirement: Permission policy never substitutes another option kind

With `--permission allow-once` or `reject-once`, qmacp SHALL select an option of exactly that kind. If the request offers none, it SHALL answer `cancelled` and SHALL NOT pick another option such as `allow_always`.

#### Scenario: Allow-once cancels when only allow-always is offered
- **WHEN** a permission request offers only an `allow_always` option and the policy is `allow-once`
- **THEN** qmacp answers with the `cancelled` outcome and emits a `permission` event with `cancelled: true`

### Requirement: Permission requests can be answered interactively

`--permission ask` SHALL show each permission request on the controlling terminal, with the tool title and numbered options, and answer with the option the user picks. An empty answer or end of input SHALL answer `cancelled`. It SHALL use the terminal device, not stdin or stdout. Without a controlling terminal, qmacp SHALL exit 1 before connecting. The default policy SHALL stay `allow-once`.

#### Scenario: Ask selects the chosen option
- **WHEN** a permission request offers an `allow_once` option first and a `reject_once` option second, and the user enters `2`
- **THEN** qmacp answers with the `reject_once` option's id and emits a `permission` event with `kind: "rejectOnce"`

#### Scenario: Ask treats an empty answer as cancel
- **WHEN** the user presses Enter without a number
- **THEN** qmacp answers with the `cancelled` outcome

#### Scenario: Ask without a terminal is a usage error
- **WHEN** `qmacp --permission ask prompt --new hi` runs in a process with no controlling terminal
- **THEN** qmacp exits 1 and does not connect

### Requirement: Settings can be saved in a config file

qmacp SHALL read `<qmacp config dir>/config.toml` when it exists, or the file named by `--config PATH` instead. `--no-config` SHALL skip it. The qmacp config dir SHALL be `QMACP_CONFIG_DIR` when set, otherwise `<user config dir>/qmacp`. A missing `--config` path, an unknown key, a wrong type or an invalid value SHALL exit 1 naming the file and key, before connecting. `--help` and `--version` SHALL work with an invalid file.

#### Scenario: Unknown config key is rejected
- **WHEN** `config.toml` holds a top-level key `colour` and a user runs `qmacp caps`
- **THEN** qmacp exits 1 naming the file and `colour`, and does not connect

#### Scenario: No-config ignores a broken file
- **WHEN** the same file exists and a user runs `qmacp --no-config caps`
- **THEN** the command runs as if there were no file

#### Scenario: Missing explicit config path
- **WHEN** a user runs `qmacp --config ./missing.toml caps`
- **THEN** qmacp exits 1 naming the missing path

### Requirement: Config file top-level keys

The config file SHALL contain `version` (integer, required, must be `1`). It MAY contain:

- `default_agent`: string, default none. The `[agent.NAME]` entry used when no address is given.
- `[defaults]`: table of setting keys, default empty.
- `[agent.NAME]`: one table per named agent. NAME is 1–64 characters of `[A-Za-z0-9_.-]`.

A `default_agent` that names no entry SHALL be a usage error.

#### Scenario: Unsupported config version is rejected
- **WHEN** `config.toml` declares `version = 2`
- **THEN** qmacp exits 1 naming the file and `version`

#### Scenario: Default agent names a missing entry
- **WHEN** `config.toml` has `default_agent = "lab"` and no `[agent.lab]`
- **THEN** qmacp exits 1 naming the file and `default_agent`

### Requirement: Config agent entries hold an address

Each `[agent.NAME]` SHALL define `agent.NAME.address` (string, required): any address form of `qmacp-transports` except `@NAME`. It MAY define any setting key. `--agent @NAME` and `default_agent` select an entry, and its settings then apply to the command.

#### Scenario: Named agent supplies the address
- **WHEN** `config.toml` has `[agent.lab]` with `address = "ws://127.0.0.1:9000/acp"` and a user runs `qmacp --agent @lab caps`
- **THEN** qmacp connects to `ws://127.0.0.1:9000/acp`

#### Scenario: Agent entry without an address is rejected
- **WHEN** `[agent.lab]` has no `address`
- **THEN** qmacp exits 1 naming the file and `agent.lab.address`

### Requirement: Config connection setting keys

`[defaults]` and `[agent.NAME]` SHALL accept these keys, each with the meaning of the flag named:

- `headers`: array of `"Name: value"` strings, default `[]` (`-H`).
- `cacert`: string path, default none (`--cacert`).
- `permission`: `"allow-once"`, `"reject-once"`, `"cancel"` or `"ask"`, default `"allow-once"`.
- `request_timeout_secs`: integer 1–86400, default 30.
- `connect_timeout_secs`: integer 1–300, default 10.

#### Scenario: Config timeout out of range is rejected
- **WHEN** `[defaults]` has `request_timeout_secs = 0`
- **THEN** qmacp exits 1 naming the file and `defaults.request_timeout_secs`

#### Scenario: Saved request timeout is applied
- **WHEN** `[defaults]` has `request_timeout_secs = 2` and `qmacp call _x/slow` runs against a server that never answers
- **THEN** qmacp exits 4 after about 2 seconds

### Requirement: Config handshake and extension setting keys

`[defaults]` and `[agent.NAME]` SHALL also accept:

- `meta`: table, default empty (`--meta`).
- `advertise`: table of key to value, default empty (`--advertise`).
- `client_name`, `client_version`: strings, default qmacp's own name and version.
- `authenticate`: string method ID, default none (`--authenticate`).
- `ext`: array of manifest paths, default `[]` (`--ext`). A relative path SHALL resolve against the config file's directory.

#### Scenario: Config advertise entry reaches initialize
- **WHEN** `[agent.lab]` has `advertise = { "com.example/workspace" = true }` and a user runs `qmacp --agent @lab caps`
- **THEN** the `initialize` request carries `clientCapabilities._meta["com.example/workspace"] = true`

#### Scenario: Config manifest path is relative to the file
- **WHEN** `/cfg/config.toml` has `ext = ["ws.toml"]` under `[defaults]`
- **THEN** qmacp loads `/cfg/ws.toml` whatever the working directory is

### Requirement: Settings follow a fixed precedence

For each setting qmacp SHALL use the first value found in: the command-line flag, the environment variable, the selected `[agent.NAME]` entry, `[defaults]`, the built-in default. `headers` from all sources SHALL be sent, a higher source replacing a header of the same name. `meta` and `advertise` SHALL merge, the higher source winning per key. `--allow-insecure` SHALL never be read from the file.

#### Scenario: Flag overrides the agent entry
- **WHEN** `[agent.lab]` has `request_timeout_secs = 60` and a user runs `qmacp --agent @lab --request-timeout 2 call _x/slow` against a server that never answers
- **THEN** qmacp exits 4 after about 2 seconds

#### Scenario: Agent entry overrides defaults
- **WHEN** `[defaults]` has `client_name = "a"`, `[agent.lab]` has `client_name = "b"`, and a user runs `qmacp --agent @lab caps`
- **THEN** the `initialize` request carries `clientInfo.name = "b"`

#### Scenario: Header from the command line replaces the saved one
- **WHEN** `[agent.lab]` has `headers = ["X-Team: a", "X-Env: dev"]` and a user passes `-H 'x-team: b'`
- **THEN** the handshake carries `X-Team: b` once and `X-Env: dev`

### Requirement: Prompt works without QueryMT runtime extensions

When the agent answers `_querymt/session/runtimeState` with `-32601`, `prompt` SHALL treat the session's runtime as unobservable instead of failing. With `--delivery auto` it SHALL send a plain `session/prompt`. It SHALL finish when that request returns, printing the `done` object with `observationState: "prompt_returned"` and the stop reason. An explicit `--delivery steer` or `queue` SHALL fail with exit 3 and `kind: "unsupported"`.

#### Scenario: New prompt on an agent without runtime state
- **WHEN** a user runs `qmacp prompt --new hi` against an agent that answers `session/new` and `session/prompt` and answers every `_querymt/*` method with `-32601`
- **THEN** qmacp exits 0 and the `done` object has `observationState: "prompt_returned"` and the agent's stop reason

#### Scenario: Prompt to an existing session falls back to plain delivery
- **WHEN** a user runs `qmacp prompt s1 hi` against the same agent, which advertises `loadSession`
- **THEN** the agent receives `session/load` for `s1`, then `session/prompt`, and qmacp exits 0

#### Scenario: Explicit steer on an agent without it is unsupported
- **WHEN** a user runs `qmacp prompt --delivery steer s1 hi` against the same agent
- **THEN** qmacp exits 3 with `kind: "unsupported"` and sends no `session/prompt`

### Requirement: Sessions are opened only with advertised methods

When a command opens an existing session, qmacp SHALL send `session/resume` only if the initialize result advertises `agentCapabilities.sessionCapabilities.resume`, and `session/load` only if `agentCapabilities.loadSession` is true. It SHALL keep trying resume first and load second. If the agent advertises neither, qmacp SHALL exit 3 with `kind: "unsupported"` and send neither request.

#### Scenario: Load-only agent is not sent a resume
- **WHEN** an agent advertises `loadSession: true` and no resume capability, and a user runs `qmacp listen --attach s1 --count 1`
- **THEN** the agent receives `session/load` and no `session/resume`

#### Scenario: Agent that can neither load nor resume
- **WHEN** an agent advertises neither capability and a user runs `qmacp prompt s1 hi`
- **THEN** qmacp exits 3 with `kind: "unsupported"` and sends neither `session/load` nor `session/resume`

### Requirement: QueryMT-only commands fail clearly on other agents

A typed command that needs a QueryMT extension method SHALL exit 3 with `kind: "unsupported"` when the agent answers that method with `-32601`, and the error SHALL name the method. This covers `follow`, `watch`, `runtime`, `steer`, `queue` and every other command built on a `_querymt/*` method. The `follow` error SHALL point to `listen --attach`.

#### Scenario: Follow on an agent without runtime state
- **WHEN** a user runs `qmacp follow s1` against an agent that answers `_querymt/session/runtimeState` with `-32601`
- **THEN** qmacp exits 3 with `kind: "unsupported"`, and the error text names the method and `listen --attach`

#### Scenario: Profiles on an agent without the extension
- **WHEN** a user runs `qmacp profiles` against an agent that answers `_querymt/profiles` with `-32601`
- **THEN** qmacp exits 3 with `kind: "unsupported"`
