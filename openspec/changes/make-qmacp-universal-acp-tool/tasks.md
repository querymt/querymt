# Tasks

Conventions for every group:

- Tests live in `crates/qmacp` unless a task says otherwise.
  - CLI and wire behavior: integration tests in `tests/` that drive the `qmacp` binary against the in-memory `MockServer` (`tests/agent_workflows.rs`), or against `qmacp serve` once group 4 has built it.
  - Pure parsing: unit tests.
- A task lists the scenarios it covers as `<capability> / <Scenario name>`. Each scenario's test is named after the scenario in snake_case, for example `qmacp-cli-contract / Caps against a non-QueryMT agent` is `caps_against_a_non_querymt_agent`. A test name is spelled out only when it needs a note.
- `qmacp` has no cargo features. Per group, the check order is: `cargo check -p qmacp`, the focused nextest filter, `cargo fmt -p qmacp -- --check`, then `cargo clippy -p qmacp --all-targets -- -D warnings`. Run the full `cargo nextest run -p qmacp` suite at the end of each group.
- Tests set `QMACP_CONFIG_DIR` to a temp dir and clear `QMACP_AGENT` and `QMACP_EXT_PATH`, so the user's real settings are never read.

## 1. Setup

- [ ] 1.1 Add workspace `toml` and `dirs` to `crates/qmacp/Cargo.toml` (design D16). Confirm `rustls::pki_types::CertificateDer::pem_file_iter` is available with the current rustls features, without a new dependency (D15). Verify with `cargo check -p qmacp` and `cargo tree -p qmacp -e normal --depth 1`.
- [ ] 1.2 Record the baseline before any change: run `cargo nextest run -p qmacp` and `cargo nextest run -p qmcp` and write the pass counts here. A static count of `#[test]` and `#[tokio::test]` attributes gives 117 in `crates/qmacp` today, 65 of them in `tests/agent_workflows.rs`; the recorded nextest numbers are the baseline for later gates.

## 2. Fixes to existing behavior

- [ ] 2.1 Add typed request errors and stop classifying by message text (D2).
  - Add `rpc::RpcError` (`Response` / `Transport` / `AgentExited` / `Timeout` / `Decode`) and emit it from `client.rs` `request_raw` and `request_with_json`.
  - Keep `RpcResponseError` as the downcast type.
  - Make `CliError` `#[non_exhaustive]`; add `RpcResponse`, `Unsupported`, `AgentExited`, `Decode` and `OutputClosed`, plus `CliError::kind()`.
  - Classify in `CliError::from_request` by type, with `-32601` mapping to `Unsupported`.

  Covers:
  - `qmacp-cli-contract / An RPC error mentioning a timeout exits as an RPC error`
  - `qmacp-cli-contract / Undecodable response exits as an RPC error`
  - `qmacp-cli-contract / Request deadline exits as timeout` (tokio paused time on the library client)

  Verify: `cargo nextest run -p qmacp -E 'test(/exits_as_an_rpc_error|request_deadline_exits_as_timeout/)'`.

- [ ] 2.2 Print `kind`, `rpcError` and `agentExit` in `output::write_error`, including when the error is wrapped in `Recovery`, and let the caller choose stdout or stderr (D2). Add a unit test `stream_commands_report_errors_on_stderr` for the stream choice; the stream-command scenarios land with their commands in 6.1 and 8.1. Covers:
  - `qmacp-cli-contract / Server error data is preserved in error output`
  - `qmacp-cli-contract / Transport failures carry no rpcError`
  - `qmacp-cli-contract / Peer error carries kind rpc`
  - `qmacp-cli-contract / Profiles on an agent without the extension`

  Confirm that the existing mesh recovery tests still pass. Verify: `cargo nextest run -p qmacp -E 'test(/error_data_is_preserved|carry_no_rpc_?error|carries_kind_rpc|profiles_on_an_agent|errors_on_stderr|mesh_/)'`.

- [ ] 2.3 Answer every inbound request (D5).
  - A permission or elicitation request whose params do not parse gets a `-32602` reply.
  - A failing reply no longer aborts handling of later frames.

  Covers `qmacp-inbound-messages / Malformed permission request gets invalid params`. Verify: `cargo nextest run -p qmacp -E 'test(/malformed_permission_request_gets_invalid_params/)'`.

- [ ] 2.4 Stop on a closed stdout (D9).
  - `output::OutputError::Closed` on `BrokenPipe`.
  - `EventSink::Cli` records it, and the `follow`, `watch`, `prompt` and `exec` loops check it and exit 4, with the error on stderr.

  Covers `qmacp-cli-contract / Follow stops after the reader closes stdout`. The test asserts exit 4, `kind: "output_closed"` on stderr, and that the mock server recorded no `session/cancel`. Verify: `cargo nextest run -p qmacp -E 'test(/follow_stops_after_the_reader_closes_stdout/)'`.

- [ ] 2.5 Make `caps` tell `-32601`, other RPC errors (`querymtError`) and transport failure (exit 2) apart. Covers:
  - `qmacp-cli-contract / Caps against a non-QueryMT agent`
  - `qmacp-cli-contract / Caps reports a failing QueryMT capability request`
  - `qmacp-cli-contract / Caps fails when the connection drops during discovery`

  Verify: `cargo nextest run -p qmacp -E 'test(/caps_against|caps_reports|caps_fails/)'`.

