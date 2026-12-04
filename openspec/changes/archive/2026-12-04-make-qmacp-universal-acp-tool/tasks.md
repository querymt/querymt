# Tasks

Conventions for every group:

- Tests live in `crates/qmacp` unless a task says otherwise.
  - CLI and wire behavior: integration tests in `tests/` that drive the `qmacp` binary against the in-memory `MockServer` (`tests/agent_workflows.rs`), or against `qmacp serve` once group 4 has built it.
  - Pure parsing: unit tests.
- A task lists the scenarios it covers as `<capability> / <Scenario name>`. Each scenario's test is named after the scenario in snake_case, for example `qmacp-cli-contract / Caps against a non-QueryMT agent` is `caps_against_a_non_querymt_agent`. A test name is spelled out only when it needs a note.
- `qmacp` has no cargo features. Per group, the check order is: `cargo check -p qmacp`, the focused nextest filter, `cargo fmt -p qmacp -- --check`, then `cargo clippy -p qmacp --all-targets -- -D warnings`. Run the full `cargo nextest run -p qmacp` suite at the end of each group.
- Tests set `QMACP_CONFIG_DIR` to a temp dir and clear `QMACP_AGENT` and `QMACP_EXT_PATH`, so the user's real settings are never read.

## 1. Setup

- [x] 1.1 Add workspace `toml` and `dirs` to `crates/qmacp/Cargo.toml` (design D16). Confirm `rustls::pki_types::CertificateDer::pem_file_iter` is available with the current rustls features, without a new dependency (D15). Verify with `cargo check -p qmacp` and `cargo tree -p qmacp -e normal --depth 1`.
  - Result: `cargo check -p qmacp` passes (cargo warns the two new deps are unused until later groups use them); `cargo tree` shows `dirs v7.0.0` and `toml v1.2.2`. A throwaway example confirmed `rustls::pki_types::{CertificateDer, pem::PemObject}::pem_file_iter` compiles and runs with the current rustls features (removed afterwards).
- [x] 1.2 Record the baseline before any change: run `cargo nextest run -p qmacp` and `cargo nextest run -p qmcp` and write the pass counts here. A static count of `#[test]` and `#[tokio::test]` attributes gives 117 in `crates/qmacp` today, 65 of them in `tests/agent_workflows.rs`; the recorded nextest numbers are the baseline for later gates.
  - Baseline (before any code change): `cargo nextest run -p qmacp`: 117 tests run, 117 passed, 0 skipped. `cargo nextest run -p qmcp`: 57 tests run, 57 passed, 0 skipped.

## 2. Fixes to existing behavior

- [x] 2.1 Add typed request errors and stop classifying by message text (D2).
  - Add `rpc::RpcError` (`Response` / `Transport` / `AgentExited` / `Timeout` / `Decode`) and emit it from `client.rs` `request_raw` and `request_with_json`.
  - Keep `RpcResponseError` as the downcast type.
  - Make `CliError` `#[non_exhaustive]`; add `RpcResponse`, `Unsupported`, `AgentExited`, `Decode` and `OutputClosed`, plus `CliError::kind()`.
  - Classify in `CliError::from_request` by type, with `-32601` mapping to `Unsupported`.

  Covers:
  - `qmacp-cli-contract / An RPC error mentioning a timeout exits as an RPC error`
  - `qmacp-cli-contract / Undecodable response exits as an RPC error`
  - `qmacp-cli-contract / Request deadline exits as timeout` (tokio paused time on the library client)

  Verify: `cargo nextest run -p qmacp -E 'test(/exits_as_an_rpc_error|request_deadline_exits_as_timeout/)'`.

- [x] 2.2 Print `kind`, `rpcError` and `agentExit` in `output::write_error`, including when the error is wrapped in `Recovery`, and let the caller choose stdout or stderr (D2). Add a unit test `stream_commands_report_errors_on_stderr` for the stream choice; the stream-command scenarios land with their commands in 6.1 and 8.1. Covers:
  - `qmacp-cli-contract / Server error data is preserved in error output`
  - `qmacp-cli-contract / Transport failures carry no rpcError`
  - `qmacp-cli-contract / Peer error carries kind rpc`
  - `qmacp-cli-contract / Profiles on an agent without the extension`

  Confirm that the existing mesh recovery tests still pass. Verify: `cargo nextest run -p qmacp -E 'test(/error_data_is_preserved|carry_no_rpc_?error|carries_kind_rpc|profiles_on_an_agent|errors_on_stderr|mesh_/)'`.

- [x] 2.3 Answer every inbound request (D5).
  - A permission or elicitation request whose params do not parse gets a `-32602` reply.
  - A failing reply no longer aborts handling of later frames.

  Covers `qmacp-inbound-messages / Malformed permission request gets invalid params`. Verify: `cargo nextest run -p qmacp -E 'test(/malformed_permission_request_gets_invalid_params/)'`.

- [x] 2.4 Stop on a closed stdout (D9).
  - `output::OutputError::Closed` on `BrokenPipe`.
  - `EventSink::Cli` records it, and the `follow`, `watch`, `prompt` and `exec` loops check it and exit 4, with the error on stderr.

  Covers `qmacp-cli-contract / Follow stops after the reader closes stdout`. The test asserts exit 4, `kind: "output_closed"` on stderr, and that the mock server recorded no `session/cancel`. Verify: `cargo nextest run -p qmacp -E 'test(/follow_stops_after_the_reader_closes_stdout/)'`.

- [x] 2.5 Make `caps` tell `-32601`, other RPC errors (`querymtError`) and transport failure (exit 2) apart. Covers:
  - `qmacp-cli-contract / Caps against a non-QueryMT agent`
  - `qmacp-cli-contract / Caps reports a failing QueryMT capability request`
  - `qmacp-cli-contract / Caps fails when the connection drops during discovery`

  Verify: `cargo nextest run -p qmacp -E 'test(/caps_against|caps_reports|caps_fails/)'`.

- [x] 2.6 Replace `split_exec_args` with the shared `argv::split` (D8): double-quote escapes, literal backslashes elsewhere, and an error for an unterminated quote, so the whole batch is rejected in preflight. Covers:
  - `qmacp-cli-contract / Exec keeps unquoted Windows paths`
  - `qmacp-cli-contract / Unterminated quote rejects the whole batch` (asserts that the mock server saw no request after `initialize`)
  - An `argv` unit test for `\"` and `\\` inside double quotes.

  `Exec passes JSON containing quotes` is covered in 5.1, once `call` exists. Verify: `cargo nextest run -p qmacp -E 'test(/exec_keeps_unquoted|unterminated_quote|argv::/)'`.

- [x] 2.7 Lock in the permission fallback and fix the docs. Covers `qmacp-cli-contract / Allow-once cancels when only allow-always is offered` (a policy unit test that also asserts the event). Correct `skills/qmacp/cli.md` "Permissions": no fallback to another option kind. Verify: `cargo nextest run -p qmacp -E 'test(/allow_once_cancels_when_only_allow_always_is_offered/)'`.

- [x] 2.8 Pin the typed output contract. Covers `qmacp-cli-contract / Typed profiles output keeps the ok field`. Verify: `cargo nextest run -p qmacp -E 'test(/typed_profiles_output_keeps_the_ok_field/)'`.

- [x] 2.9 Docs and changelog for this group.
  - README "Output": document `kind`, `rpcError`, the broken-pipe exit 4, `caps.querymtError`, and `exec` quoting. Update `skills/qmacp/cli.md` "Batch commands" for quoting.
  - Add a CHANGELOG Unreleased entry marking BREAKING: broken-pipe exit, `caps` failure reporting, `exec` escapes, and `CliError` `#[non_exhaustive]`.

  Verify with the test `cli_docs_exec_examples_parse`, which runs `parse_exec_line` on each documented exec line, and with `cargo test -p qmacp --doc`.

- [x] 2.10 Group gate: run the full `cargo nextest run -p qmacp` suite, `cargo check -p qmcp`, `cargo nextest run -p qmcp`, then fmt and clippy for both packages. Record the commands and counts here, next to the 1.2 baseline.
  - `cargo nextest run -p qmacp`: 140 tests run, 140 passed, 0 skipped (baseline 117; +23 new: 12 CLI-contract/error tests, `malformed_permission_request_gets_invalid_params`, `follow_stops_after_the_reader_closes_stdout`, `unterminated_quote_rejects_the_whole_batch`, 5 `argv::` tests, 2 `output::` tests, `allow_once_cancels_when_only_allow_always_is_offered`, `exec_keeps_unquoted_windows_paths`, `cli_docs_exec_examples_parse`; the old `split_exec_args_keeps_quoted_text` was replaced).
  - `cargo check -p qmcp`: ok. `cargo nextest run -p qmcp`: 57 tests run, 57 passed, 0 skipped (baseline 57). qmcp source is unchanged.
  - `cargo fmt -p qmacp -p qmcp -- --check`: clean. `cargo clippy -p qmacp --all-targets -- -D warnings` and `cargo clippy -p qmcp --all-targets -- -D warnings`: clean.
  - `cargo test -p qmacp --doc`: 0 doctests, ok.
  - After review fixes: `cargo nextest run -p qmacp`: 143 run, 143 passed (+3: `follow_stops_on_closed_stdout_during_a_pending_runtime_poll`, `rpc::tests::peer_error_reads_both_representations`, `error::tests::structured_peer_errors_keep_their_kind_and_error_object`). qmcp 57/57; fmt and clippy clean for both.

