# Design: Make qmacp a universal ACP tool

## Context

See proposal.md for motivation and the specs for the required behavior. This section covers only the current code the design builds on.

- **One type does everything.** `crates/qmacp/src/client.rs` `AcpClient` holds the WebSocket split (`connect_inner`), JSON-RPC id/pending bookkeeping (`request_raw`, `PendingRequests`), QueryMT event compaction (`handle_inbound`) and the CLI stdout sink (`EventSink::Cli`).
- **Inbound handling.** `handle_inbound` returns early through `?` when `inbound_request_reply` fails to parse a permission or elicitation request. The reader task then only prints `inbound error`, so the agent never gets a reply. Only `session/update`, `querymt/session/inputState` and `querymt/mesh/peerAccessChanged` reach the event sink.
- **Raw access is private.** `AcpClient::extension` is the only untyped request. It forces a `_` prefix and uses the fixed `REQUEST_TIMEOUT`. `CONNECT_TIMEOUT` is fixed too, and `AcpClient::initialize` hardcodes `ProtocolVersion::V1`.
- **Errors lose structure.** `crates/qmacp/src/error.rs` `CliError::from_request` turns the error into a string, then classifies it by substring. Only `RpcResponseError` is detected by type, and `CliError::Rpc(String)` drops its JSON. `crates/qmacp/src/output.rs` `write_error` prints `error` as a string, always on stdout (`main.rs` `main`).
- **Stream writes ignore failure.** `EventSink::emit` discards the result of `output::write_event`.
- **Batch parsing.** `crates/qmacp/src/commands.rs` `split_exec_args` has no escapes. `parse_exec_line` reuses the clap `Command` enum. `exec` parses and validates every line before it runs the first (`validate_batch_command`), and `Command::reads_stdin` decides which lines take a payload from stdin.
- **The address is rewritten.** `crates/qmacp/src/url.rs` `normalize_acp_ws_url` adds `DEFAULT_PORT` (3030) to any URL without a port and replaces an empty or `/` path with `DEFAULT_PATH` (`/acp/ws`), for full URLs and shorthands alike. `crates/qmcp/src/server.rs` `BridgeConfig::new` calls the same function.
- **Session flows assume QueryMT.** In `crates/qmacp/src/session.rs`:
  - `choose_delivery` and `wait_until_idle_by` call `_querymt/session/runtimeState` through `runtime_observation`. `commands.rs` `prompt` uses both, with `--until-idle` on by default.
  - `open_session` sends `session/resume` and then `session/load` without looking at the advertised capabilities.
  - `commands.rs` `prompt` already has an `observationState` of `prompt_returned` for a prompt that was not followed to idle.
- **The data unwrap is load-bearing.** `session.rs` `extension_payload` unwraps `data`. QueryMT's tagged submit results (`{status, data}`, from `crates/agent-runtime/src/agent/handle/ext_session_ops.rs` `handle_ext_session_submit_input`) depend on it, as do `submit_text` and the `tests/agent_workflows.rs` fixtures. Typed commands therefore keep it.
- **Startup.** `main.rs` `main` calls `Cli::parse()`, which handles `--help` and `--version` itself. `run` then always normalizes the URL and connects before it looks at the command.
- **Consumers.** `crates/qmcp` is the only workspace consumer (`server.rs` uses `AcpClient::connect_with_events`; `commands.rs` uses `initialize`, `extension`, `capture_assistant_text`, `finish_assistant_text`, `emit` and the `session::*` helpers). It logs every channel event into MCP tool output, so new event kinds must stay opt-in.
- **What ACP standardizes.** v1 extensibility covers `_`-prefixed methods, `_meta` on most types, and advertising extensions through reverse-DNS keys in `_meta` of capability objects at `initialize`. It defines no method or schema discovery. The only standard transport is stdio (newline-delimited JSON, no embedded newlines). WebSocket and Streamable HTTP are an RFD.
- **What QueryMT advertises.** `crates/agent-runtime/src/agent/handle/send_agent_lifecycle.rs` builds the initialize result with `load_session(true)` and the list, fork, resume and close session capabilities. Capability-aware session opening therefore sends QueryMT the same requests as today.
- **The ACP SDK.** The workspace requires `agent-client-protocol` 5.4 and `Cargo.lock` resolves 5.6.1. qmacp uses it for schema types and for `UntypedMessage` in `AcpClient::extension`. `crates/querymt-gpui/src/agent_lifetime.rs` shows the process-group and job-object handling this repository already uses for local agents.

## Goals / Non-Goals

**Goals**
- Split transport, JSON-RPC peer and QueryMT behavior so raw, typed and manifest commands share one request path and one inbound dispatcher.
- Every new CLI surface is data-driven at runtime: addresses, methods, params, responders, manifests and saved settings. Nothing new needs compiling to support a new agent or extension.
- No QueryMT name in a generic code path. QueryMT knowledge lives in the typed commands, the QueryMT inbound handler, the address shorthand defaults and the embedded manifest.
- Keep `AcpClient::connect` and `AcpClient::connect_with_events` source-compatible, and keep qmcp output unchanged.