- [ ] 2.6 Replace `split_exec_args` with the shared `argv::split` (D8): double-quote escapes, literal backslashes elsewhere, and an error for an unterminated quote, so the whole batch is rejected in preflight. Covers:
  - `qmacp-cli-contract / Exec keeps unquoted Windows paths`
  - `qmacp-cli-contract / Unterminated quote rejects the whole batch` (asserts that the mock server saw no request after `initialize`)
  - An `argv` unit test for `\"` and `\\` inside double quotes.

  `Exec passes JSON containing quotes` is covered in 5.1, once `call` exists. Verify: `cargo nextest run -p qmacp -E 'test(/exec_keeps_unquoted|unterminated_quote|argv::/)'`.

- [ ] 2.7 Lock in the permission fallback and fix the docs. Covers `qmacp-cli-contract / Allow-once cancels when only allow-always is offered` (a policy unit test that also asserts the event). Correct `skills/qmacp/cli.md` "Permissions": no fallback to another option kind. Verify: `cargo nextest run -p qmacp -E 'test(/allow_once_cancels_when_only_allow_always_is_offered/)'`.

- [ ] 2.8 Pin the typed output contract. Covers `qmacp-cli-contract / Typed profiles output keeps the ok field`. Verify: `cargo nextest run -p qmacp -E 'test(/typed_profiles_output_keeps_the_ok_field/)'`.

- [ ] 2.9 Docs and changelog for this group.
  - README "Output": document `kind`, `rpcError`, the broken-pipe exit 4, `caps.querymtError`, and `exec` quoting. Update `skills/qmacp/cli.md` "Batch commands" for quoting.
  - Add a CHANGELOG Unreleased entry marking BREAKING: broken-pipe exit, `caps` failure reporting, `exec` escapes, and `CliError` `#[non_exhaustive]`.

  Verify with the test `cli_docs_exec_examples_parse`, which runs `parse_exec_line` on each documented exec line, and with `cargo test -p qmacp --doc`.

- [ ] 2.10 Group gate: run the full `cargo nextest run -p qmacp` suite, `cargo check -p qmcp`, `cargo nextest run -p qmcp`, then fmt and clippy for both packages. Record the commands and counts here, next to the 1.2 baseline.

## 3. Client refactor (no behavior change)

- [ ] 3.1 Evaluate the ACP SDK connection layer (D1). Build a throwaway client on `agent-client-protocol` 5.6.1 and run the six checks listed in D1 (runtime-table answers, frame observation including malformed input, pass-through for `pipe`, tokio and `process` feature cost, WebSocket, qmcp compatibility). Deliverable: the outcome and its reasons written into design.md D1 and here, and D13/D16 updated to name the chosen process-handling dependency. Do not keep the throwaway code. Verify: design.md D1 states "adopted" or "not adopted" with one line per check, and `cargo check -p qmacp` passes with any dependency change.
- [ ] 3.2 Add `transport` with the WebSocket implementation (D1; D15 headers and TLS hooks left unused). Move the socket split, ping and pong handling, and `native_tls_connector` out of `AcpClient::connect_inner`. Verify that the existing WebSocket and TLS tests pass: `cargo nextest run -p qmacp -E 'test(/secure_websocket|secure_connection_works_with_both_providers/)'`.
- [ ] 3.3 Add `rpc::Peer`, built as 3.1 decided, and move into it:
  - id allocation, pending responses, timeouts and notification flush acks;
  - the inbound dispatcher with responder and built-in slots (D5);
  - the lossless `subscribe()` tap (D6);
  - the trace and diagnostics hooks (D7).

  Make `AcpClient` a wrapper that registers the QueryMT compaction handler. Verify with the full `cargo nextest run -p qmacp` suite: every test from the 2.10 record passes unchanged.
- [ ] 3.4 Add `ClientOptions` and `AcpClient::connect_with(transport, options)`. Re-express `connect` and `connect_with_events` on top of them (D4). Keep the diagnostics default as stderr. Add a unit test `default_client_options_match_the_legacy_constructors` (30 s request timeout, 10 s connect timeout, protocol version 1, no meta, no responders, stderr diagnostics, extension events off). Verify with `cargo nextest run -p qmacp -E 'test(/default_client_options_match|mesh_/)'` (the `mesh watch` tests go through `connect_with_events`), `cargo check -p qmcp` and `cargo nextest run -p qmcp`, with qmcp source unchanged.
- [ ] 3.5 Group gate: full `qmacp` and `qmcp` suites plus fmt and clippy for both. Record the results here.

## 4. Addresses, settings, stdio agents and the mock agent