## 3. Client refactor (no behavior change)

- [x] 3.1 Evaluate the ACP SDK connection layer (D1). Build a throwaway client on `agent-client-protocol` 5.6.1 and run the six checks listed in D1 (runtime-table answers, frame observation including malformed input, pass-through for `pipe`, tokio and `process` feature cost, WebSocket, qmcp compatibility). Deliverable: the outcome and its reasons written into design.md D1 and here, and D13/D16 updated to name the chosen process-handling dependency. Do not keep the throwaway code. Verify: design.md D1 states "adopted" or "not adopted" with one line per check, and `cargo check -p qmacp` passes with any dependency change.
  - Result: not adopted. A throwaway example on `agent-client-protocol` 5.6.1 with the `process` feature was built and run (WebSocket server with a malformed line, an unknown request, a notification and a result with an extra field; `sh` child agents that ignore TERM or exit 3), then deleted along with the feature and the `Cargo.lock` change. Checks: (1) runtime-table answers pass; (2) observation fails, since the SDK writes an unrequested `-32700` reply for a malformed line; (3) pass-through fails, since it assigns UUID ids and drops unknown fields; (4) `process` adds one crate (`shell-words`) and kills the process group, but has fixed 1 s/2 s shutdown bounds, no stderr pass-through, an unstructured exit message and no signal re-raise or job object; (5) WebSocket works through a `Lines` adapter; (6) `cargo check -p qmcp` passes. D1, D13 and D16 now say so; D13 uses `libc` (unix) and `windows-sys` (windows), which task 4.4 adds when it first uses them. `cargo check -p qmacp` passes with no dependency change.
- [x] 3.2 Add `transport` with the WebSocket implementation (D1; D15 headers and TLS hooks left unused). Move the socket split, ping and pong handling, and `native_tls_connector` out of `AcpClient::connect_inner`. Verify that the existing WebSocket and TLS tests pass: `cargo nextest run -p qmacp -E 'test(/secure_websocket|secure_connection_works_with_both_providers/)'`.
  - Result: `transport` module (`Inbound`, object-safe `FrameSink`/`FrameStream`, `Transport`) and `transport::websocket` (`connect`, `from_socket`, `WebSocketOptions` with the D15 header and extra-root hooks unused, ping/pong, `native_tls_connector`) moved out of `AcpClient::connect_inner`. `cargo nextest run -p qmacp -E 'test(/secure_websocket|secure_connection_works_with_both_providers/)'`: 2 passed.
- [x] 3.3 Add `rpc::Peer`, built as 3.1 decided, and move into it:
  - Result: `rpc::Peer` (`rpc/peer.rs`) holds ids, pending, timeouts, flush acks, the dispatcher (`Responder` list + one `InboundHandler`), `subscribe()` (lossless), and the `Trace`/`Diagnostics` hooks. `AcpClient` wraps it and registers `QueryMtHandler` (compaction, assistant text, cursors, built-in replies). New test `peer_correlates_responses_answers_requests_and_taps_every_frame`. The full suite passes unchanged except that `cancel_write_deadline_is_classified_as_timeout` builds its client through `connect_with` (DEV-3). See DEV-3.
  - id allocation, pending responses, timeouts and notification flush acks;
  - the inbound dispatcher with responder and built-in slots (D5);
  - the lossless `subscribe()` tap (D6);
  - the trace and diagnostics hooks (D7).

  Make `AcpClient` a wrapper that registers the QueryMT compaction handler. Verify with the full `cargo nextest run -p qmacp` suite: every test from the 2.10 record passes unchanged.
- [x] 3.4 Add `ClientOptions` and `AcpClient::connect_with(transport, options)`. Re-express `connect` and `connect_with_events` on top of them (D4). Keep the diagnostics default as stderr. Add a unit test `default_client_options_match_the_legacy_constructors` (30 s request timeout, 10 s connect timeout, protocol version 1, no meta, no responders, stderr diagnostics, extension events off). Verify with `cargo nextest run -p qmacp -E 'test(/default_client_options_match|mesh_/)'` (the `mesh watch` tests go through `connect_with_events`), `cargo check -p qmcp` and `cargo nextest run -p qmcp`, with qmcp source unchanged.
  - Result: `options::ClientOptions` (+ `Events`), `AcpClient::connect_with(transport, options)` and `connect_ws`; `connect` and `connect_with_events` are built on them. `default_client_options_match_the_legacy_constructors` passes; `cargo nextest run -p qmacp -E 'test(/default_client_options_match|mesh_/)'`: 12 passed; `cargo check -p qmcp` ok, qmcp source unchanged. See DEV-3.
- [x] 3.5 Group gate: full `qmacp` and `qmcp` suites plus fmt and clippy for both. Record the results here.
  - Result: `cargo nextest run -p qmacp`: 145 run, 145 passed (143 + `peer_correlates_responses_…` + `default_client_options_match_…`). `cargo check -p qmcp` ok; `cargo nextest run -p qmcp`: 57/57. `cargo fmt -p qmacp -p qmcp -- --check` clean; `cargo clippy --all-targets -- -D warnings` clean for both. `cargo test -p qmacp --doc`: ok.

## 4. Addresses, settings, stdio agents and the mock agent

- [x] 4.1 Agent addresses and the URL rule (D3).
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

  - Result: `address::{AgentAddress, resolve, AddressInputs}` with `label()`; global `-a/--agent`, `-u/--url`, `--spawn` (at most one) and `QMACP_AGENT`; `url::normalize_acp_ws_url` returns a full `ws://`/`wss://` URL unchanged after validation, and only the shorthand gets port 3030 and `/acp/ws`; `CliError::connection_failed(endpoint, querymt_hint, err)` drops the `qmtcode --acp-ws` hint unless the address is the default shorthand (`connection_with_cause` stays, with the hint, for qmcp). Tests: `spawn_and_url_together_are_rejected`, `unknown_scheme_is_rejected`, `full_url_keeps_its_root_path`, `full_url_without_a_port_uses_the_scheme_default`, `shorthand_keeps_the_querymt_defaults`, `default_address_is_the_local_querymt_server`, plus resolver and label unit tests; qmcp `qmcp_uses_a_full_url_as_given`. Verify commands: qmacp 9 passed, qmcp filter passed; full suites qmacp 157/157, qmcp 58/58, fmt and clippy clean. Until later tasks land, a `stdio:` address exits 1 with "stdio agents are not supported yet" (4.3) and `@NAME` exits 1 with "unknown agent name NAME" (no config file is read before 4.6); `default_agent` is not consulted yet.
- [x] 4.2 `serve --script` on `--listen -` and `--listen ws://…` (D14), with the shared `rules` module (D5), `transport::stdio_self`, `transport::websocket_listener`, the dedicated stdin thread and the explicit process exit (D9).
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

  - Result: new lib modules `rules` (patterns, `match_fits`, `substitute`), `listen` (`Listen::parse`, the `--listen-public` rule), `serve` (script model with `deny_unknown_fields`, validation, `serve_connection`), `transport::stdio` (`stdio_self` with the dedicated stdin thread, `one_line`) and `transport::websocket::Listener`; binary module `bridge.rs` (`serve`) and `Command::Serve` (rejected by `validate_batch_command`). `main` passes `stream_command = true` for `serve`, and calls `std::process::exit` with the status. Tests: parse tests in `serve::tests`, `rules::tests`, `listen::tests`, `transport::stdio::tests`, and the 15 scenario tests in `tests/serve.rs` (named after the scenarios, plus `match_tables_select_among_rules_with_the_same_method`). Verify command: 28 passed. A script `[[rule]]` with a `requests` entry that has no `params` sends `{}`. The WebSocket listener accepts any request path (the `PATH` of `--listen` is only echoed in the `listening` line). Full suites: qmacp 185/185, qmcp 58/58, fmt and clippy clean.
