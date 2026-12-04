# Deviations

## DEV-1: `RpcResponseError` stays a value wrapper next to `RpcError::Response`
- Ref: design.md D2; task 2.1
- Planned: `RpcResponseError` "wraps `Response`" so `downcast_ref` call sites keep working.
- Implemented: `rpc::RpcResponseError(Value)` still holds the raw JSON-RPC error object and is what the client returns inside the `anyhow::Error` for a peer error (re-exported as `client::RpcResponseError`, so `mesh.rs` and `session.rs` are unchanged). `RpcResponseError::to_rpc_error()` gives the structured `RpcError::Response { code, message, data }`. The other `RpcError` variants (`Transport`, `Timeout`, `Decode`, `AgentExited`) are returned directly as `anyhow::Error`.
- Why: keeps the raw error object verbatim for `rpcError` output (unknown extra fields survive) while still offering the enum.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. D2's goal (downcast call sites keep working, peer errors classified by type) is met, and the verbatim object serves `Server error data is preserved in error output` better. Review added `rpc::peer_error`, used by `CliError::from_request` and `caps`, so an `RpcError::Response` is classified the same way (`unsupported`/`rpc` with `rpcError`) instead of falling to a bare `Rpc`. design.md D2 updated to describe this.

## DEV-2: `output::write_error` takes a `Stream` enum; stream selection lives in `output::error_stream`
- Ref: design.md D2 ("takes the target stream as an argument"); task 2.2
- Planned: `main` picks stderr for `listen`, `pipe`, `proxy` and `serve`, and for `OutputClosed`.
- Implemented: `output::Stream { Stdout, Stderr }` and `output::error_stream(stream_command: bool, &CliError)`. `main` currently passes `false` for `stream_command` because `listen`, `pipe`, `proxy` and `serve` do not exist yet; groups 6 and 8 must pass `true` for them.
- Why: those commands land in later groups.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. This is the D2 design (caller passes the stream; stderr for stream commands and `OutputClosed`) with a named helper. design.md D2 now names `output::error_stream`; tasks 6.1 and 8.1 note that `listen`, `pipe`, `proxy` and `serve` must pass `stream_command = true`.

## DEV-3: `Peer` has one inbound handler slot plus a responder list; `ClientOptions` carries `permission` and `events`; unapplied options are inert
- Ref: design.md D4, D5; tasks 3.3, 3.4
- Planned: `Peer` owns the dispatcher "with responder and built-in slots"; `ClientOptions` has the D4 fields; `connect_with(transport, options)`.
- Implemented:
  - `rpc::Peer` takes one `InboundHandler` (the built-in slot; `AcpClient` registers the QueryMT handler there) and `PeerConfig::responders: Vec<Arc<dyn Responder>>` (the responder slot, consulted first, no matching rules yet; the `rules` engine lands with 4.2/6.4). `Peer::call` returns `anyhow::Result<Value>` carrying `RpcResponseError`/`RpcError` (DEV-1), not `Result<Value, RpcError>`.
  - `ClientOptions` adds `permission: PermissionPolicy` and `events: Events { Quiet, Stdout, Channel }` to the D4 fields, because `connect`/`connect_with_events` need them and `connect_with(transport, options)` takes nothing else. `AcpClient::connect_ws(url, endpoint, options)` opens the WebSocket first.
  - `meta`, `protocol_version`, `client_capabilities`, `advertise`, `client_info`, `authenticate`, `trace` and `extension_events` exist on `ClientOptions` and are not applied yet; tasks 5.3, 5.4, 6.2 and 6.3 apply them. `Trace`, `Direction` and the diagnostics sink exist on `Peer` and are wired through `PeerConfig`.
  - The `cancel_write_deadline_is_classified_as_timeout` unit test built an `AcpClient` from private fields; it now builds one with `connect_with` over a stalled mock `FrameSink`. It asserts the same things (30 s paused-time deadline, `session/cancel` written, `Elapsed` downcast, exit 4, message text).