- [ ] 4.1 Agent addresses and the URL rule (D3).
  - Add `address::AgentAddress` with parsing and `label()`, the `-a/--agent` and `--spawn` flags next to `--url`, and the flag/`QMACP_AGENT`/default resolution.
  - Change `url::normalize_acp_ws_url`: a full `ws://` or `wss://` URL is returned unchanged after validation; only the shorthand gets port 3030 and `/acp/ws`.
  - Drop the `qmtcode --acp-ws` hint from `CliError::connection_with_cause` unless the address is the default shorthand.

  Covers:
  - `qmacp-transports / Spawn and url together are rejected`
  - `qmacp-transports / Unknown scheme is rejected`
  - `qmacp-transports / Full URL keeps its root path`
  - `qmacp-transports / Full URL without a port uses the scheme default` (a `url` unit test)
  - `qmacp-transports / Shorthand keeps the QueryMT defaults`
  - `qmacp-transports / Default address is the local QueryMT server` (a unit test on the resolver)
  - `qmacp-transports / qmcp uses a full URL as given` (`qmcp_uses_a_full_url_as_given` in `crates/qmcp`, on `BridgeConfig::new`)

  Update the existing `url.rs` tests that expect a full URL to be completed. Verify: `cargo nextest run -p qmacp -E 'test(/spawn_and_url|unknown_scheme|full_url_|shorthand_keeps|default_address/)'` and `cargo nextest run -p qmcp -E 'test(/qmcp_uses_a_full_url_as_given/)'`.

- [ ] 4.2 `serve --script` on `--listen -` and `--listen ws://…` (D14), with the shared `rules` module (D5), `transport::stdio_self`, `transport::websocket_listener`, the dedicated stdin thread and the explicit process exit (D9).
  - Script model with `deny_unknown_fields` and `version = 1`; parse tests for each key: default, accepted value, rejected value.
  - Rule matching, the five outcomes, the four side effects in order, and `"{params:/ptr}"` / `"{id}"` substitution.

  Covers:
  - `qmacp-transports / Serve answers a scripted method`
  - `qmacp-transports / Serve answers initialize by default`
  - `qmacp-transports / Invalid script is rejected before listening`
  - `qmacp-transports / First matching rule wins`
  - `qmacp-transports / Prefix rule matches a method family`
  - `qmacp-transports / Unscripted method gets method not found`
  - `qmacp-transports / No-reply rule leaves the request unanswered`
  - `qmacp-transports / Close rule drops the connection`
  - `qmacp-transports / Exit rule ends serve with a status`
  - `qmacp-transports / Serve sends rule notifications before the result`
  - `qmacp-transports / Delay rule answers late`
  - `qmacp-transports / Raw rule writes a non-JSON line`
  - `qmacp-transports / Serve sends an agent-to-client request and waits`
  - `qmacp-transports / Params placeholder is substituted`
  - `qmacp-transports / Listener reports the chosen port`

  Verify: `cargo nextest run -p qmacp -E 'test(/serve_|invalid_script|first_matching_rule|prefix_rule|unscripted_method|_rule_|params_placeholder|listener_reports/)'`.

- [ ] 4.3 Stdio child transport for `stdio:` addresses (D13): `argv::split`, NDJSON framing, stderr forwarding with `--agent-stderr`, the stderr tail, non-JSON line diagnostics, and early-exit handling with `agentExit`. Tests spawn `qmacp serve` (4.2) as the agent. Covers:
  - `qmacp-transports / Agent flag with a stdio address`
  - `qmacp-transports / Caps over a spawned stdio agent`
  - `qmacp-transports / Environment address is used when no flag is given`
  - `qmacp-transports / Flag overrides the environment address`
  - `qmacp-transports / Spawn arguments stay out of logs`
  - `qmacp-transports / Non-JSON stdout line is skipped`
  - `qmacp-transports / Child exits before answering`
  - `qmacp-transports / Quiet keeps agent stderr`

  Verify: `cargo nextest run -p qmacp -E 'test(/stdio_address|spawned_stdio|environment_address|spawn_arguments|non_json_stdout|child_exits|quiet_keeps/)'`.

- [ ] 4.4 Spawned agent shutdown and signals (D13): own process group or job object, stdin close, 5 s wait, terminate, 2 s, force-kill, and the same on SIGINT/SIGTERM/SIGHUP followed by re-raising the signal. Add the dependency 3.1 chose (`libc` and `windows-sys`, or the SDK `process` feature). Covers, all `#[cfg(unix)]`:
  - `qmacp-transports / Child is terminated after the command` (a shell child that traps TERM; the pid is checked with `kill -0`)
  - `qmacp-transports / Grandchild is terminated with the agent` (a shell wrapper that starts a background `sleep`)
  - `qmacp-transports / Interrupt stops the agent`

  The Windows job-object path is not run by these tests; record here that it is unverified unless the suite is run on Windows. Verify: `cargo nextest run -p qmacp -E 'test(/child_is_terminated|grandchild_is_terminated|interrupt_stops/)'`.

- [ ] 4.5 WebSocket options (D15): `--connect-timeout`, `-H/--header` (validated, values never formatted), and `--cacert` PEM roots through the root-store builder, which accepts an empty native store when extra roots are given. `-H`, `--cacert` and `--allow-insecure` are rejected for a stdio address. Covers:
  - `qmacp-transports / Connect timeout is honoured`
  - `qmacp-transports / Custom header is sent in the handshake` (reads the header with `accept_hdr_async` in the mock)
  - `qmacp-transports / Header values are redacted from failures`
  - `qmacp-transports / Malformed header is rejected`
  - `qmacp-transports / Cacert works without system roots` (a unit test that gives the builder an empty native list)
  - `qmacp-transports / Header with a stdio address is rejected`

  Verify: `cargo nextest run -p qmacp -E 'test(/connect_timeout|header|cacert/)'`.