**Non-Goals (design level)**
- No async plugin ABI, no dynamic library loading, no WASM or Lua in qmacp.
- No retry or reconnect logic in the peer. Callers decide, as today.
- No new crate. Everything stays in `qmacp` so the published binary and library stay one package.
- No JSON Schema for the qmacp config file or manifests.

## Decisions

### D1. Layered client inside `qmacp`, after an SDK evaluation

```mermaid
flowchart TB
  subgraph CLI["qmacp binary (main.rs, commands.rs, mesh.rs, new raw.rs / ext.rs / bridge.rs / ask.rs)"]
  end
  CLI --> Cfg["config + address (settings, named agents, AgentAddress)"]
  CLI --> Typed["client::AcpClient (typed ACP + QueryMT helpers)"]
  CLI --> Peer
  Typed --> Peer["rpc::Peer (ids, pending, timeouts, outbound meta merge, inbound dispatch, taps, trace)"]
  Peer --> Rules["rules (method patterns, match, outcomes, substitution)"]
  Peer --> T{{"transport::Transport"}}
  T --> WS["transport::websocket (tokio-tungstenite, headers, TLS roots)"]
  T --> SP["transport::stdio_child (subprocess, NDJSON framing, process group)"]
  T --> SI["transport::stdio::stdio_self (own stdin/stdout, for proxy/serve)"]
  T --> WL["transport::websocket::Listener (accept_async, for proxy/serve)"]
```

- **`transport` module.** A minimal object-safe pair (`FrameSink`, `FrameStream`) carrying text frames, so `Box<dyn …>` can be chosen at runtime. A received item is either a JSON frame (the value plus the text as received, which `pipe` and `proxy` forward when it is one line) or raw text that failed to parse, so the trace and `pipe` can report bad input. WebSocket maps text messages to frames, answers pings and ignores binary. Stdio framing splits on `\n` and skips blank lines. On send it writes one line per frame: a frame whose text holds a newline is re-serialized compactly, never rejected.
- **`rpc::Peer`.** Takes over the writer and reader tasks from `connect_inner` and the id/pending logic from `request_raw`. Additions:
  - `call(method, params, timeout) -> anyhow::Result<Value>` and `notify(method, params)` that wait for the flush ack, as `notify` does today. A failed call carries an `RpcResponseError` for a peer error and an `RpcError` for every other failure (D2), so callers classify it by downcast.
  - Replies are written through the peer's `Outgoing` handle (`Answer::into_reply`, `error_reply`); there is no separate `respond` method.
  - `flush()`, a write barrier that also waits for spawned responder answers (D5).
  - An inbound dispatcher (D5).
  - Lossless taps for `listen` and extension events (D6).
  - An optional trace sink (D7).
  - Outbound `_meta` merging (D4).
- **`client::AcpClient`.** Keeps its public methods and wraps a `Peer`. `request_with_json` calls `Peer::call`. `extension()` keeps its `_` prefixing for compatibility. New `call_raw` and `notify_raw` pass methods through unchanged.
- **QueryMT-specific compaction.** `events::compact_*`, assistant-text capture and cursor recording become a QueryMT inbound handler registered by `AcpClient`, not code inside the reader loop.

**SDK evaluation (task 3.1): not adopted.** A throwaway client on `agent-client-protocol` 5.6.1 (with the `process` feature) was built and run against a local `tokio-tungstenite` server and against `sh` child agents; it was deleted afterwards. One line per check:

1. *Runtime-table answers: pass.* `Client.v1().on_receive_dispatch` with `Dispatch<UntypedMessage, UntypedMessage>` saw an unknown-at-compile-time request (`_com.example/ping`) and answered it from a table; an unmatched request answered with `Error::method_not_found()` reached the server as `-32601`.
2. *Frame observation: fail.* Raw lines, malformed ones included, are only visible by wrapping `Lines` in a tee. The SDK also answers every malformed line on its own with `{"id":null,"error":{"code":-32700,...,"data":{"line":...}}}` written to the agent, and that cannot be switched off. qmacp's contract is to skip a non-JSON agent line with a diagnostic and send nothing (`Non-JSON stdout line is skipped`).
3. *Pass-through for `pipe`: fail.* The `Builder` assigns UUID-string request ids. `Channel` frames are parsed into `RawJsonRpcMessage`: an unknown field (`"extra":1`) was dropped on both the inbound result and an outbound frame. `pipe` and `proxy` must forward the peer's frame without that loss, and today's client sends integer ids.
4. *tokio and the `process` feature: cost is small, behavior does not fit.* It added one crate to `Cargo.lock` (`shell-words`); `async-io`, `async-process`, `rustix` and `windows-sys` were already locked, and the SDK ran fine under tokio. `AcpAgent` did kill the whole process group (a TERM-ignoring child and its background `sleep` were gone after the run). It does not fit D13: the shutdown bounds are crate-private (1 s after stdin EOF, then 2 s after SIGTERM; 3.0 s measured, D13 wants 5 s and 2 s); stderr is only reachable through a debug callback (no `--agent-stderr` pass-through); an exit is an error string (`Process exited with exit status: 3: boom`), not `status`/`signal`/`stderrTail` for `agentExit`; the pending request failed with `Incoming transport closed`; there is no signal re-raise and no Windows job object.
5. *WebSocket: pass, by adapter.* The core crate has no WebSocket transport. A `Lines` adapter over the existing `tokio-tungstenite` split sink and stream (about 30 lines) carried a full exchange. Headers and TLS stay qmacp's own code either way.
6. *qmcp compatibility: pass.* `cargo check -p qmcp` was green with the feature on. The SDK builder is a callback API (`connect_with` runs a main closure), so an `AcpClient` that is a long-lived value with `&self` methods would need an extra task and channel layer on top of it, to gain little.