- Why: keeps group 3 free of behavior change while giving later groups their slots.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. One handler slot plus an ordered responder list is the D5 dispatcher with its two slots; responder selection by specificity is still owned by 6.4/7.x. The extra `ClientOptions` fields replace the arguments the legacy constructors took, and inert fields are owned by 5.3, 5.4, 6.2 and 6.3. `anyhow::Result` from `Peer::call` is the accepted DEV-1 shape. The test rewrite asserts the same behavior. design.md D4 lists the added fields and `connect_with`/`connect_ws`; D5 names the two slots.

## DEV-4: `AgentAddress::WebSocket` holds the URL text and a `shorthand` flag, not a `Url`
- Ref: design.md D3; task 4.1
- Planned: `AgentAddress` is `WebSocket(Url)` or `Stdio { program, args }`; `@NAME` is resolved by the caller.
- Implemented: `AgentAddress::WebSocket { url: String, shorthand: bool }`, `Stdio { program, args }` and a third variant `Named(String)` returned by `parse` for `@NAME`. `address::resolve` applies the flag/`QMACP_AGENT`/`default_agent`/default order and reports `is_default`.
- Why: `url::Url` re-serializes (adds a `/` to an empty path, drops an explicit default port), which would break "used exactly as given"; `shorthand` and `is_default` carry what the error-hint rule needs.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. Keeping the text is what the "WebSocket URLs are used as given" requirement needs, and `Named` is still resolved by the caller as D3 says. design.md D3 now describes the three variants and `resolve`.

## DEV-5: Config `permission = "ask"` is rejected until 6.6; saved headers and cacert are ignored for stdio agents
- Ref: specs qmacp-cli-contract (Config connection setting keys; Settings follow a fixed precedence), qmacp-transports (`-H`, `--cacert` with a stdio address); task 4.6
- Planned: `permission` accepts `"ask"`; `-H`, `--cacert` and `--allow-insecure` with a stdio address exit 1.
- Implemented:
  - `"ask"` is accepted by the config parser (`PermissionName::Ask`), but selecting it for a run exits 1 with "permission \"ask\" is not available yet", because the `ask` responder is task 6.6.
  - The stdio rejection applies to the command-line flags only. Headers and `cacert` that come from `[defaults]` or the agent entry are ignored for a stdio agent (a shared `[defaults]` table may hold WebSocket settings and still be used with `--spawn`). A saved `headers` on an `[agent.NAME]` entry whose address is `stdio:` is also ignored, not an error.
  - The resolved settings are a `SettingsLayer` merged with `over`, not a separate `Settings` struct that converts to `ClientOptions`; `main.rs` builds the options from the merged layer.
- Why: `ask` cannot work before 6.6; failing on a shared `[defaults]` table would make a config with a WebSocket header unusable with `--spawn`.
- Contradicts a requirement or design decision: no (the second point narrows "SHALL exit 1" to the flags; flagged for the reviewer)
- Status: accepted
- Ruling: accepted, with one code change. (1) `ask` exiting 1 is interim: the `ask` behavior and the `permission` config value belong to task 6.6, which now carries a note to replace the branch in `run`. (2) The requirement names the flags; shared `[defaults]` headers and `cacert` being ignored for a stdio agent keeps one config file usable with `--spawn`, and does not contradict it. An `[agent.NAME]` entry that pairs a `stdio:` address with `headers` or `cacert` is self-contradictory, so the reviewer made it a config error naming the key (`config.rs`, test `stdio_agent_entry_rejects_websocket_settings`) instead of ignoring it silently. (3) `SettingsLayer` merged with `over` is the D3 resolution order under another name. design.md D3 now describes the layers and the stdio rule.

