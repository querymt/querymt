# Proposal: Make qmacp a universal ACP tool

## Why

qmacp only works as a client for QueryMT sessions. Its typed commands reach roughly a third of the `querymt/*` extension methods (a source count finds 22 names in qmacp against 63 in the agent's extension handler). It cannot send an arbitrary request or notification. It drops most inbound extension notifications and `_meta`. It cannot answer agent-to-client requests other than permission and elicitation, and it only uses WebSocket, while stdio is ACP's primary transport. Adding a command for every extension at compile time does not scale.

qmacp should be the general ACP tool, in the way curl, netcat and socat are for their protocols. That means three things:

- It connects to any ACP agent, not only QueryMT. The everyday commands (`prompt`, session listing, `listen`) work without QueryMT extensions, and an address is not rewritten to QueryMT's port and path.
- It speaks any extension at runtime: send a custom object on a custom method, advertise a capability, observe what comes back, and answer the agent's requests.
- It is pleasant to script: one address syntax, saved settings, errors that say what kind of failure happened, and stream commands whose stdout carries only protocol frames.

The same review found reliability bugs that a general tool would make worse:

- A malformed inbound request goes unanswered.
- RPC errors lose their structure.
- Writes to a closed stdout are ignored.
- Exit codes are classified by matching message substrings.
- `exec` lines cannot carry JSON that contains quotes.

## What Changes

The work ships in phases inside this one change. Each phase has its own tests, docs and gate:

1. Fixes to existing behavior.
2. Client refactor, starting with an evaluation of the ACP SDK's connection layer.
3. Agent addresses, saved settings, stdio agents, the mock agent and agents without QueryMT extensions.
4. Raw RPC.
5. Inbound observation and responders.
6. Extension manifests.
7. `pipe` and `proxy`.

**Fixes to existing behavior**
- qmacp answers a permission or elicitation request whose params do not parse with JSON-RPC `-32602`. Today it sends no reply, and the agent waits forever.
- Error JSON gains `kind` (for example `usage`, `connection`, `agent_exited`, `rpc`, `unsupported`, `timeout`) and a structured `rpcError` object (`code`, `message`, `data`) next to the existing `error` string.
- Exit codes come from error types, not message text. A server RPC error always exits 3.
- **BREAKING (CLI)**: if stdout is closed (for example `qmacp follow … | head`), qmacp stops, reports on stderr and exits 4. It no longer runs to completion while discarding output. Remote work is not cancelled.
- **BREAKING (CLI)**: `caps` reports `querymt: null` only when the agent answers `-32601`. Other RPC errors are reported in `querymtError`. A transport failure fails the command with exit 2.
- **BREAKING (CLI)**: inside double quotes in `exec` lines, `\"` and `\\` are now escapes. Single quotes stay literal.
- The skill docs now say what the code already does: `allow-once` and `reject-once` cancel when the wanted option kind is missing. They never pick another option.

**Agent addresses and saved settings**
- One address syntax, `-a/--agent ADDR`:
  - `ws://…` or `wss://…`
  - `stdio:PROGRAM ARGS`, which starts the agent as a subprocess
  - `HOST[:PORT][/PATH]`, the shorthand for a QueryMT server
  - `@NAME`, an entry in the config file

  `--url` and `--spawn 'PROGRAM ARGS'` stay as shorthands. The syntax leaves room for other transports later.
- **BREAKING (CLI, qmacp and qmcp)**: a full `ws://` or `wss://` URL is used exactly as given. qmacp no longer adds port 3030 or the path `/acp/ws` to it. Those defaults apply only to the `HOST[:PORT][/PATH]` shorthand. `qmcp --url` and `QMCP_ACP_URL` follow the same rule because they share the address code.
- A config file, `<config dir>/qmacp/config.toml`, holds named agents and default settings (address, headers, trust roots, permission policy, timeouts, meta, advertised capabilities, client info, authentication and manifest paths). Flags win over environment variables, which win over the file. `QMACP_AGENT` sets the address, `--config PATH` and `--no-config` select or skip the file, and `QMACP_CONFIG_DIR` moves the directory.
- A spawned agent runs in its own process group. qmacp closes its stdin, then terminates the agent and everything it started. It does the same when qmacp is interrupted. If the agent exits early, the error carries its exit status and the end of its stderr. Program arguments never appear in logs or errors.
- `--connect-timeout`, `-H/--header 'Name: value'` (values redacted everywhere) and `--cacert PEM`, which also works when the system has no trust roots.

**Agents without QueryMT extensions**
- `prompt` works on any agent. When the agent does not implement QueryMT's runtime method, automatic delivery sends a plain `session/prompt`, and the command finishes when that request returns, reporting `observationState: "prompt_returned"`.
- qmacp sends `session/resume` or `session/load` only when the agent advertises it.
- Commands that need a QueryMT extension (`follow`, `watch`, `runtime`, `steer`, `queue` and the other QueryMT-only commands) fail with exit 3 and `kind: "unsupported"` when the agent answers `-32601`. `follow` points to `listen --attach`.

**Raw RPC (curl mode)**
- `qmacp call METHOD [PARAMS]` and `qmacp notify METHOD [PARAMS]` send the method name exactly as given; `_` is never added.
- Params can be given as inline JSON, `@file`, `-` (stdin), or repeated `--param key=value` and `--param key:=json`. Nesting uses brackets (`filter[pinned]:=true`), so reverse-DNS keys that contain dots stay one key.
- `call` prints the JSON-RPC result verbatim: the same value and key order, on one line. It does not add `ok` and does not unwrap `data`.
- The global `--meta JSON|@file` merges into the params `_meta` of every request and notification qmacp sends, including `initialize`. `--request-timeout` sets the per-request wait; a command's own `--timeout` stays its overall deadline.
- Handshake controls:
  - `--protocol-version N`
  - `--client-capabilities JSON|@file` replaces the advertised capabilities
  - `--advertise KEY=JSON` adds entries to `clientCapabilities._meta`, the ACP-standard way to advertise an extension
  - `--client-name` and `--client-version`
  - `--authenticate METHOD_ID` runs ACP `authenticate` after `initialize`
- `caps --raw` prints the agent's `initialize` result verbatim.

**Inbound observation and responders (netcat mode)**
- `qmacp listen` prints matching inbound requests and notifications verbatim as NDJSON, without dropping any. Filters:
  - by method, with exact names or a `prefix*` pattern
  - by JSON-pointer match
  - by count and timeout

  `--attach SESSION_ID` opens a session first so its updates flow. A clean close by the agent exits 0.
- The global `--trace PATH|-` writes every inbound and outbound frame, with connection, direction and timestamp, to a file or stderr. Text that is not JSON is recorded too.
- With the global `--extension-events` flag, which is off by default, streams and the library event channel carry `_`-prefixed notifications as `{"type":"extension"}` events.
- Scripted responders for agent-to-client requests: `--reply METHOD=JSON|@file`, `--reply-error METHOD=CODE[:MESSAGE]` and `--reply-exec METHOD=PROGRAM`. METHOD can be a `prefix*` pattern, and a reply can echo fields of the request. `--reply-exec` runs without a shell, receives the request on stdin and writes the result on stdout, bounded by `--reply-timeout`. An explicit responder replaces the built-in permission or elicitation handling. Requests with no handler still get `-32601` and are reported on stderr.
- `--permission ask` shows each permission request on the terminal and answers with the user's choice. The default stays `allow-once`.

**Runtime extension manifests**
- Manifests are data-only TOML files that turn into `qmacp ext NAMESPACE COMMAND…` subcommands at startup.
- They are loaded from the embedded `querymt` manifest, `<config dir>/qmacp/ext/`, the config file, `QMACP_EXT_PATH` and `--ext PATH`, never from the working directory. A later source replaces an earlier one with the same namespace. Only `--ext` files are strict: a broken installed manifest is skipped with a diagnostic, so unrelated commands keep working. `--no-ext` skips installed manifests.
- Each command describes one request or notification: typed arguments, a params template where a string that is exactly `"{arg}"` is replaced by the value, an optional `requires` gate checked before sending (`ext --force` skips it), and an optional JSON-pointer unwrap.
- A manifest can carry a whole extension: `[advertise]` adds client-capability entries and `[[reply]]` answers the agent's requests. Both apply only while that namespace is in use (`ext NAMESPACE …` or `--use-ext NAMESPACE`), so an installed manifest never changes the default handshake.
- A manifest can declare a `[discovery]` call. `qmacp ext list` then reports what the agent offers per namespace, next to the manifest commands and the extension keys the agent advertises in `_meta` of its initialize result. No namespace is built into the listing. `ext list --offline` and `ext describe` work without a connection.
- The embedded `querymt` manifest covers QueryMT extension methods that have no typed command, such as worktrees, schedules, auth, agents, undo/redo, history and remote sessions.

**Bridges and mock agent (socat mode)**
- `qmacp pipe` connects stdin and stdout to the agent verbatim, with no automatic replies unless `--auto-reply` is set. With `--rpc`, a line `METHOD [PARAMS]` becomes a request with a generated id, so a multi-step flow runs on one connection without hand-written envelopes. `--init` does the handshake first.
- `qmacp proxy` forwards frames between a client side (`--listen -` for its own stdin and stdout, or `--listen ws://…`) and the agent. A non-loopback listener requires `--listen-public`.
- `qmacp serve --script FILE` runs a scripted mock ACP agent on the same `--listen` forms. Rules can answer, delay, stay silent, close, exit, write raw text and send agent-to-client requests, which makes it the fixture for qmacp's own tests and for testing other clients.
- `listen`, `pipe`, `proxy` and `serve` write only protocol frames to stdout. Their errors go to stderr.

**Library**
- The `qmacp` crate is split into transport, JSON-RPC peer, typed ACP client and QueryMT-specific layers. `AcpClient::connect` and `AcpClient::connect_with_events` keep their signatures.
- New public API: agent addresses, a transport abstraction (WebSocket, stdio subprocess), `ClientOptions` (handshake overrides, meta, timeouts, responders, trace sink, diagnostics sink, extension events), `AcpClient::call_raw`, `AcpClient::notify_raw` and an inbound subscription.
- **BREAKING (library)**: `qmacp::error::CliError` becomes `#[non_exhaustive]` and gains structured variants. `CliError::from_request` classifies by error type.
- **BREAKING (library)**: `qmacp::url::normalize_acp_ws_url` keeps its signature but no longer rewrites a full URL.

## Non-goals

- **Server-published method schemas.** ACP standardizes `_` method names, `_meta`, and advertising extensions through `_meta` in capability objects, but it defines no discovery or schema mechanism. `_querymt/capabilities` is a QueryMT-specific construct. Publishing per-method param schemas from QueryMT would be another custom construct, and a typeshare change consumed by querymt-desktop. It should go through an ACP RFD or a separate change.
- The Streamable HTTP transport from the ACP transport RFD (HTTP/2 POST plus SSE), and TCP or Unix-socket addresses. The address syntax and the transport abstraction leave room for them.
- Stdio agents through qmcp. qmcp keeps accepting WebSocket addresses only.
- An embedded scripting language or WASM plugins in qmacp. Manifests stay declarative. Multi-step workflows remain native code or shell scripts around `call`, `listen` and `pipe --rpc`.
- An option for `call` to print notifications that arrive before its response. `pipe --rpc` and `--trace -` cover that.
- Any change to the QueryMT agent, its ACP methods or its wire shapes. Making `querymt/refreshModels` wait for completion is also out of scope: the server ignores `wait_for_completion` and returns immediately, so the 30 s timeout concern raised in review does not apply.
- Changing the output of existing typed commands. They keep `ok` and keep unwrapping QueryMT's tagged `{status, data}` results.
- Built-in client-side `fs/*` or `terminal/*` implementations. They are only reachable through explicit responders.
- Interactive answers to elicitation requests. `--permission ask` covers permission requests only.
- ACP authentication for the QueryMT server itself.

## Capabilities

### New Capabilities

- `qmacp-cli-contract`: the stable CLI contract for all commands. Covers output envelopes, verbatim output, structured error JSON with `kind`, exit-code classification, stream-command error output, broken-pipe handling, `exec` line parsing, `caps` extension reporting, permission policies, the config file, and how typed commands behave on agents without QueryMT extensions.
- `qmacp-raw-rpc`: sending arbitrary ACP requests and notifications, params input forms, `_meta` injection, request timeout, and handshake overrides (protocol version, capabilities, advertised extensions, client info, authentication, raw `initialize` output).
- `qmacp-inbound-messages`: observing and answering inbound traffic. Covers `listen`, frame tracing, opt-in extension events, scripted responders and replies to malformed requests.
- `qmacp-extension-manifests`: runtime extension manifests, `ext` commands, capability gating, manifest-carried advertisements and replies, extension discovery (`ext list` and `ext describe`) and the embedded QueryMT manifest.
- `qmacp-transports`: agent addresses, stdio subprocess agents and their lifecycle, WebSocket headers, trust roots and connect timeout, `pipe`, `proxy` and `serve`.

### Modified Capabilities

None. `qmacp-mesh-access` and `qmacp-account` already exist in `openspec/specs/`, and their requirements do not change. The `kind` and `rpcError` fields are additions to the error JSON those specs describe.

## Impact

- **Packages**
  - `qmacp`: all of the above. No cargo features exist or are added.
  - `qmcp`: updated for the `CliError` changes. It keeps the default `ClientOptions`, so its MCP tool output is unchanged. **BREAKING**: a full URL given to `--url` or `QMCP_ACP_URL` is no longer completed with port 3030 and `/acp/ws`. Its default, `ws://127.0.0.1:3030/acp/ws`, already spells both.
  - No other package depends on `qmacp` (`cargo tree -i qmacp`).
- **Public Rust API (`qmacp` crate)**: new `address`, `config`, `transport`, `rpc`, `options`, `rules` and `manifest` modules, `AcpClient::call_raw`, `AcpClient::notify_raw`, inbound subscription and `ClientOptions`. **BREAKING**: `CliError` is `#[non_exhaustive]` with new variants, and `normalize_acp_ws_url` changes behavior for full URLs.
- **CLI**
  - New commands: `call`, `notify`, `listen`, `pipe`, `proxy`, `serve`, `ext`.
  - New globals: `-a/--agent`, `--spawn`, `--config`, `--no-config`, `--connect-timeout`, `--request-timeout`, `-H/--header`, `--cacert`, `--agent-stderr`, `--meta`, `--trace`, `--extension-events`, `--protocol-version`, `--client-capabilities`, `--advertise`, `--client-name`, `--client-version`, `--authenticate`, `--reply`, `--reply-error`, `--reply-exec`, `--reply-timeout`, `--ext`, `--no-ext`, `--use-ext`.
  - New values and options on existing commands: `--permission ask`, `caps --raw`.
  - **BREAKING**: `exec` quoting escapes, exit on broken pipe, `caps` failure reporting, and full URLs used as given.
- **Config**
  - New qmacp config file, `config.toml` (versioned, `version = 1`).
  - New manifest TOML format (versioned, `version = 1`).
  - New `serve` script TOML format (versioned, `version = 1`).
  - New environment variables: `QMACP_AGENT`, `QMACP_CONFIG_DIR`, `QMACP_EXT_PATH`.
  - No QueryMT agent TOML changes.
- **ACP wire**
  - qmacp now answers malformed permission and elicitation requests with `-32602`.
  - qmacp sends `session/resume` and `session/load` only when the agent advertises them. QueryMT advertises both, so its traffic is unchanged.
  - Default protocol version, client capabilities and client info are unchanged. No agent-side wire changes.
- **Dependencies**: workspace `toml` and `dirs` added to `qmacp`. Stopping a spawned agent's process group needs either `libc` (Unix) and `windows-sys` (Windows), both already in `Cargo.lock`, or the ACP SDK's `process` feature; the evaluation in the refactor phase decides which. No provider, wasm32-wasip1, Python or mobile-ffi impact.
- **Docs**: `crates/qmacp/README.md`, `skills/qmacp/*` (`cli.md` fixes plus new address/config, raw, inbound, extensions and transports pages), `crates/qmcp/docs/how-to-connect.md` for the URL rule, and `CHANGELOG.md` Unreleased entries for the breaking CLI and library changes.
- **querymt-desktop**: no UI follow-up needed. No typeshare or server payload changes.