- [ ] 4.6 Config file (D3): the `config` module with `deny_unknown_fields`, `--config`, `--no-config`, `QMACP_CONFIG_DIR`, named agents, `@NAME`, `default_agent`, and `Settings` resolution into `ClientOptions`. Parse tests for every key: default, accepted value, rejected value. Settings whose behavior arrives in later groups (`meta`, `advertise`, client info, `authenticate`, `request_timeout_secs`, `ext`) are parsed and carried here and get their end-to-end scenarios in 5.3, 5.4 and 7.1. Covers:
  - `qmacp-cli-contract / Unknown config key is rejected`
  - `qmacp-cli-contract / No-config ignores a broken file`
  - `qmacp-cli-contract / Missing explicit config path`
  - `qmacp-cli-contract / Unsupported config version is rejected`
  - `qmacp-cli-contract / Default agent names a missing entry`
  - `qmacp-cli-contract / Named agent supplies the address`
  - `qmacp-cli-contract / Agent entry without an address is rejected`
  - `qmacp-cli-contract / Config timeout out of range is rejected`
  - `qmacp-cli-contract / Header from the command line replaces the saved one`
  - `qmacp-transports / Unknown agent name is rejected`
  - a test `help_works_with_an_invalid_config_file`

  Verify: `cargo nextest run -p qmacp -E 'test(/config|default_agent|named_agent|agent_entry_without|replaces_the_saved_one|unknown_agent_name/)'`.

- [ ] 4.7 Agents without QueryMT extensions (D10): the "unsupported" runtime observation and its per-connection cache, `choose_delivery` and `observe_prompt_completion` fallbacks, capability-aware `open_session`, and the `follow` hint. The agent in these tests is `qmacp serve` with a script that answers `_querymt/*` with `-32601`. Covers:
  - `qmacp-cli-contract / New prompt on an agent without runtime state`
  - `qmacp-cli-contract / Prompt to an existing session falls back to plain delivery`
  - `qmacp-cli-contract / Explicit steer on an agent without it is unsupported`
  - `qmacp-cli-contract / Agent that can neither load nor resume`
  - `qmacp-cli-contract / Follow on an agent without runtime state`

  Confirm that the existing prompt, follow and recovery tests against the QueryMT mock still pass unchanged. Verify: `cargo nextest run -p qmacp -E 'test(/without_runtime_state|falls_back_to_plain|explicit_steer|neither_load_nor_resume|prompt|follow/)'`.

- [ ] 4.8 Docs for this group.
  - README: a "Connecting" section (address forms, `QMACP_AGENT`, the config file with every key, its type, default, limits and invalid-value behavior, stdio agents and how they are stopped, the `--permission` note for local agents) and a "Mock agent" section with the `serve` script reference.
  - New `skills/qmacp/connecting.md`, linked from `skills/qmacp/SKILL.md`; update `skills/qmacp/testing.md` to mention `serve` for client tests.
  - `crates/qmcp/docs/how-to-connect.md`: the URL rule.
  - CHANGELOG Unreleased, BREAKING: full URLs are used as given, for qmacp and qmcp.

  Verify with the tests `connecting_docs_examples_parse` (clap `try_parse_from` on each documented command line), `docs_example_config_loads` and `docs_example_serve_script_loads`.

- [ ] 4.9 Group gate: full `qmacp` and `qmcp` suites plus fmt and clippy for both. Record the results here.

## 5. Raw RPC

- [ ] 5.1 `call` and `notify` commands using `AcpClient::call_raw` and `notify_raw`, with verbatim method names and verbatim result printing. Accepted in `exec`; `Command::reads_stdin` learns `call … -` and `notify … -`. Covers:
  - `qmacp-raw-rpc / Custom extension method is sent unchanged`
  - `qmacp-raw-rpc / Method without underscore is not rewritten`
  - `qmacp-raw-rpc / Result fields named ok and data are untouched`
  - `qmacp-raw-rpc / Non-object results are printed as-is`
  - `qmacp-raw-rpc / Notification has no id and gets a write receipt`
  - `qmacp-cli-contract / Key order of a result is preserved`
  - `qmacp-cli-contract / Method not found carries kind unsupported`
  - `qmacp-cli-contract / Exec passes JSON containing quotes`
  - `qmacp-cli-contract / Exec from stdin rejects a call reading stdin`
  - `qmacp-transports / Clean close during a call is still a failure`

  Verify: `cargo nextest run -p qmacp -E 'test(/custom_extension_method|without_underscore|untouched|printed_as_is|write_receipt|key_order|kind_unsupported|exec_passes_json|call_reading_stdin|clean_close_during/)'`.