## DEV-6: The shared `MockServer` initialize result now advertises resume
- Ref: task 4.7 ("existing prompt, follow and recovery tests against the QueryMT mock still pass unchanged"); spec qmacp-cli-contract / Sessions are opened only with advertised methods
- Planned: the tests in `tests/agent_workflows.rs` pass without any edit.
- Implemented: the test code is unchanged, but the fixture's initialize reply in `MockServer::start` gains `agentCapabilities.sessionCapabilities.resume = {}` next to `loadSession: true`. Two tests (`follow_can_capture_without_stdout_streaming`, `follow_timeout_bounds_stalled_resume_and_load`) script `session/resume` and now only reach it when it is advertised.
- Why: the mock claimed to be a QueryMT server but advertised only `loadSession`; a real QueryMT server advertises both (design Context, `send_agent_lifecycle.rs`). The requirement says resume is sent only when advertised, so the fixture had to say what QueryMT says. No test assertion changed.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. `crates/agent-runtime/src/agent/handle/send_agent_lifecycle.rs` builds the QueryMT initialize result with `load_session(true)` and `SessionCapabilities::resume`, as design Context and D10 say, so the old fixture did not describe QueryMT. The diff of `tests/agent_workflows.rs` removes only the old initialize literal in `MockServer::start`; no test body or assertion changed. Task 4.7 now says "test bodies unchanged; the shared fixture advertises what QueryMT advertises".

## DEV-7: Responder scenario tests run `call _x/m`, not `prompt s1 hi`
- Ref: spec qmacp-inbound-messages (Scripted responders, Unhandled requests); task 6.4
- Planned: scenarios are phrased with `prompt s1 hi`.
- Implemented: `tests/responders.rs` uses an agent that sends the inbound requests when the client calls `_x/m` and then answers that call, so every scenario runs `qmacp … call _x/m`. The responder path is the same for every command (it is in `Peer`), and `prompt` needs a session and a QueryMT-style completion protocol the fixture would have to imitate.
- Why: a smaller fixture that keeps the command open until the replies are in, with no change to what is asserted (the exact reply frames the agent receives).
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The requirements (`Scripted responders answer agent requests`, `Unhandled requests are refused and reported`) are about the reply to an inbound request, not about `prompt`; the dispatch is in `Peer` and is the same for every command, and the tests assert the exact reply frames. `prompt` itself is covered by the existing agent-workflow tests. tasks.md 6.4 already records the substitution.

## DEV-8: Responder answers are spawned, so reply order is not request order
- Ref: design.md D5 (Trap 1 of the handoff); task 6.4
- Planned: the dispatcher awaits `responder.answer` (design says only that `--reply-exec` requests are spawned).
- Implemented: every responder answer (scripted, exec, ask) is spawned onto a `JoinSet` owned by the dispatcher, and `Peer::flush` waits for answers that are still running. Replies from responders may therefore be written after the reply to a later request that the built-in handler answered inline. The `Answered` struct carries an optional event that `AcpClient` emits on its sink.
- Why: a program or a person must not stop the reader (design D5), and `listen --count` must not exit before a spawned reply is written. JSON-RPC does not order replies.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. D5's goal is that the reader is never blocked; no spec requirement orders replies. Review checked that the dispatcher increments the in-flight count before the frame reaches the taps (`dispatch` runs the handler first), so `listen --count 1` cannot flush before a spawned answer is counted. Review also found that a spawned `--reply-exec` program outlived qmacp when the command ended first (`std::process::exit` skips `kill_on_drop`) and added `responder::stop_running`, called in `main.rs` after the client is dropped (test `running_program_is_stopped_when_the_command_ends`). design.md D5 now describes spawned answers, `flush` and `stop_running`.

