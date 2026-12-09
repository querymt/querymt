# Tasks

Notation:
- `P` means `-p qmt-apple-fm --no-default-features --features native`.
- Rust tests: `cargo nextest run P -E 'test(/<name>/)'`.
- Swift tests: `xcrun swift test --package-path crates/providers/apple-fm/swift --filter <Name>`. They need macOS with Xcode 26.
- Live tests are `#[ignore]`, return early unless `QMT_RUN_LIVE_APPLE_FM=1`, and run with `--run-ignored only` on an Apple silicon Mac with Apple Intelligence enabled and the model downloaded.

## 1. Feasibility spike

- [ ] 1.1 In a throwaway Swift test target (`swift/Tests/SpikeTests`), check the following against the installed Xcode 26 SDK and a Mac with Apple Intelligence:
  - (a) Can a `LanguageModelSession` be built from a `Transcript` holding `.instructions`, `.prompt`, `.response`, `.toolCalls` and `.toolOutput` entries created with public initializers?
  - (b) Does a tool that throws from `call(arguments:)` surface as `LanguageModelSession.ToolCallError` with the thrown error as `underlyingError`, before any later tool runs?
  - (c) Do `streamResponse` snapshots for `String` content hold cumulative text?
  - (d) Does the SDK expose the model's context size?

  Record the answers under design.md D4, D5 and Open Questions, and choose D4's transcript or tagged-text path. Verify: the spike tests pass or fail as recorded, and design.md states the chosen path. Delete the spike target afterwards.

## 2. Crate scaffolding, Swift build and FFI bridge

- [ ] 2.1 Create `crates/providers/apple-fm`:
  - `Cargo.toml` (`qmt-apple-fm`, `[package.metadata.qmt] type = "native"`, `[lints] workspace = true`, `crate-type = ["cdylib","rlib"]`, features `default = ["native"]`, `api = ["querymt"]`, `native = ["api"]`, `spotlight = []`; dependencies per design D3);
  - empty modules per D3.

  Keep it out of root `default-members`. Verify: `QMT_APPLE_FM_SKIP_SWIFT=1 cargo check P` passes on macOS and `cargo check P` passes on Linux.
- [ ] 2.2 Add the Swift package `swift/` (product `AppleFmShim`, static library, deployment target macOS 14) exporting `afm_shim_version`, `afm_availability`, `afm_free`, `afm_start`, `afm_cancel` and `afm_release` per D1 as stubs. Add `build.rs` per D2: skip off macOS/aarch64 or with `QMT_APPLE_FM_SKIP_SWIFT`; weak-link `FoundationModels` and `CoreSpotlight`; Swift runtime search paths and rpath; `cfg(apple_fm_shim)`; a clear build error when `spotlight` is enabled without the macOS 27 SDK. Verify: `cargo check P` on macOS builds the shim, and `nm -gU target/debug/libqmt_apple_fm.dylib | grep afm_` lists the six symbols.
- [ ] 2.3 Implement the bridge:
  - `ffi.rs`: extern declarations, `Handle` RAII calling `afm_cancel` then `afm_release` on drop, a `catch_unwind` trampoline that sends parsed events into an unbounded `futures` channel and frees `ctx` on the terminal event, and a shim version check;
  - `unavailable.rs`: the same API, always answering "needs macOS 26 or later on Apple silicon".

  Add tests that drive the trampoline with a fake C caller. Verify: `cargo nextest run P -E 'test(/trampoline_/)'` (`trampoline_frees_context_after_terminal`, `trampoline_ignores_events_after_terminal`, `trampoline_survives_malformed_json`).

## 3. Configuration, availability and factory

- [ ] 3.1 Implement the config with `deny_unknown_fields` and JsonSchema: `model`, `adapter_path`, `temperature`, `sampling`, `max_tokens`, `json_schema`, `wait_until_ready`, `wait_timeout_secs`, `spotlight { scopes, limit }`. `validate()` expands `~` and checks ranges, paths and combinations, with errors naming the key. Covers apple-foundation-models-provider:
  - Model defaults to system;
  - Unknown model rejected;
  - Missing adapter file rejected;
  - Adapter with content-tagging rejected;
  - Unknown provider key rejected;
  - Wait timeout out of range;
  - Top-p out of range rejected;
  - Both top-k and top-p rejected;
  - Negative temperature rejected;
  - Spotlight without a scope rejected;
  - Spotlight scope missing on disk;
  - Spotlight limit out of range.

  Verify: `cargo nextest run P -E 'test(/^config::/)'`, with tests named after the scenarios (for example `model_defaults_to_system` and `spotlight_limit_out_of_range`), plus default and accepted-value parse tests for every key.