- [ ] 5.2 Params input: inline JSON, `@file`, `-`, and `--param k=v` / `k:=json` with bracket nesting. Mixing forms, duplicate keys, a key used as both value and parent, and invalid JSON are rejected before connecting. Covers:
  - `qmacp-raw-rpc / Param flags build a typed object`
  - `qmacp-raw-rpc / Dotted param key stays one key`
  - `qmacp-raw-rpc / Params from a file`
  - `qmacp-raw-rpc / Invalid params JSON is rejected before connecting` (asserts the mock server accepted no connection)
  - `qmacp-cli-contract / Usage error carries kind usage`

  Verify: `cargo nextest run -p qmacp -E 'test(/param_flags|dotted_param|params_from_a_file|invalid_params_json|kind_usage/)'`.

- [ ] 5.3 Global `--meta JSON|@PATH` deep-merged in `Peer` for every request and notification including `initialize`, with qmacp leaves winning, plus the global `--request-timeout` replacing the fixed constant (D4). Covers:
  - `qmacp-raw-rpc / Meta is added to a raw call`
  - `qmacp-raw-rpc / Meta reaches initialize`
  - `qmacp-raw-rpc / Meta from a file`
  - `qmacp-raw-rpc / Meta merges with qmacp-generated session filters`
  - `qmacp-raw-rpc / Meta with array params is a usage error`
  - `qmacp-raw-rpc / Call honours a custom timeout`
  - `qmacp-raw-rpc / Request timeout of zero is rejected`
  - `qmacp-cli-contract / Saved request timeout is applied`
  - `qmacp-cli-contract / Flag overrides the agent entry`

  Verify: `cargo nextest run -p qmacp -E 'test(/meta_|custom_timeout|timeout_of_zero|saved_request_timeout|flag_overrides_the_agent_entry/)'`.

- [ ] 5.4 Handshake overrides: `--protocol-version`, `--client-capabilities`, `--advertise`, `--client-name`, `--client-version`, `--authenticate` (checked against `authMethods`), the cached raw initialize result, and `caps --raw`. Covers:
  - `qmacp-raw-rpc / Advertised extension appears in initialize`
  - `qmacp-raw-rpc / Default handshake is unchanged` (compares against the existing `initialize_advertises_subagents_and_cursors` expectations)
  - `qmacp-raw-rpc / Client capabilities are replaced wholesale`
  - `qmacp-raw-rpc / Requested protocol version is sent`
  - `qmacp-raw-rpc / Caps raw prints the initialize result`
  - `qmacp-raw-rpc / Authenticate precedes the command`
  - `qmacp-raw-rpc / Unknown auth method is rejected locally`
  - `qmacp-cli-contract / Config advertise entry reaches initialize`
  - `qmacp-cli-contract / Agent entry overrides defaults`

  Verify: `cargo nextest run -p qmacp -E 'test(/advertised_extension_appears|default_handshake|replaced_wholesale|protocol_version|caps_raw|authenticate_precedes|unknown_auth_method|config_advertise|agent_entry_overrides/)'`.

- [ ] 5.5 Docs: README "Raw RPC" section and a new `skills/qmacp/raw.md` (call, notify, params, meta, timeouts, handshake, `caps --raw`), linked from `skills/qmacp/SKILL.md`. Verify that each documented example parses, with the doc-example test `raw_docs_examples_parse`.
- [ ] 5.6 Group gate: full `qmacp` suite plus fmt and clippy. Record the results here.

## 6. Inbound observation and responders

- [ ] 6.1 `listen` command over `Peer::subscribe` (subscribed before `initialize`), with `--method`, `--match`, `--count`, `--timeout`, clean-close handling, errors on stderr, and `--attach` through `session::open_session`. Add `listen` to the `exec` rejections. Covers:
  - `qmacp-inbound-messages / Listen filters by method prefix`
  - `qmacp-inbound-messages / Listen filters by JSON pointer`
  - `qmacp-inbound-messages / Listen prints an inbound request and still answers it`
  - `qmacp-inbound-messages / Burst of notifications is printed completely`
  - `qmacp-inbound-messages / Count reached exits successfully`
  - `qmacp-inbound-messages / Timeout before count exits as timeout`
  - `qmacp-inbound-messages / Timeout without count exits successfully`
  - `qmacp-inbound-messages / Agent close ends listen successfully`
  - `qmacp-inbound-messages / Agent close before count is a failure`
  - `qmacp-inbound-messages / Attached listen sees session updates`
  - `qmacp-cli-contract / Listen failure leaves stdout clean`
  - `qmacp-cli-contract / Load-only agent is not sent a resume`
  - `qmacp-transports / Dropped WebSocket without close is a failure`

  Verify: `cargo nextest run -p qmacp -E 'test(/listen_|burst_of_notifications|count_reached|timeout_before_count|timeout_without_count|agent_close_|load_only_agent|dropped_websocket/)'`.

- [ ] 6.2 Global `--trace PATH|-` with the D7 record format (`conn`, `dir`, `ts`, `frame` or `raw`, and `n` under a listener), never written to stdout. Covers:
  - `qmacp-inbound-messages / Trace records both directions`
  - `qmacp-inbound-messages / Trace does not change stdout`
  - `qmacp-inbound-messages / Trace keeps a non-JSON line`
  - `qmacp-inbound-messages / Serve trace marks the client side`

  Verify: `cargo nextest run -p qmacp -E 'test(/trace_/)'`.