Outcome: the SDK is not adopted for `rpc::Peer`, `transport::stdio_child`, `pipe` or `proxy`. They are written by hand as drawn. The SDK stays what it is today: schema types and `UntypedMessage`. Module boundaries, the public API and every spec requirement are the same.

### D2. Error model

- `rpc::RpcError` is an enum:
  - `Response { code, message, data }`
  - `Transport(String)`
  - `AgentExited { status, signal, stderr_tail }`
  - `Timeout { method, after }`
  - `Decode { method, source }`
- `RpcResponseError` stays as a public type and is what the client returns for a peer error, so `downcast_ref` call sites in `mesh.rs` and `session.rs` keep working. It holds the peer's JSON-RPC error object verbatim (unknown fields survive into `rpcError`); `to_rpc_error()` gives the structured `Response`. `rpc::peer_error` reads the error object from either representation and is what `from_request` and `caps` use.
- `CliError` becomes `#[non_exhaustive]` and gains `RpcResponse { message, error: Value }`, `Unsupported { message, error: Option<Value> }`, `AgentExited { message, exit: Value }`, `Decode(String)` and `OutputClosed`.
- `CliError::from_request` downcasts in this order: `RpcResponseError` with code `-32601` → `Unsupported`; any other `RpcResponseError` → `RpcResponse`; `Timeout` → `Timeout`; `AgentExited` → `AgentExited`; `Transport` → `Connection`; `Decode` → `Decode`. The substring fallback is kept only for errors from outside `rpc`, such as the TLS setup and connect paths, which already go through `connection_with_cause`.
- `CliError::kind()` returns the `kind` string of the CLI contract. `exit_code()` derives from it.
- `output::write_error` adds `kind` always, `rpcError` when it finds a peer error (including one inside `Recovery`), and `agentExit` for `AgentExited`. It takes the target stream (`output::Stream`) as an argument. `main` picks it with `output::error_stream(stream_command, &error)`: stderr for `listen`, `pipe`, `proxy` and `serve` (which pass `stream_command = true`), and for `OutputClosed` in any command; every other case stays on stdout.
- `connection_with_cause` loses its `qmtcode --acp-ws` hint for addresses that are not the shorthand default.
- This is the library break called out in the proposal. qmcp's `output.rs` only constructs variants, so it needs a recompile, not a rewrite.

### D3. Addresses, settings and startup order

- **`address` module.** `AgentAddress` is `WebSocket { url: String, shorthand: bool }`, `Stdio { program, args }` or `Named(String)`. The URL is kept as validated text, not a `url::Url`, because `Url` re-serializes (it adds `/` to an empty path and drops an explicit default port), which would break "used exactly as given"; `shorthand` records the `HOST[:PORT][/PATH]` form. `AgentAddress::parse` accepts the four forms of `qmacp-transports` and returns `Named` for `@NAME`, which the caller resolves against the config. `address::resolve` applies the flag, `QMACP_AGENT`, `default_agent`, default order and reports `is_default`, which gates the `qmtcode --acp-ws` hint. `label()` gives the text for logs and errors: `url::safe_endpoint_label` for WebSocket, and `stdio:PROGRAM` without arguments for stdio.
- **URL rule.** `url::normalize_acp_ws_url` keeps its signature. A value that starts with `ws://` or `wss://` is validated (scheme, host, the `--allow-insecure` rule) and returned unchanged. Only the shorthand branch adds `DEFAULT_PORT` and `DEFAULT_PATH`. qmcp inherits the rule through `BridgeConfig::new`; its default value already spells port and path.
- **`config` module.** `serde` structs with `deny_unknown_fields`, parsed with the workspace `toml` crate. The directory is `QMACP_CONFIG_DIR` when set, else `dirs::config_dir()` joined with `qmacp`. `dirs::config_dir()` ignores `XDG_CONFIG_HOME` on macOS and Windows, which is why tests and scripts use `QMACP_CONFIG_DIR`.
- **Settings.** Each source is a `config::SettingsLayer` (`None` or empty means not set). The resolved settings of one invocation are `flags.over(&entry.over(&defaults))`, in the order of the CLI contract (flag, environment, agent entry, `[defaults]`, built-in); `main.rs` turns the merged layer into `ClientOptions` plus the address. Header merging is case-insensitive on the name. For a stdio agent, `headers` and `cacert` from `[defaults]` are ignored (a shared table may hold WebSocket settings), while an `[agent.NAME]` entry whose address is `stdio:` and that sets `headers` or `cacert` is a config error naming the key, like `-H` or `--cacert` with a stdio address.
- **Startup order in `main.rs` `run`:**