- [ ] 3.2 Swift `afm_availability` per D7: port spottr's `status(of:)` and `describe(_:)`, load the adapter from `adapter_path`, report `spotlight`. Rust `from_config` and `list_models` per D7, with an availability source the tests can replace. Covers:
  - Provider creation fails on Linux;
  - No models listed when unavailable;
  - Apple Intelligence turned off;
  - Model downloading without waiting;
  - Ineligible device not waited for;
  - Spotlight on macOS 26.

  Verify: `cargo nextest run P -E 'test(/provider_creation_fails_on_linux|no_models_listed_when_unavailable|apple_intelligence_turned_off|model_downloading_without_waiting|ineligible_device_not_waited_for|spotlight_on_macos_26/)'`. `provider_creation_fails_on_linux` runs through the real `unavailable.rs` path in Linux CI.
- [ ] 3.3 Add live tests `models_listed_on_a_ready_mac` and `incompatible_adapter_rejected` (the second uses a corrupt `.fmadapter` fixture written to a temp dir). Covers Models listed on a ready Mac and Incompatible adapter rejected. Verify: `QMT_RUN_LIVE_APPLE_FM=1 cargo nextest run P --run-ignored only -E 'test(/models_listed_on_a_ready_mac|incompatible_adapter_rejected/)'` on a ready Mac.
- [ ] 3.4 Add the factory and exports per D10:
  - name `apple_fm`, `supports_custom_models = false`;
  - capabilities `streaming: true`, options `max_tokens` only;
  - `NotImplemented` for completion and embedding;
  - export through `querymt::export_native_plugin!` if `stabilize-native-plugin-abi` has landed, else the izwi-style exports.

  Covers the capability half of Reasoning effort ignored. Verify: `cargo nextest run P -E 'test(/capabilities_report_streaming_and_max_tokens_only|reasoning_effort_ignored/)'`.
- [ ] 3.5 Write `docs/docs/plugins/apple_fm.md`:
  - requirements (Apple silicon, macOS 26+, Xcode 26 to build, Apple Intelligence enabled);
  - on-device and offline behaviour, including the initial model download;
  - full config reference with TOML paths, types, defaults and limits;
  - availability errors and `wait_until_ready`;
  - the about-4K context limit and recommended uses.

  Add it to `docs/mkdocs.yml` nav. Verify: the page's example config parses in a test `docs_example_config_parses` (`cargo nextest run P -E 'test(/docs_example_config_parses/)'`).

## 4. History replay, generation options and non-streaming chat

- [ ] 4.1 Implement `request.rs` per D4:
  - map `ChatCall` plus config to the shim request JSON (instructions, turn list, final prompt, options);
  - reject media, empty histories, trailing assistant turns and orphan tool results;
  - omit reasoning items;
  - apply the per-request `max_tokens` override;
  - send no tools when `ChatCall.tools` is `None`.

  Covers Image input rejected, History ending with an assistant turn rejected, Orphan tool result rejected, Reasoning from another provider ignored, System messages become instructions (request shape), No tools offered when tools are disabled, and the request half of Per-request max tokens override. Verify: `cargo nextest run P -E 'test(/^request::/)'` with tests named after the scenarios.
- [ ] 4.2 In Swift, build the session per D4 (transcript or the fallback chosen in 1.1). Map `temperature`, `sampling` (greedy / top-k / top-p with seed) and `maximumResponseTokens` to `GenerationOptions`, then run `respond(to:)` in a cancellable `Task` that emits `done`/`error` events. Verify: Swift test `RequestDecodingTests` decodes Rust-produced fixture JSON (written by a Rust test `request_fixtures_are_current`) into the expected session inputs.
- [ ] 4.3 Implement `events.rs` per D8 for non-streaming `chat`: assemble `ChatOutput` and map errors, leaving `usage` unset. Swift maps `GenerationError` cases to event kinds. Covers Context window exceeded, Guardrail refusal is not an error, Rate limit is retryable, Unsupported language, No usage reported, and the Length half of Per-request max tokens override. Verify: `cargo nextest run P -E 'test(/context_window_exceeded|guardrail_refusal_is_not_an_error|rate_limit_is_retryable|unsupported_language|no_usage_reported|length_finish_maps_to_length/)'` and Swift `ErrorMappingTests`.
- [ ] 4.4 Add live tests covering Earlier turns inform the answer, Requests are independent, System messages become instructions, Greedy sampling is deterministic, Per-request max tokens override and Reasoning effort ignored (the latter as a successful request). Verify: `QMT_RUN_LIVE_APPLE_FM=1 cargo nextest run P --run-ignored only -E 'test(/live_/)'` with these tests named `live_<scenario>`.