- [ ] 6.3 `--extension-events` and the library `ClientOptions::extension_events` (default off). Covers:
  - `qmacp-inbound-messages / Unknown extension notification reaches the follow stream`
  - `qmacp-inbound-messages / Extension events are off by default`

  Confirm that qmcp output is unchanged with `cargo nextest run -p qmcp`. Verify: `cargo nextest run -p qmacp -E 'test(/extension_notification|extension_events_are_off/)'`.

- [ ] 6.4 Responders `--reply` and `--reply-error` on the `rules` module (D5): exact and prefix patterns with the precedence order, request-field substitution, overriding the built-ins, duplicate patterns rejected, and the stderr diagnostic for a refused request. Covers:
  - `qmacp-inbound-messages / Custom client method is answered from a file`
  - `qmacp-inbound-messages / Responder overrides permission policy`
  - `qmacp-inbound-messages / Prefix responder answers a method family`
  - `qmacp-inbound-messages / Exact responder wins over a prefix`
  - `qmacp-inbound-messages / Reply echoes a request field`
  - `qmacp-inbound-messages / Unhandled client request still gets method not found`
  - `qmacp-inbound-messages / Unhandled request is reported on stderr`

  Verify: `cargo nextest run -p qmacp -E 'test(/answered_from_a_file|responder_|reply_echoes|still_gets_method_not_found|reported_on_stderr/)'`.

- [ ] 6.5 `--reply-exec` and `--reply-timeout` (no shell, at most 8 runs at once). Covers, all `#[cfg(unix)]`:
  - `qmacp-inbound-messages / Program output becomes the result` (with `cat` as the program, so the result is the forwarded `{"method","params"}` document; the test asserts that exact value)
  - `qmacp-inbound-messages / Failing program yields internal error` (using `false`)
  - `qmacp-inbound-messages / Slow program is cut off by the reply timeout`
  - `qmacp-inbound-messages / Two requests run their programs at the same time`

  These tests are Unix-only and stay unverified on Windows; record that here. Verify: `cargo nextest run -p qmacp -E 'test(/program_output|failing_program|slow_program|two_requests_run/)'`.

- [ ] 6.6 `--permission ask` (D5): the binary-local flag enum, the `ask.rs` responder over a reader and writer, the terminal opened before connecting, and the `permission` config value. The library `PermissionPolicy` and qmcp are unchanged. Covers:
  - `qmacp-cli-contract / Ask selects the chosen option` (drives the responder with an in-memory reader and writer and asserts the reply and the event)
  - `qmacp-cli-contract / Ask treats an empty answer as cancel` (same harness)
  - `qmacp-cli-contract / Ask without a terminal is a usage error` (`#[cfg(unix)]`; runs the binary in a new session with `setsid` and asserts that the mock server accepted no connection)

  The prompt on a real terminal is checked by hand in 9.1. Verify: `cargo nextest run -p qmacp -E 'test(/ask_/)'` and `cargo check -p qmcp`.

- [ ] 6.7 Docs: README "Observe and respond" and a new `skills/qmacp/inbound.md` (listen, trace, extension events, responders, `--permission ask`, plus the `--reply-exec` security note). Verify with the doc-example parse test `inbound_docs_examples_parse`.
- [ ] 6.8 Group gate: full `qmacp` and `qmcp` suites plus fmt and clippy. Record the results here.

## 7. Extension manifests

- [ ] 7.1 Manifest model, loader and offline inspection (D11, D12):
  - `deny_unknown_fields` structs and `version = 1`, with namespace, command identity, response, arg, template, `[advertise]`, `[[reply]]` and `[discovery]` validation; parse tests for each key: default, accepted value, rejected value;
  - load order and replacement by later sources, `--ext` strict and other sources skipped with a diagnostic, `--no-ext`, never the working directory;
  - `ext` as a static subcommand with unparsed trailing arguments and the runtime command tree, with no pre-scan of the process arguments;
  - `ext list --offline` and `ext describe` on the no-connection branch of `main.rs` `run`.

  Covers:
  - `qmacp-extension-manifests / Working directory manifests are ignored`
  - `qmacp-extension-manifests / Explicit manifest is loaded`
  - `qmacp-extension-manifests / No-ext skips installed manifests`
  - `qmacp-extension-manifests / User querymt manifest overrides embedded commands`
  - `qmacp-extension-manifests / Explicit manifest shadows an installed one`
  - `qmacp-extension-manifests / Missing explicit manifest path`
  - `qmacp-extension-manifests / Broken installed manifest does not break other commands`
  - `qmacp-extension-manifests / Skipped manifest is listed`
  - `qmacp-extension-manifests / Unsupported manifest version is rejected`
  - `qmacp-extension-manifests / Unknown manifest key is rejected`
  - `qmacp-extension-manifests / Reserved namespace is rejected`
  - `qmacp-extension-manifests / Namespace starting with a hyphen is rejected`
  - `qmacp-extension-manifests / Duplicate command name in a namespace is rejected`
  - `qmacp-extension-manifests / Unwrap on a notification command is rejected`
  - `qmacp-extension-manifests / Timeout out of range is rejected`
  - `qmacp-extension-manifests / Required positional after an optional one is rejected`
  - `qmacp-extension-manifests / Reply with two outcomes is rejected`
  - `qmacp-extension-manifests / Describe works offline`
  - `qmacp-extension-manifests / Offline list does not connect`
  - `qmacp-cli-contract / Config manifest path is relative to the file`

  Verify: `cargo nextest run -p qmacp -E 'test(/manifest|namespace|no_ext_skips|unwrap_on_a_notification|timeout_out_of_range|required_positional|two_outcomes|describe_works_offline|offline_list/)'`.