```mermaid
flowchart TB
  A["Cli::parse() (static; handles --help and --version; ext keeps its trailing args unparsed)"] --> B{--no-config?}
  B -- no --> C[load config file]
  B -- yes --> D
  C --> D[resolve settings and address]
  D --> E["load manifests (D11)"]
  E --> F{command is ext?}
  F -- yes --> G[build the runtime ext command from manifests and parse the trailing args]
  F -- no --> H
  G --> H{needs an agent?}
  H -- "no: ext describe, ext list --offline, serve" --> I[run without connecting]
  H -- yes --> J["open terminal for --permission ask (D5), then connect"]
```

The branch that runs without connecting is new code: `run` always connects today.

*Alternative considered:* keep `--url` and `--spawn` as two unrelated flags and give `proxy` its own `--stdio`/`--listen` pair. Rejected: three spellings for "where is the peer" do not extend to another transport, and a config entry needs one string field for the address.

### D4. Outbound meta, timeouts and handshake

- `ClientOptions` is a plain struct with a builder:

  | Field | Purpose |
  |---|---|
  | `meta: Option<Map>` | merged into outbound `_meta` |
  | `request_timeout`, `connect_timeout` | per-request wait and WebSocket connect bound |
  | `protocol_version: u16` | requested protocol version |
  | `client_capabilities: Option<Value>` | replaces the advertised capabilities |
  | `advertise: Map` | entries for `clientCapabilities._meta` |
  | `client_info` | name and version |
  | `authenticate: Option<String>` | method ID for `authenticate` |
  | `responders` | D5 |
  | `trace` | D7 |
  | `diagnostics: Stderr \| Channel \| Discard` | where diagnostics go |
  | `extension_events: bool` | D6 |
  | `permission`, `events` | the built-in permission policy and the compact-event sink (`Quiet`, `Stdout`, `Channel`) that `connect` and `connect_with_events` used to take as arguments |
  | `headers`, `extra_roots` | D15, used by `AcpClient::connect_ws` |

  `AcpClient::connect_with(transport, options)` runs over a connected transport; `connect_ws(url, endpoint, options)` opens the WebSocket first. Fields whose behavior belongs to later tasks are carried and inert until those tasks apply them.

- **Meta merge.** Done in `Peer` on every outbound request and notification, including `initialize`. Replies, and frames passed on by `pipe` or `proxy`, are not touched. It is a deep merge where existing (qmacp-generated) leaves win. Non-object params produce `CliError::Usage`, raised before the frame is queued.
- **Initialize.** `AcpClient::initialize` builds the request from the defaults in `client_capabilities()`, then applies the overrides. Capabilities are serialized to `Value`, patched, and sent through `call_raw`. The raw result is cached next to the typed `InitializeResponse`, for `caps --raw`, manifest gates and `ext list`. The typed parse tolerates a protocol version other than the requested one.
- **Authenticate.** Sent right after a successful `initialize`, after checking `InitializeResponse::auth_methods`.
- **Timeouts.** `request_timeout` replaces the `REQUEST_TIMEOUT` constant everywhere it is used. `AcpClient::prompt` keeps its own deadline (`DEFAULT_PROMPT_TIMEOUT`, or `prompt --timeout`).
- **Compatibility constructors.** `connect` and `connect_with_events` build `ClientOptions::default()` with today's sink settings.

### D5. Inbound dispatch, one rule engine, responders

```mermaid
flowchart LR
  F[inbound frame] --> R{has method?}
  R -- no --> P[resolve pending id]
  R -- yes --> Q{has id?}
  Q -- no --> N[notification handlers: QueryMT compaction]
  Q -- yes --> X{responder matches?}
  X -- yes --> XR[spawn: result / error / exec / ask]
  X -- no --> BI{built-in?}
  BI -- permission/elicitation --> PP[parse; on failure reply -32602]
  BI -- none --> MNF[reply -32601 and write a diagnostic]
  N --> B[taps: listen]
  XR --> B
  PP --> B
  MNF --> B
```

Every frame, with or without a method, goes to the trace sink first (D7). The taps are fed after the handler has run, so a reply the handler queues is ahead of any `flush` a subscriber asks for once it has seen the frame (`listen --count`).

`rpc::Peer` takes one `InboundHandler` (the built-in slot; `AcpClient` registers the QueryMT handler there) and `PeerConfig::responders` (the responder slot, consulted first). Selection among responders follows the table rules below once tasks 6.4 and 7.x build the table.