## 5. Function tools and structured output

- [ ] 5.1 Implement `schema.rs` per D6: convert JSON Schema to the IR. Unsupported structural keywords fail naming the tool or `json_schema` and the keyword; validation-only keywords are dropped with a debug log; `[T,"null"]` and non-required properties become optional. Convert `json_schema.schema` at provider creation. Covers Unsupported schema keyword rejected, Validation-only keyword ignored, Optional property may be omitted (IR), Unsupported output schema rejected at creation and Schema-less format leaves output free. Verify: `cargo nextest run P -E 'test(/^schema::|unsupported_output_schema_rejected_at_creation|schema_less_format_leaves_output_free/)'`.
- [ ] 5.2 In Swift, map the IR to `DynamicGenerationSchema` / `GenerationSchema`. Add `ProxyTool` and `ProxyStop` per D5: the recorder keeps only the first call, ids are `call_` + UUID, `ToolCallError` is unwrapped into `tool_call` + `done(tool_calls)`, and text before the call is kept. Add structured output through `respond(to:schema:)` returning `jsonString`. Covers One tool call per turn (recorder). Verify: Swift tests `SchemaBuilderTests` (every IR node kind) and `ProxyRecorderTests.oneToolCallPerTurn`.
- [ ] 5.3 In Rust, assemble `FunctionCall` items with `ToolCalls`. Replay function calls and tool results as transcript tool entries, with the tool name taken from the matching call. Covers Model calls a tool (assembly from fake events) and the replay shape for Tool result continues the conversation. Verify: `cargo nextest run P -E 'test(/model_calls_a_tool|tool_result_replayed_with_call_name/)'`.
- [ ] 5.4 Add live tests covering Model calls a tool, Tool result continues the conversation, Optional property may be omitted and Response matches the requested schema. Verify: `QMT_RUN_LIVE_APPLE_FM=1 cargo nextest run P --run-ignored only -E 'test(/live_model_calls_a_tool|live_tool_result_continues_the_conversation|live_optional_property_may_be_omitted|live_response_matches_the_requested_schema/)'`.
- [ ] 5.5 Document tool calling (one call per turn, the agent runs tools), the supported schema subset with its rejected and ignored keywords, and `json_schema` in `docs/docs/plugins/apple_fm.md`. Verify: the documented keyword lists match the `schema::` test tables (reviewed in the PR).

## 6. Streaming, cancellation and waiting

- [ ] 6.1 In Swift, run `streamResponse` with a snapshot-to-delta differ per D8 (only the suffix past the common prefix, with a warning when a snapshot does not extend the prefix), emitting `delta` events and the same terminal events as 4.3/5.2. Verify: Swift `SnapshotDifferTests` (cumulative, non-prefix and empty snapshots).
- [ ] 6.2 In Rust, `chat_stream` maps events to `StreamChunk::Text`, `ToolUseStart{index:0}`, one `ToolUseInputDelta`, `ToolUseComplete` and exactly one `Done`. Covers Deltas reassemble the response and Streamed tool call. Verify: `cargo nextest run P -E 'test(/deltas_reassemble_the_response|streamed_tool_call/)'`.
- [ ] 6.3 Cancellation: dropping the stream or the `chat` future drops `Handle`, which calls `afm_cancel` and `afm_release`; Swift cancels the `Task` and emits `error(cancelled)`, mapped to `LLMError::Cancelled`. Covers Dropped stream stops generation. Verify: `cargo nextest run P -E 'test(/dropped_stream_stops_generation/)'` against a fake shim that counts cancel calls, plus a live test `live_dropped_stream_stops_generation`, run as in 4.4.
- [ ] 6.4 Waiting per D7: a request carrying `wait_timeout_secs` first polls availability every 2 s inside the cancellable task, with a polling interval and availability source that tests can replace. Covers Request waits for the model, Wait times out and Cancelled while waiting. Verify: Swift `ModelWaitTests` (`requestWaitsForTheModel`, `waitTimesOut`, `cancelledWhileWaiting`), plus Rust `cargo nextest run P -E 'test(/wait_timeout_maps_to_not_ready/)'`.
- [ ] 6.5 Document streaming behaviour and cancellation in `docs/docs/plugins/apple_fm.md`. Verify: reviewed in the PR together with 6.2's tests.

## 7. Spotlight search (feature `spotlight`)