- [ ] 7.2 Running `ext` commands: typed args with the fixed spelling, the exact-placeholder template, `requires` gates (cached per connection) with `ext --force`, `unwrap`, verbatim printing, and `ext` lines in `exec`. `Command::reads_stdin` learns a `json` argument given as `-`. Covers:
  - `qmacp-extension-manifests / Typed argument is validated at invocation`
  - `qmacp-extension-manifests / Missing required argument`
  - `qmacp-extension-manifests / Underscore argument is spelled with a hyphen`
  - `qmacp-extension-manifests / Boolean argument is a switch`
  - `qmacp-extension-manifests / Json argument reads a file`
  - `qmacp-extension-manifests / Template substitutes typed values`
  - `qmacp-extension-manifests / Partial placeholders are not interpolated`
  - `qmacp-extension-manifests / Whole params come from one json argument`
  - `qmacp-extension-manifests / Absent optional argument is omitted`
  - `qmacp-extension-manifests / Absent argument is dropped from an array`
  - `qmacp-extension-manifests / Explicit null is sent`
  - `qmacp-extension-manifests / Unadvertised extension is not called`
  - `qmacp-extension-manifests / Initialize-advertised extension passes the gate`
  - `qmacp-extension-manifests / Force skips the gate`
  - `qmacp-extension-manifests / Unwrap selects part of the result`
  - `qmacp-extension-manifests / Missing unwrap target is an RPC error`
  - `qmacp-extension-manifests / Ext command inside exec`

  Verify: `cargo nextest run -p qmacp -E 'test(/argument|template_|placeholders|whole_params|explicit_null|_extension_|force_skips|unwrap_selects|missing_unwrap|ext_command_inside_exec/)'`.

- [ ] 7.3 Manifest `[advertise]` and `[[reply]]` with the active-namespace rule and `--use-ext` (D11): active set from the command, the flag and the `exec` preflight; command-line values win. Covers:
  - `qmacp-extension-manifests / Manifest advertisement is sent for its own command`
  - `qmacp-extension-manifests / Installed manifest does not change other commands`
  - `qmacp-extension-manifests / Use-ext applies a manifest to prompt`
  - `qmacp-extension-manifests / Manifest reply answers an agent request`
  - `qmacp-extension-manifests / Command-line responder wins over the manifest`
  - a test `use_ext_with_an_unknown_namespace_is_rejected`
  - a test `exec_batch_activates_the_namespaces_of_its_ext_lines`

  Verify: `cargo nextest run -p qmacp -E 'test(/manifest_advertisement|installed_manifest_does_not|use_ext|manifest_reply|wins_over_the_manifest|exec_batch_activates/)'`.

- [ ] 7.4 Embedded `crates/qmacp/ext/querymt.toml`.
  - Cover the untyped methods from `crates/agent-runtime/src/agent/handle/ext.rs` `handle_ext_method`.
  - Gate each command on `_querymt/capabilities` `/methods`, and declare `[discovery]` for it.
  - Give complex payloads a single `json` arg used as the whole params.
  - Leave typed commands untouched.

  Covers:
  - `qmacp-extension-manifests / Embedded worktree list command`
  - `qmacp-extension-manifests / Typed pin command output is unchanged`
  - a unit test `embedded_querymt_manifest_parses`

  Verify: `cargo nextest run -p qmacp -E 'test(/embedded_|typed_pin_command_output_is_unchanged/)'`.

- [ ] 7.5 `ext list` online (D12): manifest commands, the recursive `_meta` advertisement walk, per-namespace `[discovery]` with coverage, and `skipped`. Covers:
  - `qmacp-extension-manifests / ACP-standard advertised extension is listed`
  - `qmacp-extension-manifests / Third-party discovery is listed under its namespace`
  - `qmacp-extension-manifests / Discovery is not called by other commands`
  - `qmacp-extension-manifests / Agent without the discovery method is listed as null`
  - `qmacp-extension-manifests / Failing discovery is reported per namespace`
  - `qmacp-extension-manifests / Coverage is reported per method`

  Verify: `cargo nextest run -p qmacp -E 'test(/advertised_extension_is_listed|discovery|coverage_is_reported/)'`.

- [ ] 7.6 Docs: README "Extensions" section, and a new `skills/qmacp/extensions.md` with the manifest reference (every key with its type, default, limits and invalid-value behavior), the load order and replacement rule, an example manifest for a non-QueryMT `_com.example/*` extension that uses `[advertise]`, `[[reply]]` and `[discovery]`, and the ACP `_meta` advertisement explanation. Verify that the example manifest in the doc is loaded by the test `extensions_doc_example_manifest_loads`.
- [ ] 7.7 Group gate: full `qmacp` suite plus fmt and clippy. Record the results here.