- **`rules` module.** One implementation of method patterns (exact, or a prefix ending in `*`), `match` tables (`Value::pointer` equality), outcomes and the exact-placeholder substitution (`"{params:/ptr}"`, `"{id}"`). Responders, manifest `[[reply]]` tables and `serve` rules all use it. They differ only in which outcomes they allow and how a winner is picked.
- **Responder table.** Built from the command line first, then from active manifests (D11). Selection: a command-line responder beats a manifest one; within a source an exact name beats a prefix and a longer prefix beats a shorter one. Duplicate patterns within a source fail at parse time.
- **Spawned answers.** Every responder answer (scripted, exec, `ask`) runs on its own task in a `JoinSet` owned by the dispatcher, so the reader loop is never blocked. `Peer::flush` first waits for answers still running, so `listen --count` and the other commands do not exit before a reply is written. Replies from responders can therefore be written after the reply to a later request; JSON-RPC does not order replies. `Responder::answer` returns `Answered { answer, event }`; the client emits the event on its sink.
- **`--reply-exec`.** Runs through `tokio::process::Command` with arguments split by the shared quoting function (D8), with `kill_on_drop` and the `--reply-timeout` deadline. A semaphore of 8 bounds how many programs run at once. Program stderr goes to the diagnostics sink. Because `main` ends with `std::process::exit` (D9), which runs no destructor, `main` calls `responder::stop_running` after dropping the client, so a program the command did not wait for is killed before qmacp exits. On Unix the SIGINT/SIGTERM/SIGHUP handler is installed for every address (not only stdio agents) and also calls `stop_running` before it re-raises the signal, because a signal sent to qmacp's pid alone does not reach the reply programs.
- **`--permission ask`.** The binary's `--permission` flag gets its own four-value enum. The first three map to `qmacp::policy::PermissionPolicy`, which is unchanged, so the library and qmcp see no difference. `ask` registers an in-process responder for `session/request_permission` (`ask.rs`):
  - It opens the terminal device (`/dev/tty` on Unix, `CONIN$` and `CONOUT$` on Windows) once before connecting, so a missing terminal is a usage error with nothing sent.
  - A mutex serializes prompts, so two requests never interleave on screen.
  - It builds the same `permission` event that `policy::permission_response` builds today.
  - An explicit `--reply*` for `session/request_permission` still wins, by the table order above.
- **Malformed built-ins.** The parse failure that today escapes through `?` in `handle_inbound` becomes an explicit `-32602` reply.
- **`pipe` without `--auto-reply`.** The responder table is empty and the built-ins are disabled, so inbound requests are only printed.

### D6. Taps: `listen` and extension events

- `Peer::subscribe()` returns an unbounded `mpsc` receiver of `Arc<Value>`, fed from the reader for every inbound frame that has a method. The reader never waits on a subscriber, and no frame is dropped. Memory grows only while a consumer is slower than the agent (see Risks).
- `listen` subscribes before sending `initialize`, the same ordering trick `mesh watch` uses, so early frames are not lost. It then applies `--method` and `--match` through the `rules` module and prints matches.
- `--attach` reuses `session::open_session` (D10).
- With `extension_events`, the QueryMT handler also emits `{"type":"extension"}` events through the existing `EventSink`. qmcp leaves this off.
- `mesh watch` keeps its existing code path. Moving it onto the tap is optional cleanup, not required.

*Alternative considered:* a bounded `broadcast` channel with a lag diagnostic. Rejected: a tool for observing a protocol must not lose protocol messages silently, and a diagnostic on stderr is easy to miss in a script.

### D7. Trace and diagnostics

- **Trace.** A `TraceSink` writes `{"conn","dir","ts","frame"}` lines to an append-mode file or to stderr, behind a `std::sync::Mutex<BufWriter>` and flushed per line. `TraceSink::conn(conn, n)` gives an `rpc::Trace` with its `conn` label (and `n` under a WebSocket listener). `Peer` records through that hook (`ClientOptions::trace`); `pipe`, `proxy` and `serve`, which have no `Peer`, wrap their transports with `trace::traced`. Both see frames only, so headers are never visible to the sink. Text that failed to parse is written with `raw`. Timestamps come from `std::time::SystemTime`, formatted as RFC 3339 by a small helper; no `chrono` or `time` dependency is added.
- **Diagnostics.** The reader's `eprintln!` calls (`inbound error`, `WebSocket read failed`) go to `ClientOptions::diagnostics`. `Stderr` keeps today's behavior for the CLI and qmcp. `--quiet` maps to `Discard` for qmacp's own diagnostics only (`inbound error`, the skipped non-JSON line, the unhandled-request note, `--reply-exec` failures); a spawned agent's stderr is controlled separately (D13). `ClientOptions::diagnostics` is the one switch; there is no separate quiet flag.

### D8. Shared argument splitting

- `split_exec_args` becomes `argv::split(line) -> Result<Vec<String>, SplitError>`:
  - single quotes are literal;
  - inside double quotes, `\"` and `\\` are escapes;
  - backslashes are literal everywhere else;
  - an unterminated quote is an error.
- It is used by `exec`, `stdio:` addresses, `--spawn` and `--reply-exec`.
- `exec`'s preflight already parses every line before running any, so an unterminated quote naturally rejects the whole batch.
- `validate_batch_command` gains `listen`, `pipe`, `proxy` and `serve` next to its existing `mesh watch` rejection. `Command::reads_stdin` gains `call`, `notify` and manifest `json` arguments given as `-`.