## DEV-9: The manifest registry is process-wide, and `exec` stdin is read in preflight
- Ref: design.md D11 ("`parse_exec_line` receives the same manifests"), D3 startup order; tasks 7.1, 7.2, 7.3
- Planned: manifests are passed to the `ext` parser and to `parse_exec_line`; `exec` reads its stdin lines when it runs.
- Implemented: `manifest::install(registry)` sets a process-wide `OnceLock` once in `main.rs` `run`, and `ext::parse`, `Command::reads_stdin`, `parse_exec_line`'s `ext` handling and `validate_batch_command` read `manifest::registry()` (empty when nothing is installed, so unit tests and clap-only parses need no manifests). `commands::preflight` now reads the lines of a stdin `exec` batch (`Exec { from_stdin }`) before connecting, because the namespaces of its `ext` lines decide `[advertise]` and `[[reply]]` before `initialize`. Consequence: a batch with a parse error (for example an unterminated quote) now exits 1 before any connection; `unterminated_quote_rejects_the_whole_batch` asserts that no connection is made instead of "no request after initialize" (stronger, same exit and error).
- Why: avoids threading manifests through every clap-parsed `Command` and exec helper; the registry is read-only after startup.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. `parse_exec_line` and the `ext` parser still read the same manifests, as D11 asks, through one read-only registry. The spec (`Exec lines support quoting and escapes` / `Unterminated quote rejects the whole batch`) requires exit 1 and no request for either line; not connecting at all meets that more strictly, and the changed test still asserts exit 1, `kind: usage` and that the agent saw nothing (its listener accepted no connection). D11's active-namespace rule needs the batch before `initialize`, and D9 already says `exec` reads stdin before any work starts. design.md D11 now describes the process-wide registry and the preflight read.

## DEV-10: `use_ext_applies_a_manifest_to_another_command` runs `call`, not `prompt`
- Ref: spec qmacp-extension-manifests / Use-ext applies a manifest to prompt; task 7.3
- Planned: `qmacp --use-ext acme prompt --new hi`, test named `use_ext_applies_a_manifest_to_prompt`.
- Implemented: the scenario runs `--use-ext acme call _x/m` (the activation is in `main.rs` and independent of the command), and the test is named `use_ext_applies_a_manifest_to_another_command`. Likewise the manifest reply scenarios use `call _x/m` with an agent that sends the request then answers (same reason as DEV-7).
- Why: `prompt` needs a session and a QueryMT-style completion protocol the fixture would have to imitate.
- Contradicts a requirement or design decision: no
- Status: accepted
- Ruling: accepted. The requirement is that `--use-ext` activates a manifest for a command other than `ext`; the activation is computed in `main.rs` before connecting and does not depend on the command, so `call` exercises the same path. Same reasoning as DEV-7 for the manifest reply scenarios. tasks.md 7.3 records the substitution.