- [x] 4.3 Stdio child transport for `stdio:` addresses (D13): `argv::split`, NDJSON framing, stderr forwarding with `--agent-stderr`, the stderr tail, non-JSON line diagnostics, and early-exit handling with `agentExit`. Tests spawn `qmacp serve` (4.2) as the agent. Covers:
  - `qmacp-transports / Agent flag with a stdio address`
  - `qmacp-transports / Caps over a spawned stdio agent`
  - `qmacp-transports / Environment address is used when no flag is given`
  - `qmacp-transports / Flag overrides the environment address`
  - `qmacp-transports / Spawn arguments stay out of logs`
  - `qmacp-transports / Non-JSON stdout line is skipped`
  - `qmacp-transports / Child exits before answering`
  - `qmacp-transports / Quiet keeps agent stderr`

  Verify: `cargo nextest run -p qmacp -E 'test(/stdio_address|spawned_stdio|environment_address|spawn_arguments|non_json_stdout|child_exits|quiet_keeps/)'`.

  - Result: `transport::stdio_child` (`spawn`, `ChildGuard`, `AgentStderr`, 4096-byte stderr tail, NDJSON framing through `argv::split` addresses), global `--agent-stderr inherit|null`, `main` connects `stdio:` addresses and calls `ChildGuard::finish` after dropping the client (`--allow-insecure` with a stdio address exits 1). `FrameStream::next` now fails with an `RpcError`, so a non-zero or signalled exit reaches pending requests as `RpcError::AgentExited` (`kind: agent_exited`, `agentExit`); `Peer` reports an unparseable line from a non-WebSocket transport as `<name>: skipped a line that is not JSON: <line>` and calls the new `Trace::record_raw`. Tests: 8 in `tests/stdio_agent.rs` (verify command 8 passed); full `qmacp` 193/193, clippy and fmt clean. `ChildGuard::finish` is only "wait 5 s, then kill" until 4.4 adds the process group, TERM escalation and signals.