### D9. Output, closed stdout and stdin

- **Verbatim.** Frames and results pass through `serde_json::Value`. The workspace enables `preserve_order`, so key order survives; number spelling and string escapes are not preserved, which is what the CLI contract promises. `proxy` and `pipe` forward the original text when it is already one line and re-serialize only when it is not.
- **Broken pipe.** `output::write_json` and `write_event` return a typed `OutputError::Closed` when the underlying error is `io::ErrorKind::BrokenPipe`. `EventSink::Cli` stops swallowing errors. It records `Closed` in an `AtomicBool` on the client, and the long-running loops check it on each iteration: `wait_until_idle_by`, `follow`, `prompt`, `exec`, `listen`, `pipe` and `proxy`. Commands map it to `CliError::OutputClosed` (exit 4). The client is dropped normally, which aborts its tasks; no `session/cancel` is sent. Rust ignores SIGPIPE by default, so the error arrives as `EPIPE`.
- **Stdin for stream commands.** `pipe`, `proxy --listen -` and `serve --listen -` read stdin on a dedicated OS thread that feeds a channel. They do not use `tokio::io::stdin`: tokio reads stdin with a blocking call that cannot be cancelled, and runtime shutdown waits for it, so a proxy whose agent has gone would hang until its client writes or closes.
- **Exit.** `main` runs cleanup first (agent shutdown from D13, trace flush, stdout flush) and then calls `std::process::exit` with the exit code, so no runtime or thread teardown can delay the exit. `exec` and `prompt` keep their synchronous `io::stdin()` reads, which finish before any work starts.

### D10. Agents without QueryMT extensions

- `session::runtime_observation` returns a typed "unsupported" result when `_querymt/session/runtimeState` is answered with `-32601`. The client caches that per connection, so an `exec` batch probes once.
- `session::choose_delivery`: `Delivery::Auto` plus "unsupported" resolves to `Delivery::Prompt`.
- `session::observe_prompt_completion`: "unsupported" returns `Ok(None)`. `commands.rs` `prompt` then prints the existing `prompt_returned` state. No new output field is needed.
- `session::open_session` reads the cached initialize result. It skips `session/resume` unless `agentCapabilities.sessionCapabilities.resume` is present, and `session/load` unless `agentCapabilities.loadSession` is true. With neither it returns `CliError::Unsupported` before sending anything.
- `follow`, `watch`, `runtime`, `steer`, `queue` and the other QueryMT-only commands need no special code beyond D2: their `-32601` becomes `Unsupported`. `follow` adds the pointer to `listen --attach` to its message.
- QueryMT advertises load and resume (see Context), so none of this changes traffic to a QueryMT server.

*Alternative considered:* probe `_querymt/capabilities` once after `initialize` and switch the whole client into a "generic" mode. Rejected: it costs every command an extra request, and an agent may implement some `_querymt/*` methods and not others.

### D11. Manifests

- **Format.** TOML, parsed with the workspace `toml` crate into `serde` structs with `deny_unknown_fields`. The `version` field gates future formats.
- **Loading.** Happens after the static clap parse and the config load (D3), so `--ext`, `--no-ext` and the config's `ext` paths are ordinary parsed values. No pre-scan of `std::env::args_os` is needed. The embedded `querymt` manifest is shipped with `include_str!("../ext/querymt.toml")`. A map keyed by namespace keeps the last loaded manifest and records replaced and skipped sources for diagnostics and `ext list`.
- **CLI wiring.** `ext` is a static clap subcommand that captures its remaining arguments unparsed (trailing var-arg, hyphen values allowed, its own help flag disabled). After loading, a runtime `clap::Command` tree is built (`list`, `describe`, then `namespace` → word-split `name` → args from `[[command.arg]]`) and parses those arguments, including `--help` at every level and `--force` before the namespace. The loaded registry is installed once, process-wide (`manifest::install`, read through `manifest::registry()`), so the `ext` parser, `parse_exec_line` and `Command::reads_stdin` see the same manifests without threading them through every command. `commands::preflight` reads and parses the lines of an `exec` batch (including one from stdin) before connecting, because the namespaces of its `ext` lines decide `[advertise]` and `[[reply]]` before `initialize`; a batch that does not parse exits 1 before any connection.
- **Arguments.** Flag names replace `_` with `-`. A non-positional boolean uses clap's optional value with `require_equals`, which gives `--name` and `--name=false`. `json` values go through the same reader as `call` PARAMS (inline, `@PATH`, `-`).
- **Execution.**
  - Template substitution walks the `toml::Value` → `serde_json::Value` tree and replaces exact `"{name}"` strings, dropping object entries and array elements whose argument is absent.
  - `requires` uses `Value::pointer` on the cached raw initialize result. The method form reuses `call_raw` and caches by method for the connection, so several gated commands inside one `exec` cost one discovery request. A failed gate is `CliError::Unsupported`.
  - `unwrap` uses `Value::pointer`.