## DEV-11: The embedded `querymt` manifest gives every command one json `--params` instead of typed arguments
- Ref: design.md D11 (Embedded manifest content: "Param shapes come from each handler's request struct. Commands for methods whose params are complex objects (`schedules/create`, `worktree/handoff` and similar) take a single `type = "json"` argument used as the whole params"); task 7.4 ("Give complex payloads a single `json` arg used as the whole params")
- Planned: commands with simple params get typed arguments mirroring the handler's request struct (for example a `session_id` string, booleans, integers); only complex payloads take one json argument.
- Implemented: all 48 commands in `crates/qmacp/ext/querymt.toml` take one optional json `--params` used as the whole params (`params = "{params}"`); the header comment says "see the server's request types for their shape". Recorded by the reviewer from the coder's 7.4 result and handoff; the coder did not list it as a deviation.
- Why (coder): the handlers' request shapes are not mirrored.
- Contradicts a requirement or design decision: yes, design D11 and task 7.4. The spec requirement (`The embedded QueryMT manifest covers untyped extension methods`) is still met: every method has a gated command.
- Status: resolved
- Ruling: resolved (re-review of the 7.4 rework). The code now follows D11: review spot-checked the manifest against the handler structs (`agents list/remove`, `profile agents/set-active`, `session history` and `session tool-content` with their camelCase fields and nested `loadWindow`, `session undo/redo/undo-stack/delegate-models/tools`, every `worktree` command against `WorktreeCreateRequest`/`WorktreeIdRequest`/`WorktreeTargetRequest`/`WorktreeMergeRequest`/`WorktreePublishRequest`/`WorktreeHandoffRequest`/`WorktreeRecoverRequest`, `model-info`, the `auth`, `mesh`, `remote` and `schedules` commands) for wire names, casing, required vs optional and value types, and found no mismatch. An empty `loadWindow` (no window flag) is equivalent to an absent one: `LoadWindow` is `serde(default)` and the handler uses `unwrap_or_default()`. The three whole-params commands are the ones whose payload typed arguments cannot express (DEV-13).
- Earlier ruling: open. It contradicts D11 and the explicit wording of task 7.4, so it cannot be accepted, and mirroring about 40 request structs (`ext_roster.rs`, `ext_profiles.rs`, `ext_session_ops.rs`, `ext_session_history.rs`, `ext_worktree_ops.rs`, `ext_schedules.rs`, `ext_auth.rs`, `ext_remote.rs`, `ext_mesh.rs`, `ext_models.rs`) is coder work, not a review fix. Task 7.4 is unticked. Either the coder follows D11 (typed args for simple request structs, one json arg for complex ones, with `ext describe` showing them), or the user amends D11 and task 7.4 to the single `--params` design.
- Resolution: the 48 commands in `ext/querymt.toml` now take typed `[[command.arg]]` entries from their handlers' request structs, with the params template mapping them to the wire field names each struct declares (snake_case, or camelCase for `session history` and `session tool-content`). Only `agents add`, `session set-delegate-model` and `schedules create` take one required positional `json` argument as the whole params. `embedded_querymt_manifest_parses` enforces that, and six scenario tests in `tests/ext.rs` assert the exact params sent. See DEV-13 for the one place the choice of complex payloads differs from the design's example list.