- [ ] 7.1 Under `APPLE_FM_SPOTLIGHT` and `canImport(_CoreSpotlight_FoundationModels)`, port spottr's `AskRunner.runModel` Spotlight setup per D9: `FileSource` scopes and limit, `SpotlightSearchTool` next to the proxy tools, an ordered de-duplicated source collector, a 50 ms drain and `sources` on `done`. Verify: `cargo check P --features spotlight` on a macOS 27 SDK machine builds, and on an Xcode 26-only machine it fails with the documented build error.
- [ ] 7.2 In Rust, put non-empty `sources` into `ChatOutput.extensions["apple_fm.spotlight_sources"]` for `chat`; streaming ignores sources. Covers No sources without Spotlight, Streaming requests carry no sources, Spotlight alongside function tools (assembly) and Answer grounded in local files (assembly). Verify: `cargo nextest run P -E 'test(/no_sources_without_spotlight|streaming_requests_carry_no_sources|spotlight_alongside_function_tools|answer_grounded_in_local_files/)'`.
- [ ] 7.3 Add live tests on macOS 27 with `--features spotlight`. They use a temp directory of fixture files indexed by Spotlight and a sibling directory outside the scope. Covers Answer grounded in local files and Search confined to scopes. Verify: `QMT_RUN_LIVE_APPLE_FM=1 cargo nextest run P --features spotlight --run-ignored only -E 'test(/live_answer_grounded_in_local_files|live_search_confined_to_scopes/)'`.
- [ ] 7.4 Document the `spotlight` table, the macOS 27 requirement, `apple_fm.spotlight_sources` and the no-sources-when-streaming limitation. Verify: the docs example with `spotlight` parses in `docs_example_config_parses`.

## 8. CI, publishing and release notes

- [ ] 8.1 Extend `.github/workflows/test-providers-native.yml`:
  - an `apple-fm` path filter;
  - `test-apple-fm-linux` (ubuntu, `cargo llvm-cov nextest --package qmt-apple-fm --features native`, exercising the stub);
  - `test-apple-fm-macos` (macOS runner, Xcode 26 selected, Rust tests plus `xcrun swift test`).

  Verify: `actionlint` passes and a `workflow_dispatch` run is green on both jobs.
- [ ] 8.2 Add a load check for Plugin loads on older macOS: an integration test `plugin_loads_on_older_macos` that loads the built dylib through the querymt native plugin loader and asserts an empty model list and the "macOS 26 or later" creation error when the OS is older than 26. It runs in a `macos-15` job of 8.1. Verify: that job is green.
- [ ] 8.3 Add `.github/workflows/publish-apple-fm.yml`, modelled on `publish-izwi.yml`: darwin/arm64 only (`aarch64-apple-darwin`), `feature_tag: default`, through `.github/actions/native-publish`. A `spotlight` matrix entry is commented out until runners ship the macOS 27 SDK. Confirm `publish-providers.yml` skips the crate by running its `[package.metadata.qmt]` detection snippet locally on `crates/providers/apple-fm/Cargo.toml` (it must print `native`). Verify: `actionlint` passes and the snippet output is recorded in the PR.
- [ ] 8.4 Add a CHANGELOG "Unreleased" entry announcing the `apple_fm` provider (additive; requirements; Spotlight optional). Verify: present in `CHANGELOG.md`.
- [ ] 8.5 Manual background check: run `qmtcode` as a background daemon with an `apple_fm` provider for at least 10 consecutive requests. Confirm whether `rateLimited` occurs and that it surfaces as a retryable rate-limit error, and record the outcome in `docs/docs/plugins/apple_fm.md`. Verify: the docs note states the observed behaviour.

## 9. Integration checks

- [ ] 9.1 For `qmt-apple-fm` on macOS: `cargo check P`, `cargo nextest run P`, `cargo fmt -p qmt-apple-fm -- --check`, `cargo clippy -p qmt-apple-fm --no-default-features --features native --all-targets -- -D warnings`; on Linux the same with the stub. Verify: all pass.
- [ ] 9.2 Confirm no downstream packages: `cargo tree -i qmt-apple-fm --workspace --depth 1` lists none, and `querymt` is unchanged (`git diff --stat crates/querymt` is empty). Verify: outputs recorded in the PR.
- [ ] 9.3 Run `openspec validate add-apple-foundation-models-provider --strict`. Verify: reports valid.

## Workflow follow-up

- Run the full live suite (`QMT_RUN_LIVE_APPLE_FM=1 … --run-ignored only`) on a ready Mac before archiving.
- Archive the change after review; the `apple-foundation-models-provider` spec becomes a main spec.