- **Active namespaces.** The set is: the namespace of an `ext NAMESPACE …` command, every `--use-ext`, and, for `exec`, the namespaces of all `ext` lines found in preflight. It is known before connecting. The `[advertise]` tables of active manifests are merged into `ClientOptions::advertise` and their `[[reply]]` tables are appended to the responder table (D5), both below command-line values.
- **Embedded manifest content.** It mirrors `crates/agent-runtime/src/agent/handle/ext.rs` `handle_ext_method`, minus the methods that already have typed commands. Methods are listed by their QueryMT advertised names, and the wire name is `_`-prefixed explicitly in the manifest, so the CLI never rewrites anything. Param shapes come from each handler's request struct: ids are positional, optional fields are `--flags`, booleans are switches, and the template uses the wire names the struct declares (camelCase where it is `rename_all = "camelCase"`). Commands for methods whose params are complex objects (nested objects, or fields that must be able to be `null`: `agents/add`, `session/setDelegateModel`, `schedules/create`) take a single required `type = "json"` argument used as the whole params. `worktree/handoff` is flat and takes typed arguments. It declares `[discovery]` for `_querymt/capabilities`.
- **Typed commands are not rewritten onto the manifest engine.** `pin` and `get-lifecycle` have capability checks on `features` plus `methods`, and recovery semantics, beyond one gated RPC. Rewriting them would change their output for no user benefit.

### D12. Extension discovery (`ext list`)

- **`advertised`.** A recursive walk of the raw initialize result that collects every key under any `_meta` object, at any depth. These are the ACP-standard extension advertisements. Each entry records the RFC 6901 pointer (with `~1` escaping) and the value.
- **`discovered`.** For each loaded manifest with `[discovery]`, one `call_raw` of its method. The entry is keyed by namespace. No method name is built into the code; QueryMT's comes from the embedded manifest. Coverage compares names after stripping one leading `_`.
- **Offline paths.** `ext describe` and `ext list --offline` read only manifests and take the no-connection branch of D3.

### D13. Stdio agents

- **Spawning.** A `std::process::Command` with piped stdin, stdout and stderr is put into its own process group (`CommandExt::process_group(0)` on Unix) and converted into a `tokio::process::Command`. On Windows the child joins a kill-on-close job object. Both follow `crates/querymt-gpui/src/agent_lifetime.rs` (`prepare`, `adopt` and its `job` module). Task 3.1 did not adopt the SDK (see D1), so the Unix half is written here with `libc`.
- **stderr.** A task copies the child's stderr to qmacp's stderr unless `--agent-stderr null`, and always keeps the last 4096 bytes in a ring buffer for `agentExit.stderrTail`.
- **stdout.** A line that is not JSON goes to diagnostics and to the trace as `raw`.
- **Early exit.** When stdout reaches EOF, the transport waits briefly for the exit status. Status 0 is a clean end. Anything else fails pending requests with `RpcError::AgentExited`.
- **Shutdown.**

```mermaid
flowchart LR
  A[command finished] --> B[close child stdin]
  B --> C{exited within 5 s?}
  C -- yes --> Z[done]
  C -- no --> D[SIGTERM to the process group]
  D --> E{exited within 2 s?}
  E -- yes --> Z
  E -- no --> K[SIGKILL to the process group] --> Z
  S[SIGINT / SIGTERM / SIGHUP to qmacp] --> D
```

  On Windows the job object is closed in place of both signals.
- **Signals.** The child is in its own process group, so the terminal's Ctrl-C no longer reaches it. qmacp therefore installs handlers (`tokio::signal`) for every address (they also stop running `--reply-exec` programs, D5, and every agent `pipe` and `proxy` started). After the shutdown above it restores the default disposition and raises the same signal, so its parent sees the usual wait status.

### D14. `pipe`, `proxy` and `serve`

- **`pipe`.** Two loops over a raw transport, without `Peer` semantics for ids.
  - It records the ids of requests it sends (frames that have both `method` and `id`), clears them on matching responses, and lingers after stdin EOF until none remain.
  - `--rpc` adds a line parser in front of the send loop: `METHOD [PARAMS]` becomes a request with the next id from a counter, and a line starting with `{` bypasses it.
  - `--init` runs the handshake through the same counter and prints the responses, then starts the stdin loop.
  - With `--auto-reply` inbound requests also go through the D5 dispatcher.
- **`proxy`.** Two transports per client plus frame forwarding in both directions; no `Peer`, no id tracking. Either side ending cancels the pair. For `--listen ws://…`, `tokio_tungstenite::accept_async` (already a dependency) handles each accepted TCP stream and each client gets a fresh agent connection, so a `stdio:` address starts one agent per client. The loopback check is `listen::Listen::parse`, on the parsed socket address.
- **`serve`.** The script is TOML with `deny_unknown_fields`, evaluated by the `rules` module (D5). Side effects run in the order of the transports spec. Requests the script sends use ids `serve-N` and a small pending map with a 10 s wait. It runs over `transport::stdio::stdio_self` or `transport::websocket::Listener`.
- **`serve` as fixture.** Group 4 builds `serve` before the stdio transport tests, which spawn `qmacp serve` as the agent. A script whose rules answer `_querymt/*` with `-32601` is the "agent without QueryMT extensions" for the D10 scenarios.
- **Listening.** `--listen` on `proxy` and `serve` shares one parser (`-` or `ws://HOST:PORT[/PATH]`) and one `listening …` log line with the bound port.