## DEV-12: `--quiet` did not silence qmacp's own peer diagnostics
- Ref: design.md D7 ("`--quiet` maps to `Discard` for qmacp's own diagnostics only"); spec qmacp-inbound-messages / Unhandled requests are refused and reported; qmacp-transports / Spawned agent output is handled predictably; task 6.4
- Planned: `--quiet` sets `ClientOptions::diagnostics = Discard`.
- Implemented (coder): a separate `ClientOptions::quiet` flag silenced only the unhandled-request note; `ClientOptions::diagnostics` stayed `Stderr`, so `inbound error` and the skipped non-JSON line were still written under `--quiet`. Recorded by the reviewer from the coder's 6.8 note and handoff; the coder did not list it as a deviation. The coder cited `non_json_stdout_line_is_skipped`, which ran with `--quiet` and asserted the diagnostic.
- Contradicts a requirement or design decision: yes, design D7 (no spec requirement: the `Non-JSON stdout line is skipped` scenario has no `--quiet`, and `Quiet keeps agent stderr` is about the agent's own stderr, which is a different stream)
- Status: resolved
- Ruling: resolved. Review removed `ClientOptions::quiet`; `main.rs` sets `.diagnostics(Discard)` under `--quiet`, the QueryMT handler uses `options.diagnostics`, and the two remaining `eprintln!("inbound error: cannot reply …")` calls (dispatcher and handler) now go through `Diagnostics`. `non_json_stdout_line_is_skipped` runs without `--quiet`, as its spec scenario does; `quiet_keeps_agent_stderr` still passes (agent stderr is copied by `stdio_child`, not through `Diagnostics`). README notes that `--quiet` discards the non-JSON line diagnostic. design.md D7 lists the diagnostics `--quiet` covers.

## DEV-13: `worktree handoff` takes typed arguments; `agents add` and `session set-delegate-model` take a json whole-params argument
- Ref: design.md D11 (Embedded manifest content: "`schedules/create`, `worktree/handoff` and similar" take a single `json` argument); task 7.4
- Planned: `worktree handoff` is one of the complex payloads that take one `json` argument as the whole params.
- Implemented: `WorktreeHandoffRequest` is flat (`workspace_id`, `session_id`, and the flattened `HandoffOptions` `name` and `summary: bool`), so `worktree handoff` takes typed arguments (`--workspace-id`, `--session-id`, `--name`, `--summary`). The complex set is instead `agents add` (nested `MemberSpec`), `session set-delegate-model` (`model_id` must be able to be `null`, and `reasoning_effort` is tri-state, which typed arguments cannot express) and `schedules create` (nested `trigger`). Also: `model-info` takes one `provider` and `model` (sent as a one-element `models` array) and `remote attach-session` has an optional json `--meta` argument for `_meta`; neither uses a json argument as the whole params.
- Why: the instruction was to type every command whose request struct is simple and to keep json for genuinely complex objects; `handoff` is not one.
- Contradicts a requirement or design decision: no (D11 says "and similar" and "Param shapes come from each handler's request struct"; only its example list differs).
- Status: accepted
- Ruling: accepted. D11's rule is "param shapes come from each handler's request struct" and json only for complex objects; `WorktreeHandoffRequest` is flat (two optional ids plus the flattened `HandoffOptions { name: Option<String>, summary: bool }`), so typing it follows that rule and its example was wrong. `AddRequest.agent: MemberSpec` and `CreateScheduleControlRequest.trigger: ScheduleTrigger` are nested, and `SetDelegateModelRequest` has `model_id: RequiredNullable<String>` (must be present, may be null) and `reasoning_effort: OptionalNullable<…>` (absent, null or a value), which typed arguments cannot express. `model-info` with one `provider`/`model` and `remote attach-session --meta` (json for the `_meta` map) are typed per their structs and do not use whole params. No spec requirement names the json set (`The embedded QueryMT manifest covers untyped extension methods` asks for gated commands). design.md D11 now names `agents/add`, `session/setDelegateModel` and `schedules/create` and says `worktree/handoff` is typed; tasks.md 7.4 already records the set.

## DEV-14: `pipe` and `proxy` print and forward agent frames from the parsed value
- Ref: design.md D9 ("`proxy` and `pipe` forward the original text when it is already one line and re-serialize only when it is not"); tasks 8.1, 8.3
- Planned: an inbound frame that is already one line is forwarded as the agent wrote it.
- Implemented: `FrameStream` yields `Inbound::Frame(Value)`, so agent frames (and, for `proxy`, client frames) are re-serialized compactly from the parsed value: same value and key order (`preserve_order`), but number spelling and string escapes can differ. `pipe` sends the original text of each stdin line (it reads raw lines), so only the agent-to-stdout direction and `proxy` are affected.
- Why: keeping the original text needs a change to the `FrameStream` trait and to every transport and the trace wrapper; the specs only require the same value and key order, which the CLI contract already says is what "verbatim" means.
- Contradicts a requirement or design decision: yes, design D9 (no spec requirement)
- Status: resolved
- Ruling: resolved. The specs do not promise bytes: `qmacp-cli-contract / Verbatim output keeps value and key order` defines "verbatim" as the same value and key order and says qmacp SHALL NOT promise whitespace, number spelling or escapes, and the transports requirements for `pipe` and `proxy` use that definition. So only D9's sentence was broken, and it was cheap to follow: every transport already builds its items with `Inbound::parse(text)`, so no transport or the trace wrapper had to change. Review made `Inbound::Frame` carry the received text (`Frame { value, text }`); `bridge::frame_text` returns that text when it is one line and the compact re-serialization otherwise, and `pipe` (stdout) and `proxy` (both directions) use it. `serve`, the trace and the client peer use only the value. New test `one_line_frames_are_forwarded_as_received` (`tests/pipe.rs`) checks that `1.0`, `\u00e9` and the spacing survive `pipe` and `proxy` both ways; `pretty_printed_frame_is_printed_on_one_line` still passes. Second review confirmed the ruling: the transports requirements (`Pipe connects stdin and stdout to the agent verbatim`, `Proxy forwards frames between a client and the agent`) promise only "verbatim" as the CLI contract defines it and one stdout line per frame, so both the coder's re-serialization and the D9 pass-through meet the specs; D9 is the decision, and the code now follows it. The contract's "as compact JSON on one line" describes what qmacp writes when it serializes; a forwarded one-line frame keeps the agent's own spacing, which the same requirement's "whitespace … can differ" allows.

## DEV-15: `--permission ask` was checked on a pseudo-terminal, not by hand on a real terminal
- Ref: task 9.1 (`--permission ask` on a real terminal: one allowed and one cancelled request)
- Planned: a person answers the prompt on a real terminal.
- Implemented: the run has no physical terminal, so the same two cases ran on a pseudo-terminal created with Python's `pty` module: qmacp opened `/dev/tty`, printed the prompt, and got `1` (reply `selected` `yes`) and an empty line (reply `cancelled`), against `qmacp serve`. The automated tests of group 6 cover the policy, the prompt text and the no-terminal usage error.
- Why: no keyboard session is available to a coder run.
- Contradicts a requirement or design decision: no (task 9.1 only; no spec scenario requires a person)
- Status: accepted
- Ruling: accepted. qmacp cannot tell a pseudo-terminal from a console: it opens `/dev/tty` and reads a line either way, so the run exercised the same code path (terminal opened, prompt printed, `1` gives `selected yes`, an empty line gives `cancelled`), with the replies read from `--trace`. No spec requirement or design decision asks for a person at a keyboard; the policy, the prompt text and the no-terminal usage error are covered by the group 6 tests. tasks.md 9.1 records that the check ran on a pseudo-terminal.

## DEV-16: The non-QueryMT live check did not get a model answer to `prompt --new`
- Ref: task 9.1 (non-QueryMT agent: `caps --raw`, `prompt --new`, `listen --attach`, `pipe --init --rpc`)
- Planned: `prompt --new` against a locally installed non-QueryMT agent, run to its end.
- Implemented: OpenCode 2.4.4 (`opencode acp`) in an isolated `HOME`: `caps --raw`, `sessions`, `listen --attach` and `pipe --init --rpc` passed; `prompt --new` created the session and sent `session/prompt` (no `_querymt/*` failure), but the isolated `HOME` has no provider login, so the model call never finished and `timeout` stopped qmacp. The end of a prompt on a non-QueryMT agent with a real answer is not observed live. Recorded by the reviewer from the coder's 9.1 result; the coder wrote "NOT verified" there but did not list it as a deviation.
- Why: running a real model needs the user's provider credentials; both the coder and the reviewer kept to the isolated environment the task asks for and did not use the API keys present in the user's environment.
- Contradicts a requirement or design decision: no. The D10 behaviour (`Delivery::Auto` falls back to `session/prompt`, `prompt_returned` when `_querymt/session/runtimeState` is `-32601`) is covered by the automated scenario tests against `qmacp serve`, and the live run confirmed the part qmacp controls up to the agent's answer.
- Status: resolved
- Ruling: resolved. The gap was not a missing login: OpenCode 2.4.4 answers without one (its default free model). The second review ran the check to its end in an isolated environment (`env -i` with `HOME` and every `XDG_*` directory under `/tmp/rev9`): `qmacp --spawn 'opencode acp' --agent-stderr null prompt --new --cwd /tmp/rev9/w --timeout 90 'say hi'` printed `session` (`creationState: created`, then `delivery: prompt`), a `text` event with the model's greeting (`Hi!`), and `done` with `observationState: prompt_returned`, `stopReason: endTurn`, usage and `text`; exit 0, and no `opencode` process was left. The first attempt in that review was served by a stray `opencode serve --service` left at 14:51 by an earlier run under `HOME=/tmp/rv9` (not the user's); the review stopped it and repeated the check, with the same result. tasks.md 9.1 records the result.