- [x] 4.4 Spawned agent shutdown and signals (D13): own process group or job object, stdin close, 5 s wait, terminate, 2 s, force-kill, and the same on SIGINT/SIGTERM/SIGHUP followed by re-raising the signal. Add the dependency 3.1 chose (`libc` and `windows-sys`, or the SDK `process` feature). Covers, all `#[cfg(unix)]`:
  - `qmacp-transports / Child is terminated after the command` (a shell child that traps TERM; the pid is checked with `kill -0`)
  - `qmacp-transports / Grandchild is terminated with the agent` (a shell wrapper that starts a background `sleep`)
  - `qmacp-transports / Interrupt stops the agent`

  The Windows job-object path is not run by these tests; record here that it is unverified unless the suite is run on Windows. Verify: `cargo nextest run -p qmacp -E 'test(/child_is_terminated|grandchild_is_terminated|interrupt_stops/)'`.

  - Result: `crates/qmacp/Cargo.toml` gains `libc` (unix) and `windows-sys` (windows), as design D13/D16 say after task 3.1. `stdio_child::spawn` puts the agent in its own process group (`process_group(0)`); `ChildGuard::finish` waits 5 s after the client closed stdin, then SIGTERMs the group, polls for 2 s, SIGKILLs it; `ChildGuard::stop_now` does the same without the 5 s wait. `main::stop_agent_on_signals` handles SIGINT/SIGTERM/SIGHUP, stops the agent, restores the default disposition and re-raises (a `SIGNALLED` flag keeps `run` from exiting first when the agent's death ends the command). Tests (unix only): `child_is_terminated_after_the_command` (7.6 s), `grandchild_is_terminated_with_the_agent`, `interrupt_stops_the_agent` (asserts the wait status is SIGINT); verify command 3 passed; `ps` shows no leftover process. Full `qmacp` 196/196, fmt and clippy clean. **The Windows job-object path (`windows_job`) is not compiled or run here and is unverified.**
- [x] 4.5 WebSocket options (D15): `--connect-timeout`, `-H/--header` (validated, values never formatted), and `--cacert` PEM roots through the root-store builder, which accepts an empty native store when extra roots are given. `-H`, `--cacert` and `--allow-insecure` are rejected for a stdio address. Covers:
  - `qmacp-transports / Connect timeout is honoured`
  - `qmacp-transports / Custom header is sent in the handshake` (reads the header with `accept_hdr_async` in the mock)
  - `qmacp-transports / Header values are redacted from failures`
  - `qmacp-transports / Malformed header is rejected`
  - `qmacp-transports / Cacert works without system roots` (a unit test that gives the builder an empty native list)
  - `qmacp-transports / Header with a stdio address is rejected`

  Verify: `cargo nextest run -p qmacp -E 'test(/connect_timeout|header|cacert/)'`.

  - Result: global `--connect-timeout SECS` (1-300), `-H/--header` (repeatable; a later header of the same name replaces an earlier one) and `--cacert PATH`; `transport::websocket::{parse_header, load_cacert, build_root_store}` (an empty native store is accepted only when extra roots are given); `ClientOptions::{headers, extra_roots}` reach the handshake and the root store; `-H`, `--cacert` and `--allow-insecure` with a stdio address exit 1 before anything starts. Tests: `connect_timeout_is_honoured`, `custom_header_is_sent_in_the_handshake`, `header_values_are_redacted_from_failures`, `malformed_header_is_rejected`, `header_with_a_stdio_address_is_rejected`, and the websocket unit tests `cacert_works_without_system_roots` (embedded throwaway self-signed certificate), `cacert_without_a_certificate_is_rejected`, `headers_parse_and_errors_never_show_the_value`. Verify command: 8 passed. Full `qmacp` 204/204, `qmcp` 58/58, fmt and clippy clean. The `wss://` path with `--cacert` against a live TLS server is not exercised end to end (only the root-store builder is).
- [x] 4.6 Config file (D3): the `config` module with `deny_unknown_fields`, `--config`, `--no-config`, `QMACP_CONFIG_DIR`, named agents, `@NAME`, `default_agent`, and `Settings` resolution into `ClientOptions`. Parse tests for every key: default, accepted value, rejected value. Settings whose behavior arrives in later groups (`meta`, `advertise`, client info, `authenticate`, `request_timeout_secs`, `ext`) are parsed and carried here and get their end-to-end scenarios in 5.3, 5.4 and 7.1. Covers:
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

  - Result: lib module `config` (`ConfigFile::parse/load`, `config::load(explicit, no_config)`, `config_dir()`, `SettingsLayer::over` for precedence, manifest `ext` paths resolved against the file's directory); global `--config PATH`, `--no-config`; `--permission` is now optional so a saved `permission` can apply; `@NAME` and `default_agent` select an entry whose settings sit above `[defaults]` and below flags; headers merge lower-first with same-name replacement. Applied now: `headers`, `cacert`, `permission`, `connect_timeout_secs`, `request_timeout_secs`; carried into `ClientOptions` and inert until 5.3/5.4/7.x: `meta`, `advertise`, `client_name`/`client_version`, `authenticate` (`ext` is parsed and resolved but not yet loaded). Tests: key-by-key unit tests in `config::tests` (default, accepted, rejected for every key) and 11 binary tests in `tests/config.rs` named after the scenarios, including `help_works_with_an_invalid_config_file`. Verify command: 21 passed. Full `qmacp` 222/222, `qmcp` 58/58, fmt and clippy clean. See DEV-5.
  - Review fixes: an `[agent.NAME]` entry whose address is `stdio:` and that sets `headers` or `cacert` is now a config error naming the key (`stdio_agent_entry_rejects_websocket_settings`); `[defaults]` values stay ignored for stdio agents. `rpc::Peer` keeps how the connection ended, so a request sent after a spawned agent exited fails at once with `agent_exited` instead of waiting for its timeout (`a_request_after_the_agent_exited_fails_with_that_exit`). The `serve` WebSocket listener runs each handshake on the client's task, so a client that never completes it does not block the next one (`listener_keeps_accepting_while_a_client_stalls_its_handshake`). The Windows `windows_job` module had an unused `AsRawHandle` import (a warning under `-D warnings`); removed, and the module was checked with `cargo clippy --target x86_64-pc-windows-msvc` in a scratch crate (the full crate cannot be cross-checked here: `ring` needs a Windows C toolchain). The job-object behavior is still not run. Full `qmacp` 225/225, `qmcp` 58/58, fmt and clippy clean.
- [x] 4.7 Agents without QueryMT extensions (D10): the "unsupported" runtime observation and its per-connection cache, `choose_delivery` and `observe_prompt_completion` fallbacks, capability-aware `open_session`, and the `follow` hint. The agent in these tests is `qmacp serve` with a script that answers `_querymt/*` with `-32601`. Covers:
  - `qmacp-cli-contract / New prompt on an agent without runtime state`
  - `qmacp-cli-contract / Prompt to an existing session falls back to plain delivery`
  - `qmacp-cli-contract / Explicit steer on an agent without it is unsupported`
  - `qmacp-cli-contract / Agent that can neither load nor resume`
  - `qmacp-cli-contract / Follow on an agent without runtime state`

  Confirm that the existing prompt, follow and recovery tests against the QueryMT mock still pass unchanged (test bodies unchanged; the shared `MockServer` fixture advertises what QueryMT advertises, load and resume, see DEV-6). Verify: `cargo nextest run -p qmacp -E 'test(/without_runtime_state|falls_back_to_plain|explicit_steer|neither_load_nor_resume|prompt|follow/)'`.

  - Result: `AcpClient` caches per connection that `_querymt/session/runtimeState` answered `-32601` (`runtime_state_unsupported`). `session::runtime_observation` then fails with `Unsupported` naming the method, and without sending when cached; `choose_delivery` resolves `Auto` to `Prompt`; `observe_prompt_completion` returns `Ok(None)` (the `prompt_returned` output); `open_session` reads the cached initialize result and sends `session/resume` only with `sessionCapabilities.resume` and `session/load` only with `loadSession` (neither: `Unsupported`, nothing sent); `follow` appends the `listen --attach` hint (`CliError::unsupported`, `with_hint`). qmcp source is unchanged. Tests in `tests/stdio_agent.rs` against `qmacp serve` with `_querymt/*` answered `-32601`: `new_prompt_on_an_agent_without_runtime_state`, `prompt_to_an_existing_session_falls_back_to_plain_delivery`, `explicit_steer_on_an_agent_without_it_is_unsupported`, `agent_that_can_neither_load_nor_resume`, `follow_on_an_agent_without_runtime_state` (requests that must not arrive are scripted as `exit = 9`, which would turn the exit code into 2). `Load-only agent is not sent a resume` is covered with `listen --attach` in 6.1. The `MockServer` fixture now advertises resume like QueryMT, see DEV-6. Full `qmacp` suite 230/230 at that point.

- [x] 4.8 Docs for this group.
  - README: a "Connecting" section (address forms, `QMACP_AGENT`, the config file with every key, its type, default, limits and invalid-value behavior, stdio agents and how they are stopped, the `--permission` note for local agents) and a "Mock agent" section with the `serve` script reference.
  - New `skills/qmacp/connecting.md`, linked from `skills/qmacp/SKILL.md`; update `skills/qmacp/testing.md` to mention `serve` for client tests.
  - `crates/qmcp/docs/how-to-connect.md`: the URL rule.
  - CHANGELOG Unreleased, BREAKING: full URLs are used as given, for qmacp and qmcp.

  Verify with the tests `connecting_docs_examples_parse` (clap `try_parse_from` on each documented command line), `docs_example_config_loads` and `docs_example_serve_script_loads`.

  - Result: `crates/qmacp/README.md` has "Connecting" (address forms, URL rule, WebSocket options, stdio agents and their shutdown, config file with a key table that names the `permission = "ask"` limitation of DEV-5) and "Mock agent" (script reference); new `skills/qmacp/connecting.md` linked from `SKILL.md`; `skills/qmacp/testing.md` and `cli.md` mention `serve` and the address flags; `crates/qmcp/docs/how-to-connect.md` states the URL rule; CHANGELOG Unreleased has the BREAKING URL entry and an Added entry. The three tests are in `main.rs` `docs_tests` (they parse each documented `qmacp` line with clap `try_parse_from`, and load the first toml block of each doc as config and as serve script): 3 passed.

- [x] 4.9 Group gate: full `qmacp` and `qmcp` suites plus fmt and clippy for both. Record the results here.
  - Result: `cargo nextest run -p qmacp`: 233 run, 233 passed (225 + 5 for 4.7 + 3 docs tests). `cargo nextest run -p qmcp`: 58/58. `cargo fmt -p qmacp -p qmcp -- --check`: clean. `cargo clippy --all-targets -- -D warnings` clean for both. `cargo test -p qmacp --doc`: ok (0 doctests).

## 5. Raw RPC

- [x] 5.1 `call` and `notify` commands using `AcpClient::call_raw` and `notify_raw`, with verbatim method names and verbatim result printing. Accepted in `exec`; `Command::reads_stdin` learns `call … -` and `notify … -`. Covers:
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

  - Result: `AcpClient::call_raw` / `notify_raw` (initialize first, method verbatim, request timeout); `Command::{Call, Notify}` in `commands.rs`; `commands::preflight` (called first in `main.rs` `run`) parses params before any connection; `validate_batch_command` checks `call`/`notify` lines of an `exec` batch and `reads_stdin` learns `call … -`. `call` prints the result with `output::write_json` (no `ok`); `notify` prints `{ok, method, notificationState}`. The `MockServer` fixture gained `Reply::Close` (a WebSocket close frame). The tests are in `tests/agent_workflows.rs`, named after the scenarios (`usage_error_carries_kind_usage` is in 5.2). Verify command: 10 passed (5 more under 5.2).

- [x] 5.2 Params input: inline JSON, `@file`, `-`, and `--param k=v` / `k:=json` with bracket nesting. Mixing forms, duplicate keys, a key used as both value and parent, and invalid JSON are rejected before connecting. Covers:
  - `qmacp-raw-rpc / Param flags build a typed object`
  - `qmacp-raw-rpc / Dotted param key stays one key`
  - `qmacp-raw-rpc / Params from a file`
  - `qmacp-raw-rpc / Invalid params JSON is rejected before connecting` (asserts the mock server accepted no connection)
  - `qmacp-cli-contract / Usage error carries kind usage`

  Verify: `cargo nextest run -p qmacp -E 'test(/param_flags|dotted_param|params_from_a_file|invalid_params_json|kind_usage/)'`.

  - Result: binary module `raw.rs` (`parse_params`: inline JSON, `@PATH`, `-`, `--param KEY=VALUE` / `KEY:=JSON` with `a[b][c]` nesting, flag order kept; mixing, duplicates, value/parent conflicts, bad keys and invalid JSON are `CliError::Usage`), with 8 unit tests. Scenario tests as listed under 5.1 (the two verify commands together: 15 passed).

- [x] 5.3 Global `--meta JSON|@PATH` deep-merged in `Peer` for every request and notification including `initialize`, with qmacp leaves winning, plus the global `--request-timeout` replacing the fixed constant (D4). Covers:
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

  - Result: `rpc::apply_meta` (deep merge, leaves already in the params win; non-object params or `_meta` are `CliError::Usage` carried as the error and returned by `CliError::from_request`) is applied in `Peer::call` and `Peer::notify` from `PeerConfig::meta`, so `initialize` is covered and replies are not touched. Global `--meta JSON|@PATH` and `--request-timeout` are parsed as text in `main.rs` (`HandshakeFlags`) so every bad value is exit 1 before connecting (clap's own range check would exit 2). Saved `meta` and `request_timeout_secs` layer under the flags. Tests as named in the task; verify command (together with 5.4): 18 passed.

- [x] 5.4 Handshake overrides: `--protocol-version`, `--client-capabilities`, `--advertise`, `--client-name`, `--client-version`, `--authenticate` (checked against `authMethods`), the cached raw initialize result, and `caps --raw`. Covers:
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

  - Result: `AcpClient::initialize` builds the default typed request and patches its JSON (`protocolVersion`, wholesale `clientCapabilities`, `_meta` advertise entries, `clientInfo`); the raw result is cached beside the typed one (`initialize_raw`) and `caps --raw` prints it verbatim after sending `initialize` only; `--authenticate` is checked against `authMethods` (usage error, nothing sent) and sent right after a successful initialize. New global flags: `--protocol-version`, `--client-capabilities`, `--advertise KEY=JSON`, `--client-name`, `--client-version`, `--authenticate`. The `MockServer` fixture gained `start_with_init`. Verify command passes together with 5.3 (18 passed).

- [x] 5.5 Docs: README "Raw RPC" section and a new `skills/qmacp/raw.md` (call, notify, params, meta, timeouts, handshake, `caps --raw`), linked from `skills/qmacp/SKILL.md`. Verify that each documented example parses, with the doc-example test `raw_docs_examples_parse`.
  - Result: README "Raw RPC" and `skills/qmacp/raw.md` (linked from `SKILL.md`); `raw_docs_examples_parse` (in `main.rs` `docs_tests`) parses 16 documented command lines with clap: passed.
- [x] 5.6 Group gate: full `qmacp` suite plus fmt and clippy. Record the results here.
  - Result: `cargo nextest run -p qmacp`: 275 run, 275 passed (233 + 42 new: 8 `raw::` unit tests, 15 for 5.1/5.2, 18 for 5.3/5.4, `raw_docs_examples_parse`). `cargo nextest run -p qmcp`: 58/58. `cargo fmt -p qmacp -p qmcp -- --check` clean; `cargo clippy --all-targets -- -D warnings` clean for both; `cargo test -p qmacp --doc` ok.

## 6. Inbound observation and responders

- [x] 6.1 `listen` command over `Peer::subscribe` (subscribed before `initialize`), with `--method`, `--match`, `--count`, `--timeout`, clean-close handling, errors on stderr (`main` passes `stream_command = true` to `output::error_stream`), and `--attach` through `session::open_session`. Add `listen` to the `exec` rejections. Covers:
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

  - Result: `Command::Listen` (`--method`, `--match POINTER=JSON`, `--count`, `--timeout`, `--attach`, `--cwd`) and `commands::listen`: it subscribes before `initialize`, opens the session with `session::open_session`, prints each matching frame verbatim with `output::write_event`, and ends on the count (exit 0, after `AcpClient::flush` so a just-printed request's reply is written), the timeout (4 with a count, else 0), or the end of the connection (clean close: 0, or 2 before the count; any other end: its error, exit 2). `main` passes `stream_command = true` for `listen`; `listen` is rejected in `exec`. Library changes in `rpc::Peer`: the taps are now fed after the inbound handler ran (so a reply the handler queues is ahead of a flush a subscriber then requests), the reader clears the taps when the connection ends (a subscriber drains what was queued, then sees the end), `connection_end()` says whether the close was clean, and `flush()` is a write barrier (an empty queue entry acked by the writer). Tests use a new `ListenServer` fixture in `tests/agent_workflows.rs` (frames before the initialize result; then stay, close frame or dropped TCP). Verify command: 14 passed. Full `qmacp` 288/288, `qmcp` 58/58, fmt and clippy clean.
  - Review fixes: `--timeout` now starts before `initialize` and also bounds `initialize` and `--attach`; setup that is still running at the deadline ends with exit 4 (`kind: timeout`), as a failed open does (`listen_timeout_covers_a_stalled_attach`). `Peer::flush` no longer returns `Ok` when the writer has stopped or the barrier is not reached in time: it returns the connection's end, or `RpcError::Timeout` for method `flush`. `listen --count` still ignores that result on purpose (the count is reached; a flush fails only when the connection is gone).

- [x] 6.2 Global `--trace PATH|-` with the D7 record format (`conn`, `dir`, `ts`, `frame` or `raw`, and `n` under a listener), never written to stdout. Covers:
  - `qmacp-inbound-messages / Trace records both directions`
  - `qmacp-inbound-messages / Trace does not change stdout`
  - `qmacp-inbound-messages / Trace keeps a non-JSON line`
  - `qmacp-inbound-messages / Serve trace marks the client side`

  Verify: `cargo nextest run -p qmacp -E 'test(/trace_/)'`.

  - Result: lib module `trace` (`TraceSink::open` for a file in append mode or `-` for stderr, flushed per record; `TraceSink::conn(conn, n)` gives the `rpc::Trace` a `Peer` uses; `traced(transport, trace)` wraps a transport for `serve`; an RFC 3339 UTC timestamp helper without a new dependency, unit-tested). `--trace` is global; `main` gives the agent connection `conn: "agent"`, `bridge::serve` gives the listening side `conn: "client"` (and `n` from 1 per accepted WebSocket client; the `n` field is not covered by a test). `pipe` and `proxy` (group 8) should use `traced` too. Tests: `trace_records_both_directions`, `trace_does_not_change_stdout` (`--trace -` writes to stderr), `trace_keeps_a_non_json_line`, `serve_trace_marks_the_client_side`, plus the timestamp unit test: 5 passed.
  - Review fixes: the `n` field is now covered by `listener_trace_numbers_each_client` in `tests/serve.rs` (two WebSocket clients give `n` 1 and 2). After review: full `qmacp` 297/297, `qmcp` 58/58, fmt, clippy `-D warnings` for both and `cargo test -p qmacp --doc` clean.

- [x] 6.3 `--extension-events` and the library `ClientOptions::extension_events` (default off). Covers:
  - `qmacp-inbound-messages / Unknown extension notification reaches the follow stream`
  - `qmacp-inbound-messages / Extension events are off by default`

  Confirm that qmcp output is unchanged with `cargo nextest run -p qmcp`. Verify: `cargo nextest run -p qmacp -E 'test(/extension_notification|extension_events_are_off/)'`.

  - Result: `ClientOptions::extension_events` (default off) reaches `QueryMtHandler`, which emits `{"type":"extension","method","params"}` for every inbound `_`-prefixed notification, before the compact event the same frame may also produce; global `--extension-events`. Verify command: 2 passed; `cargo nextest run -p qmcp`: 58/58.

- [x] 6.4 Responders `--reply` and `--reply-error` on the `rules` module (D5): exact and prefix patterns with the precedence order, request-field substitution, overriding the built-ins, duplicate patterns rejected, and the stderr diagnostic for a refused request. Covers:
  - `qmacp-inbound-messages / Custom client method is answered from a file`
  - `qmacp-inbound-messages / Responder overrides permission policy`
  - `qmacp-inbound-messages / Prefix responder answers a method family`
  - `qmacp-inbound-messages / Exact responder wins over a prefix`
  - `qmacp-inbound-messages / Reply echoes a request field`
  - `qmacp-inbound-messages / Unhandled client request still gets method not found`
  - `qmacp-inbound-messages / Unhandled request is reported on stderr`

  Verify: `cargo nextest run -p qmacp -E 'test(/answered_from_a_file|responder_|reply_echoes|still_gets_method_not_found|reported_on_stderr/)'`.

  - Result: lib module `responder` (`--reply`, `--reply-error`, `--reply-exec`, `--reply-timeout`: `parse_*`, `build`, `table`) on `rules::{Pattern, substitute}`; entries are ordered by `Pattern::specificity`, a METHOD used twice across the three flags is a usage error, and everything is parsed in `main.rs` `run` before connecting. `rpc::Responder::answer` now returns `Answered { answer, event }`; `Dispatcher` spawns each answer on a `JoinSet` (aborted with the reader; Trap 1) and counts them so `Peer::flush` also waits for answers still running (Trap 2; `listen_waits_for_a_spawned_reply_before_exiting`). `AcpClient::connect_with` wraps each responder so its `event` goes to the event sink. An unhandled request writes `unhandled request METHOD: answered -32601` through `Diagnostics`, silenced by the new `ClientOptions::quiet` (`--quiet`). Tests in `tests/responders.rs` use an `InboundServer` that sends requests when the client calls `_x/m` and so run the scenarios with `call _x/m` instead of `prompt s1 hi` (see DEV-7). Verify command: 12 passed. The reply order of two answers is no longer guaranteed (DEV-8).
- [x] 6.5 `--reply-exec` and `--reply-timeout` (no shell, at most 8 runs at once). Covers, all `#[cfg(unix)]`:
  - `qmacp-inbound-messages / Program output becomes the result` (with `cat` as the program, so the result is the forwarded `{"method","params"}` document; the test asserts that exact value)
  - `qmacp-inbound-messages / Failing program yields internal error` (using `false`)
  - `qmacp-inbound-messages / Slow program is cut off by the reply timeout`
  - `qmacp-inbound-messages / Two requests run their programs at the same time`

  These tests are Unix-only and stay unverified on Windows; record that here. Verify: `cargo nextest run -p qmacp -E 'test(/program_output|failing_program|slow_program|two_requests_run/)'`.

  - Result: `Action::Exec` in `responder.rs` (`tokio::process::Command`, `argv::split`, `kill_on_drop`, stdin `{method, params}`, one JSON value on stdout, `-32603` plus a diagnostic on failure or timeout, one shared `Semaphore` of 8 acquired inside the spawned answer). The four scenario tests are `#[cfg(unix)]` in `tests/responders.rs` (`program_output_becomes_the_result`, `failing_program_yields_internal_error`, `slow_program_is_cut_off_by_the_reply_timeout` (checks with `ps` that the sleep is gone), `two_requests_run_their_programs_at_the_same_time`); verify command: 4 passed. **Unix-only, unverified on Windows.**
- [x] 6.6 `--permission ask` (D5): the binary-local flag enum, the `ask.rs` responder over a reader and writer, the terminal opened before connecting, and the `permission` config value. The library `PermissionPolicy` and qmcp are unchanged. Covers:
  - `qmacp-cli-contract / Ask selects the chosen option` (drives the responder with an in-memory reader and writer and asserts the reply and the event)
  - `qmacp-cli-contract / Ask treats an empty answer as cancel` (same harness)
  - `qmacp-cli-contract / Ask without a terminal is a usage error` (`#[cfg(unix)]`; runs the binary in a new session with `setsid` and asserts that the mock server accepted no connection)

  The prompt on a real terminal is checked by hand in 9.1. Verify: `cargo nextest run -p qmacp -E 'test(/ask_/)'` and `cargo check -p qmcp`.

  Note from the 4.6 review (DEV-5): the config parser already accepts `permission = "ask"` (`config::PermissionName::Ask`), and `main.rs` `run` currently exits 1 with "permission \"ask\" is not available yet" when it is selected. Replace that branch with the `ask` responder, and make `--permission ask` and the config value take the same path.

  - Result: binary `ask.rs` (`AskResponder` over a boxed reader and writer, a mutex serializing prompts, `spawn_blocking` for the read, `open_terminal` for `/dev/tty` or `CONIN$`/`CONOUT$`); `--permission` is now the binary-local `PermissionArg` (four values) and the config's `permission` takes the same path in `run`, which opens the terminal before connecting and pushes the responder after the scripted ones (so a `--reply*` wins). `policy::permission_selected` / `permission_cancelled` were split out of `permission_response` (library behavior unchanged). `main` now ends with `std::process::exit` so a blocked terminal read cannot delay exit. Tests: `ask_selects_the_chosen_option`, `ask_treats_an_empty_answer_as_cancel`, `ask_answers_malformed_params_with_invalid_params` (unit, in-memory reader and writer), `ask_without_a_terminal_is_a_usage_error` and `ask_from_the_config_file_takes_the_same_path` (unix, `setsid` in `pre_exec`, asserts the listener accepted nothing); `cargo nextest run -p qmacp -E 'test(/ask_/)'` passes and `cargo check -p qmcp` is ok. **The prompt on a real terminal is not checked yet (9.1).**
- [x] 6.7 Docs: README "Observe and respond" and a new `skills/qmacp/inbound.md` (listen, trace, extension events, responders, `--permission ask`, plus the `--reply-exec` security note). Verify with the doc-example parse test `inbound_docs_examples_parse`.
  - Result: README "Observe and respond", new `skills/qmacp/inbound.md` (linked from `SKILL.md`), the `--permission ask` mentions in `cli.md`, `connecting.md` and the README config table; the docs say that `--timeout` also bounds setup and that a timeout during setup exits 4, and carry the `--reply-exec` security note. `inbound_docs_examples_parse` parses 20 documented command lines with clap: passed.
- [x] 6.8 Group gate: full `qmacp` and `qmcp` suites plus fmt and clippy. Record the results here.

  - Result: `cargo nextest run -p qmacp`: 320 run, 320 passed (297 + 23: 3 `responder::` unit tests plus 1, 3 `ask::` unit tests, 12 + 1 + 2 in `tests/responders.rs`, `inbound_docs_examples_parse`; one `rpc::peer` test was made order-independent). `cargo nextest run -p qmcp`: 58/58. `cargo fmt -p qmacp -p qmcp -- --check` clean; `cargo clippy -p qmacp -p qmcp --all-targets -- -D warnings` clean; `cargo test -p qmacp --doc` ok. Review (DEV-12, resolved): `--quiet` now sets `ClientOptions::diagnostics = Discard` as D7 says, so it also silences `inbound error` and the skipped non-JSON line; the separate `ClientOptions::quiet` flag is gone and `non_json_stdout_line_is_skipped` runs without `--quiet`. Review also added `responder::stop_running` (a `--reply-exec` program outlived qmacp when the command ended first; test `running_program_is_stopped_when_the_command_ends`), manifest `[[reply]]` error `data` in the reply (`manifest_reply_error_keeps_its_data`), and single-line escaping and cancel-on-write-failure in the `ask` prompt (`ask_shows_agent_text_on_one_line`, `ask_cancels_when_the_prompt_cannot_be_shown`).
  - Second review (with the 7.4 rework): SIGINT/SIGTERM/SIGHUP sent to qmacp's pid left a running `--reply-exec` program behind (the handler existed only for stdio agents and stopped only the agent). `main.rs` `stop_on_signals` is now installed for every address and calls `responder::stop_running` with the agent stop before re-raising; test `running_program_is_stopped_when_qmacp_is_terminated` (fails without the fix). Both stop tests now track the reply program by the pid it writes to a per-test file, not by matching `ps` command text.
## 7. Extension manifests

- [x] 7.1 Manifest model, loader and offline inspection (D11, D12):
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

  - Result: lib module `manifest` (`Manifest::parse` with `deny_unknown_fields` raw structs and key-naming errors, `Sources`/`load`/`load_with` with the replacement rule and notes, the process-wide `install`/`registry`) and binary module `ext.rs` (the runtime clap tree built from the registry, `Parsed`, `run_offline`). `ext` is a static subcommand with unparsed trailing args (help flag disabled); `--ext`, `--no-ext` and `--use-ext` are global flags. `main.rs` `run` loads manifests after the config and address are resolved, installs them, runs `commands::preflight`, then runs `ext describe` / `ext list --offline` on a no-connection branch before the `connecting` line. Tests: 9 unit tests in `manifest::tests` (every key default/accepted/rejected, loader order, replacement, strictness) and the scenario tests in `tests/ext.rs` (`working_directory_manifests_are_ignored`, … `offline_list_does_not_connect`, `config_manifest_path_is_relative_to_the_file`; the nine rejection scenarios are separate tests over `assert_rejected`, which also checks that no connection was made). Verify command passes. See DEV-9 and DEV-10.

- [x] 7.2 Running `ext` commands: typed args with the fixed spelling, the exact-placeholder template, `requires` gates (cached per connection) with `ext --force`, `unwrap`, verbatim printing, and `ext` lines in `exec`. `Command::reads_stdin` learns a `json` argument given as `-`. Covers:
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

  - Result: `ext::parse` (typed values, defaults, json arguments via `raw::parse_params`, at most one `-`), `manifest::build_params` (exact placeholders, absent entries dropped), `ext::run` (gates through `requires`: `initialize` pointer or `AcpClient::call_raw_cached`, per-connection cache; `--force`; `timeout_secs` via `call_raw_with_timeout`; `unwrap`, missing target is `Rpc` with the result in `recovery`; notification receipt). `Command::reads_stdin` learns a json argument `-` through `ext::reads_stdin`; `exec` validates `ext` lines in preflight. 17 scenario tests in `tests/ext.rs`; verify command passes.

- [x] 7.3 Manifest `[advertise]` and `[[reply]]` with the active-namespace rule and `--use-ext` (D11): active set from the command, the flag and the `exec` preflight; command-line values win. Covers:
  - `qmacp-extension-manifests / Manifest advertisement is sent for its own command`
  - `qmacp-extension-manifests / Installed manifest does not change other commands`
  - `qmacp-extension-manifests / Use-ext applies a manifest to prompt`
  - `qmacp-extension-manifests / Manifest reply answers an agent request`
  - `qmacp-extension-manifests / Command-line responder wins over the manifest`
  - a test `use_ext_with_an_unknown_namespace_is_rejected`
  - a test `exec_batch_activates_the_namespaces_of_its_ext_lines`

  Verify: `cargo nextest run -p qmacp -E 'test(/manifest_advertisement|installed_manifest_does_not|use_ext|manifest_reply|wins_over_the_manifest|exec_batch_activates/)'`.

  - Result: `main.rs` computes the active namespaces (`--use-ext`, the `ext` command, and `commands::ext_namespaces` over the lines of an `exec` batch, whose stdin is now read in `preflight`); manifest `[advertise]` entries are added to `ClientOptions::advertise` only when the key is absent, and manifest `[[reply]]` entries go behind the command-line responders (`responder::build(flags, manifest_entries, …)`). Tests in `tests/ext.rs`; `use_ext_applies_a_manifest_to_another_command` runs `call`, not `prompt` (DEV-10). Verify command passes.

- [x] 7.4 Embedded `crates/qmacp/ext/querymt.toml`.
  - Cover the untyped methods from `crates/agent-runtime/src/agent/handle/ext.rs` `handle_ext_method`.
  - Gate each command on `_querymt/capabilities` `/methods`, and declare `[discovery]` for it.
  - Give each command typed args from its handler's request struct; give complex payloads a single `json` arg used as the whole params.
  - Leave typed commands untouched.

  Covers:
  - `qmacp-extension-manifests / Embedded worktree list command`
  - `qmacp-extension-manifests / Typed pin command output is unchanged`
  - a unit test `embedded_querymt_manifest_parses`

  Verify: `cargo nextest run -p qmacp -E 'test(/embedded_|typed_pin_command_output_is_unchanged/)'`.

  - Result: `crates/qmacp/ext/querymt.toml` (48 commands covering `handle_ext_method` minus the typed ones and `chat`/`tokenCount`; each gated on `_querymt/capabilities` `/methods` containing its method, `[discovery]` declared). Each command takes typed `[[command.arg]]` entries from its handler's request struct (wire names as the struct declares them); only `agents add`, `session set-delegate-model` and `schedules create` take one required positional `json` argument as the whole params (DEV-11 resolved, DEV-13). `embedded_querymt_manifest_parses` rejects any other whole-params json argument and any unused argument; six `embedded_*` scenario tests in `tests/ext.rs` assert the exact params sent. Verify command passes (11 tests); full `cargo nextest run -p qmacp` 393 passed, `-p qmcp` 58 passed, fmt, clippy `-D warnings` and `cargo test -p qmacp --doc` clean.

- [x] 7.5 `ext list` online (D12): manifest commands, the recursive `_meta` advertisement walk, per-namespace `[discovery]` with coverage, and `skipped`. Covers:
  - `qmacp-extension-manifests / ACP-standard advertised extension is listed`
  - `qmacp-extension-manifests / Third-party discovery is listed under its namespace`
  - `qmacp-extension-manifests / Discovery is not called by other commands`
  - `qmacp-extension-manifests / Agent without the discovery method is listed as null`
  - `qmacp-extension-manifests / Failing discovery is reported per namespace`
  - `qmacp-extension-manifests / Coverage is reported per method`

  Verify: `cargo nextest run -p qmacp -E 'test(/advertised_extension_is_listed|discovery|coverage_is_reported/)'`.

  - Result: `ext::list_online` (recursive `_meta` walk with `~0`/`~1` escaping, per-namespace discovery with `null` for `-32601`, `{"error":…}` for another RPC error, coverage after removing one leading `_`). Six scenario tests in `tests/ext.rs`; verify command passes.

- [x] 7.6 Docs: README "Extensions" section, and a new `skills/qmacp/extensions.md` with the manifest reference (every key with its type, default, limits and invalid-value behavior), the load order and replacement rule, an example manifest for a non-QueryMT `_com.example/*` extension that uses `[advertise]`, `[[reply]]` and `[discovery]`, and the ACP `_meta` advertisement explanation. Verify that the example manifest in the doc is loaded by the test `extensions_doc_example_manifest_loads`.
  - Result: README "Extensions", new `skills/qmacp/extensions.md` (load order, reference table, advertisement and replies, discovery, example `acme` manifest) linked from `SKILL.md`; `extensions_doc_example_manifest_loads` loads the example and parses the documented command lines.

- [x] 7.7 Group gate: full `qmacp` suite plus fmt and clippy. Record the results here.

  - Result: `cargo nextest run -p qmacp`: 383 run, 383 passed (320 + 63: 9 `manifest::` unit tests, `embedded_querymt_manifest_parses`, 52 in `tests/ext.rs`, `extensions_doc_example_manifest_loads`). `cargo nextest run -p qmcp`: 58/58. `cargo fmt -p qmacp -p qmcp -- --check` clean; `cargo clippy -p qmacp -p qmcp --all-targets -- -D warnings` clean; `cargo test -p qmacp --doc` ok.
  - Review rerun (after the review fixes listed under 6.8): `cargo nextest run -p qmacp`: 387/387; `cargo nextest run -p qmcp`: 58/58; fmt and clippy clean; every `Verify` command of 6.4 to 7.6 passes.
  - Re-review of the 7.4 rework (after the signal fix under 6.8): `cargo nextest run -p qmacp`: 394/394; `cargo nextest run -p qmcp`: 58/58; `cargo check -p qmcp` ok; fmt and clippy `-D warnings` clean; `cargo test -p qmacp --doc` ok; every `Verify` command of 6.4 to 7.6 passes.

## 8. Pipe and proxy

- [x] 8.1 `pipe` (D14): verbatim forwarding on the dedicated stdin thread, invalid-line and non-JSON diagnostics, outstanding-id tracking with `--linger`, clean-close handling, errors on stderr (`main` passes `stream_command = true` to `output::error_stream` for `pipe`, `proxy` and `serve`), and `--auto-reply`. Add `pipe`, `proxy` and `serve` to the `exec` rejections. Covers:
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

  - Result: `bridge::run_pipe`/`pipe`/`pipe_loop` in the binary (`src/bridge.rs`): stdin read on the dedicated thread (`transport::stdio::stdin_lines`, new; `stdio_self` uses it), lines sent as written when they are one JSON object, a writer task so a full pipe never stops the reader, outstanding ids with `--linger`, clean close vs pending requests (exit 0 / 2), `--auto-reply` (first matching responder, else `client::inbound_request_reply`, now `pub`; `Answer::into_reply` is new and shared with the dispatcher; events stay off stdout). `Command::Pipe` and `Command::Proxy` are rejected in `exec` (`validate_batch_command`) and `run` branches for them in `main.rs` after the options are built (not an early branch before `run`: they need the resolved address and options). `stream_command` covers `pipe` and `proxy`, so errors go to stderr. `stop_on_signals` stays installed and also stops every agent that `pipe`/`proxy` started (`bridge::stop_agents`). Tests in `tests/pipe.rs` plus two unit tests in `bridge::tests`; verify command: 12 passed. DEV-14 (resolved in review): `Inbound::Frame` now carries the received text, and `pipe` and `proxy` forward it when it is one line (D9); `one_line_frames_are_forwarded_as_received` covers both commands. Review also removes a stopped agent from `bridge::LIVE_AGENTS` (`forget_agent`, test `stopped_agents_are_forgotten`), so a long-running `proxy --listen ws://…` does not keep one entry per past client and a signal never targets a stale, possibly reused process group id. Second review: `--linger 0` returned exit 0 even with a request unanswered; it now expires at once and exits 4 then, as the spec ("requests still unanswered when the linger expires SHALL exit 4"), the README and `--help` say (test `linger_zero_with_an_unanswered_request`). Also from the second review (CodeRabbit findings checked against the code): outstanding ids are a list, so a raw line that reuses an outstanding id waits for both responses (`a_reused_request_id_waits_for_both_responses`); when the agent closes cleanly, `pipe` no longer waits for auto-replies still being produced, such as an unanswered `--permission ask` prompt (`pipe_does_not_wait_for_an_answer_after_the_agent_closed`); after stdin ends, a failed or stuck final write to the agent is an error (exit 2), not exit 0; finished auto-reply tasks are reaped during the session; a `--linger` or request timeout too large for a deadline means no deadline instead of a panic.
- [x] 8.2 `pipe --rpc` and `pipe --init` (D14): the line parser, the shared id counter, raw lines passed through, and the printed handshake. Covers:
  - `qmacp-transports / Line mode assigns ids`
  - `qmacp-transports / Line mode passes raw frames through`
  - `qmacp-transports / Line mode rejects bad params`
  - `qmacp-transports / Init then a line-mode session`

  Verify: `cargo nextest run -p qmacp -E 'test(/line_mode/)'`.

  - Result: `bridge::parse_line` (METHOD [PARAMS], `#` comments, raw `{` lines, shared id counter, a skipped line consumes no id) and `--init` through `client::handshake_requests` (initialize built as `AcpClient::initialize` builds it, then `authenticate`; each sent after the previous response, bounded by `--request-timeout`; an error response is printed and ends `pipe` with exit 3). `--meta` is merged into the lines qmacp builds, not into raw frames. Four scenario tests plus `pipe_init_with_a_failed_handshake_fails`; verify command passes.
- [x] 8.3 `proxy` on `--listen -` and `--listen ws://…` with the `--listen-public` rule (D14). Each client gets its own agent connection; either side ending ends the pair; the stdio form exits 2 within a second of the agent leaving. Covers:
  - `qmacp-transports / Stdio-to-WebSocket proxy relays a call`
  - `qmacp-transports / Public listener requires an explicit flag`
  - `qmacp-transports / WebSocket clients get separate agents`
  - `qmacp-transports / Proxy closes downstream when upstream closes` (the test keeps the proxy's stdin open)
  - `qmacp-transports / Proxy exits when the client side ends`
  - `qmacp-transports / Listener survives one client leaving`

  Verify: `cargo nextest run -p qmacp -E 'test(/proxy_|public_listener|separate_agents|listener_survives/)'`.

  - Result: `bridge::proxy`/`pair`/`forward` over two forwarding tasks, `Listen::parse` first (usage error before anything is opened), per-client task for handshake, agent connection and pair, `AgentTarget::open` per client (one `stdio:` process per client), `listening ws://…` unless `--quiet`. Stdio client side: client end exits 0 after `ChildGuard::finish`; agent end `stop_now` and exit 2 with the agent's error. Six scenario tests in `tests/pipe.rs`; verify command passes. Second review: on Windows every agent shared one job object and stopping any agent closed it, so one WebSocket client leaving killed the other clients' agents and later agents ran without a job; `stdio_child` now gives each agent its own kill-on-close job (`windows_job::Job`, closed on drop) kept in the agent's guard. Also: `stop_agents` sets a stopping flag under the registry lock that `AgentTarget::open` checks before it spawns, so a client that connects while a signal is stopping the agents gets no new, unstoppable agent (checked in `stopped_agents_are_forgotten`); with `--listen -`, a failed write to stdout no longer exits 0 (closed reader: exit 4 as in D9, other errors exit 3); the listener reports a failed write to an agent. The `sh` agent test is `#[cfg(unix)]` and the tests quote the `--spawn` paths. The Windows module was checked with `cargo check --target x86_64-pc-windows-msvc` in a scratch crate (the full crate cannot cross-build here: `aws-lc-sys` needs MSVC); not run on Windows.
- [x] 8.4 Docs and naming.
  - README "Pipe and proxy" section and a new `skills/qmacp/transports.md` (`pipe`, `--rpc`, `--init`, `proxy`, how `pipe` and `proxy` differ, the `--listen-public` warning).
  - Update the crate `description` in `Cargo.toml`, the `lib.rs` docs and the CLI `about` in `main.rs` `Cli` from "QueryMT ACP WebSocket server" to "any ACP agent".

  Verify with the doc-example parse test `transports_docs_examples_parse`, `cargo test -p qmacp --doc`, and `qmacp --help` showing the new text.
  - Result: README "Pipe and proxy", `skills/qmacp/transports.md` (linked from `SKILL.md`), `transports_docs_examples_parse` (README section and the skill doc; caught one misplaced global flag), `Cargo.toml` description, `lib.rs` docs, the CLI `about` and the SKILL description. `qmacp --help` shows "JSON CLI for any ACP agent: QueryMT, or any other agent over WebSocket or stdio"; `cargo test -p qmacp --doc` ok.
- [x] 8.5 Group gate: full `qmacp` suite plus fmt and clippy. Record the results here.


  - Result: `cargo nextest run -p qmacp`: 419 run, 419 passed (394 + 22 in `tests/pipe.rs` + 2 `bridge::tests` + `transports_docs_examples_parse`). `cargo nextest run -p qmcp`: 58/58. `cargo fmt -p qmacp -p qmcp -- --check` clean; `cargo clippy -p qmacp -p qmcp --all-targets -- -D warnings` clean; `cargo test -p qmacp --doc` ok. No stray agent processes after the suite (`ps`). After review fixes: 421/421 (two review tests added), fmt, clippy and doc tests clean. After the second review: 424/424, qmcp 58/58, fmt, clippy `-D warnings` and doc tests clean.
## 9. Integration and downstream

- [x] 9.1 Live checks, verified by hand because they need a provider or a terminal. Use an isolated config and DB, not a user-run service, and record the commands and observed outputs here.
  - QueryMT over stdio: build `qmtcode` and run `qmacp --spawn 'qmtcode --acp' caps`, `ext list` and `ext querymt worktree list`.
  - QueryMT over WebSocket: `qmacp --agent <isolated qmtcode --acp-ws address> --extension-events follow` on a disposable session.
  - An ACP agent that is not QueryMT and is installed locally: `caps --raw`, `prompt --new`, `listen --attach` and a `pipe --init --rpc` session. Record which agent and version. If none is available, say so here and run the same commands against `qmacp serve` with a script that has no `_querymt/*` rules; that leaves the real-agent check not done.
  - `--permission ask` on a real terminal: one allowed and one cancelled request.
  - After each stdio run, confirm with `ps` that no agent process is left.
  - Result (isolated: `env -i` with `HOME`, `XDG_*` and `QMACP_CONFIG_DIR` under `/tmp/live9`, `qmtcode --db /tmp/live9/s.db`; the user's own running `qmtcode --api` was not touched; `timeout` on every command):
    - Built `qmtcode` with `cargo build -p querymt-agent --example qmtcode` (version `nightly-71-g0f3429591-dirty`).
    - QueryMT over stdio: `qmacp --spawn '<qmtcode> --acp' caps` printed the agent info, `acp` flags and the `querymt` capabilities (exit 0). `ext list` printed 48 `commands`, `advertised` (1), `discovered.querymt` with per-method `covered`, `skipped` 0. `ext querymt worktree list` exits 3 with `kind: "unsupported"`: this qmtcode build with its default profile does not advertise `querymt/worktree/list` in `_querymt/capabilities` (no workspace service configured), so the gate refuses, and `ext --force querymt worktree list` returns the agent's `-32603` `workspace_service_unavailable` as `rpcError`. `ext querymt agents list` (advertised) returned `{"generation":0,"agents":[]}`.
    - QueryMT over WebSocket: `qmtcode --acp-ws=127.0.0.1:39301`; `caps`, `new --cwd /tmp/live9/w` (disposable session) and `--extension-events follow SESSION` (`done`, `stopReason: idle`, exit 0) worked.
    - Non-QueryMT agent: OpenCode 2.4.4 (`opencode acp`, installed at `/opt/homebrew/bin/opencode`, isolated `HOME`). `caps --raw` printed its `initialize` result; `caps` gave `querymt: null`; `prompt --new --cwd /tmp/live9/w` created the session and sent the prompt (`delivery: prompt`, no `_querymt/*` request failed), but the coder's run stopped it with `timeout` before an answer. Second review ran it to the end (OpenCode answers without a login, with its default free model), in `env -i` with `HOME` and `XDG_*` under `/tmp/rev9`: `qmacp --spawn 'opencode acp' --agent-stderr null prompt --new --cwd /tmp/rev9/w --timeout 90 'say hi'` printed the session events, a `text` event with the answer and `done` (`observationState: prompt_returned`, `stopReason: endTurn`, usage, `text`), exit 0, no `opencode` process left (DEV-16, resolved). `sessions` listed the session; `listen --attach SESSION --timeout 8` printed the replayed `session/update` frames (exit 0); `printf 'session/list {...}' | qmacp --spawn 'opencode acp' pipe --init --rpc` printed the `initialize` response (id 1) and the `session/list` response (id 2), exit 0.
    - `--permission ask`: no physical terminal is available to this run. Verified on a pseudo-terminal instead (Python `pty`, so qmacp opened `/dev/tty` as it does on a console) against `qmacp serve` with a rule that sends `session/request_permission`: answer `1` replied `{"outcome":{"outcome":"selected","optionId":"yes"}}`, an empty answer replied `{"outcome":{"outcome":"cancelled"}}` (read from `--trace`). A keyboard-driven check on a real terminal is not done (DEV-15, accepted: the pseudo-terminal runs the same `/dev/tty` path).
    - `proxy --listen ws://127.0.0.1:0/acp` with a `stdio:` agent: two `pipe --init` clients each got an `initialize` response and two agent processes ran; SIGTERM to the proxy stopped both agents (`agent process exited on signal 15`) and the proxy.
    - After each stdio run `ps` showed no agent process of this run (the only `qmtcode` left is the user's own service, started before this run).
- [x] 9.2 Downstream checks: `cargo tree -i qmacp --workspace --depth 1` (expect only `qmcp`), then `cargo check -p qmcp`, `cargo nextest run -p qmcp`, `cargo fmt -p qmcp -- --check` and `cargo clippy -p qmcp --all-targets -- -D warnings`. Record the results here.
  - Result: `cargo tree -i qmacp --workspace --depth 1` shows only `qmcp`; `cargo check -p qmcp` ok; `cargo nextest run -p qmcp`: 58/58; `cargo fmt -p qmcp -- --check` clean; `cargo clippy -p qmcp --all-targets -- -D warnings` clean. qmcp's only source change is the 4.1 unit test `qmcp_uses_a_full_url_as_given` in `src/server.rs`; its URL behavior comes from `qmacp::url` (docs: `crates/qmcp/docs/how-to-connect.md`).
- [x] 9.3 CHANGELOG Unreleased "Added" entry for the universal-tool features (addresses and config, stdio agents, raw RPC, listen and trace, responders, `--permission ask`, manifests, `pipe`, `proxy`, `serve`), next to the BREAKING entries from 2.9 and 4.8. Then run `openspec validate make-qmacp-universal-acp-tool --strict`. Verify that the command passes and record it here.

  - Result: CHANGELOG Unreleased "Added" entry "qmacp is a universal ACP tool" (addresses and config, stdio agents, raw RPC, listen and trace, responders, `--permission ask`, manifests, `pipe`, `proxy`, `serve`) next to the BREAKING entries under Changed. `openspec validate make-qmacp-universal-acp-tool --strict`: "Change 'make-qmacp-universal-acp-tool' is valid" (exit 0).
## Workflow follow-up

- Archive the change after review. Before archiving, check that every scenario test above is present and passing, and that the CHANGELOG covers the BREAKING items.