### D15. Headers and TLS

- `-H` values are inserted into the `IntoClientRequest` request's `headers_mut()`. Invalid names or values are `Usage` errors raised before connecting. Header values are never formatted; the address label from D3 stays the only endpoint text in errors.
- `--cacert` parses PEM with `rustls::pki_types::CertificateDer::pem_file_iter` (rustls re-exports pki-types), so no new dependency is needed.
- `native_tls_connector` becomes a root-store builder that takes the native certificates and the extra roots. Today it fails when `rustls_native_certs::load_native_certs()` returns nothing. With `--cacert` given, an empty native store is no longer an error; without it, the current error stays. Only the connection-local ring provider is used, as today.
- `connect_timeout` wraps the whole `connect_async` call.

### D16. Crates, features, dependencies, builds

- **`qmacp`.** New library modules `address`, `config`, `transport`, `rpc`, `options`, `rules`, `argv`, `manifest`, `listen` (the `--listen` parser), `serve` (script model and evaluation), `responder` and `trace`, plus binary modules `raw`, `ext`, `bridge` (pipe, proxy, serve) and `ask`.
- **Dependencies.**
  - Workspace `toml` and `dirs`, with default features.
  - For D13 (task 3.1 chose this over the SDK `process` feature): crate-local `libc = "0.2"` under `cfg(unix)` and `windows-sys = "0.61"` (features `Win32_Foundation`, `Win32_Security`, `Win32_System_JobObjects`, `Win32_System_Threading`) under `cfg(windows)`, the same versions `querymt-gpui` declares. Both are already in `Cargo.lock`.
  - The SDK `process` feature is not enabled (rejected in D1).
  - `tokio` already has `process` and `signal` through `full`. No new cfg features.
- **`qmcp`.** Recompile, plus one test for the URL rule. It is checked in tasks.
- **Unaffected builds.** wasm32-wasip1 providers, Python and mobile-ffi do not depend on `qmacp`. No session DB or persistence changes.

## Risks / Trade-offs

- [The SDK evaluation changes how `Peer` is built] → Done in task 3.1: not adopted, `Peer` is hand-written.
- [Full URLs are no longer completed with port and path] → Called out as BREAKING for qmacp and qmcp. Every URL in the repository's docs already spells both. An error from connecting to a bare `ws://host` names the address that was used, so the cause is visible.
- [Lossless taps can grow without bound when stdout is slower than the agent] → Accepted: losing protocol messages silently is worse for this tool. `listen` filters before printing, and a closed stdout stops the command (D9).
- [`--reply-exec` and manifest `reply.exec` run local programs on agent request] → Opt-in per method, no shell, at most 8 at once, bounded by `--reply-timeout`, and the request is sent as stdin data rather than argv. Manifest replies run only for active namespaces. Document that the agent controls the params.
- [A manifest can change the handshake and answer requests] → Only while its namespace is active, never for an installed manifest by default, and never from the working directory. `ext describe` shows what a command does before it is run.
- [Header values and tokens in `config.toml`] → Documented as a secrets file that should be readable by its owner only. Values are never logged, traced or echoed in errors.
- [`--permission allow-once` stays the default and now applies to local agents started with `stdio:`] → `ask`, `reject-once` and `cancel` are one flag or one config key away, and the docs for stdio agents say so. Changing the default would break unattended use.
- [`proxy --listen` exposes an unauthenticated agent] → Loopback by default; `--listen-public` is required otherwise. The README warns the same way as `--allow-insecure`.
- [Broken-pipe exit 4 is a behavior change for scripts that relied on full completion] → Called out as BREAKING in the CHANGELOG. Remote work is never cancelled.
- [Splitting `client.rs` risks regressions in the subtle prompt, follow and recovery flows] → The refactor lands before the new features. The existing suite must pass unchanged before any further group starts; the baseline count is recorded in task 1.2, not assumed.
- [Process-group and signal handling differ per platform] → Unix behavior is tested. The Windows job-object path is modelled on code that already ships in `querymt-gpui`, and is recorded as unverified unless run on Windows.
- [The embedded manifest drifts from the server's handlers] → A unit test parses the embedded manifest. A runtime-side test is not added, since qmacp must not depend on agent-runtime. Instead, `ext list` reports uncovered discovered methods, which makes drift visible.

## Migration Plan

- The CLI is additive, apart from the BREAKING behaviors listed in the proposal, which are documented in the CHANGELOG and the skill docs.
- Users who pass a full URL without a port or path must add them, or switch to the `HOST[:PORT]` shorthand. This applies to `qmacp --url`, `qmcp --url` and `QMCP_ACP_URL`.
- Library users who match `CliError` exhaustively must add a wildcard arm.
- Rollback is a normal version revert. There is no persisted state. The config file and manifests are user files that older versions ignore.