## 8. Pipe and proxy

- [ ] 8.1 `pipe` (D14): verbatim forwarding on the dedicated stdin thread, invalid-line and non-JSON diagnostics, outstanding-id tracking with `--linger`, clean-close handling, errors on stderr, and `--auto-reply`. Add `pipe`, `proxy` and `serve` to the `exec` rejections. Covers:
  - `qmacp-transports / Pipe forwards frames both ways`
  - `qmacp-transports / Pipe does not answer inbound requests by default`
  - `qmacp-transports / Invalid stdin line is skipped`
  - `qmacp-transports / Pretty-printed frame is printed on one line`
  - `qmacp-transports / Pipe waits for the last response`
  - `qmacp-transports / Linger expiry with an unanswered request`
  - `qmacp-transports / Agent close with nothing outstanding is success`
  - `qmacp-transports / Agent close with a pending request fails`
  - `qmacp-cli-contract / Pipe failure leaves stdout clean`
  - `qmacp-cli-contract / Exec rejects a pipe line`

  Verify: `cargo nextest run -p qmacp -E 'test(/pipe_|invalid_stdin_line|pretty_printed_frame|linger_expiry|agent_close_with/)'`.

- [ ] 8.2 `pipe --rpc` and `pipe --init` (D14): the line parser, the shared id counter, raw lines passed through, and the printed handshake. Covers:
  - `qmacp-transports / Line mode assigns ids`
  - `qmacp-transports / Line mode passes raw frames through`
  - `qmacp-transports / Line mode rejects bad params`
  - `qmacp-transports / Init then a line-mode session`

  Verify: `cargo nextest run -p qmacp -E 'test(/line_mode/)'`.

- [ ] 8.3 `proxy` on `--listen -` and `--listen ws://…` with the `--listen-public` rule (D14). Each client gets its own agent connection; either side ending ends the pair; the stdio form exits 2 within a second of the agent leaving. Covers:
  - `qmacp-transports / Stdio-to-WebSocket proxy relays a call`
  - `qmacp-transports / Public listener requires an explicit flag`
  - `qmacp-transports / WebSocket clients get separate agents`
  - `qmacp-transports / Proxy closes downstream when upstream closes` (the test keeps the proxy's stdin open)
  - `qmacp-transports / Proxy exits when the client side ends`
  - `qmacp-transports / Listener survives one client leaving`

  Verify: `cargo nextest run -p qmacp -E 'test(/proxy_|public_listener|separate_agents|listener_survives/)'`.

- [ ] 8.4 Docs and naming.
  - README "Pipe and proxy" section and a new `skills/qmacp/transports.md` (`pipe`, `--rpc`, `--init`, `proxy`, how `pipe` and `proxy` differ, the `--listen-public` warning).
  - Update the crate `description` in `Cargo.toml`, the `lib.rs` docs and the CLI `about` in `main.rs` `Cli` from "QueryMT ACP WebSocket server" to "any ACP agent".

  Verify with the doc-example parse test `transports_docs_examples_parse`, `cargo test -p qmacp --doc`, and `qmacp --help` showing the new text.
- [ ] 8.5 Group gate: full `qmacp` suite plus fmt and clippy. Record the results here.

## 9. Integration and downstream

- [ ] 9.1 Live checks, verified by hand because they need a provider or a terminal. Use an isolated config and DB, not a user-run service, and record the commands and observed outputs here.
  - QueryMT over stdio: build `qmtcode` and run `qmacp --spawn 'qmtcode --acp' caps`, `ext list` and `ext querymt worktree list`.
  - QueryMT over WebSocket: `qmacp --agent <isolated qmtcode --acp-ws address> --extension-events follow` on a disposable session.
  - An ACP agent that is not QueryMT and is installed locally: `caps --raw`, `prompt --new`, `listen --attach` and a `pipe --init --rpc` session. Record which agent and version. If none is available, say so here and run the same commands against `qmacp serve` with a script that has no `_querymt/*` rules; that leaves the real-agent check not done.
  - `--permission ask` on a real terminal: one allowed and one cancelled request.
  - After each stdio run, confirm with `ps` that no agent process is left.
- [ ] 9.2 Downstream checks: `cargo tree -i qmacp --workspace --depth 1` (expect only `qmcp`), then `cargo check -p qmcp`, `cargo nextest run -p qmcp`, `cargo fmt -p qmcp -- --check` and `cargo clippy -p qmcp --all-targets -- -D warnings`. Record the results here.
- [ ] 9.3 CHANGELOG Unreleased "Added" entry for the universal-tool features (addresses and config, stdio agents, raw RPC, listen and trace, responders, `--permission ask`, manifests, `pipe`, `proxy`, `serve`), next to the BREAKING entries from 2.9 and 4.8. Then run `openspec validate make-qmacp-universal-acp-tool --strict`. Verify that the command passes and record it here.

## Workflow follow-up

- Archive the change after review. Before archiving, check that every scenario test above is present and passing, and that the CHANGELOG covers the BREAKING items.
