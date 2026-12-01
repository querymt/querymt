# Tasks

Commands used below:
- `QM` = `cargo nextest run -p querymt --all-features`
- `FX` = `cargo nextest run -p querymt-native-plugin-fixture --features bench-support`
- `RT` = `cargo t-runtime` (nextest for `querymt-agent-runtime` with its CI features)
- `AGT` = `cargo t-agent` (nextest for `querymt-agent` with its CI features; no `QMT_UI_DIST` needed)
- `BENCH` = `cargo bench -p querymt-native-plugin-fixture --features bench-support --bench native_abi`

All new code follows design §10 (code rules). Each group's clippy run is what enforces the `unsafe` documentation lints.

## 1. Dependencies, features and ABI constants

- [x] 1.1 In `crates/querymt/Cargo.toml`:
  - add `serde_bytes = "0.11"` (crate-local, always on);
  - add `rmp-serde = "1.3"` (optional);
  - add `rmp-serde` to the `native` feature;
  - add a new feature `native-plugin = ["tokio", "dep:rmp-serde"]` (`tokio`, not `dep:tokio`: other features name the optional dependency that way, DEV-1).

  Verify with `cargo check -p querymt --all-features`, `cargo check -p querymt --no-default-features --features native-plugin` and `cargo build -p qmt-anthropic --release --target wasm32-wasip1`.
- [x] 1.2 In `crates/querymt/src/plugin/mod.rs`, replace `NATIVE_PLUGIN_API` with `pub const NATIVE_PLUGIN_ABI: u32 = 3;` and add the empty modules `native_abi` (`cfg(any(feature = "native", feature = "native-plugin"))`) and `native_export` (`cfg(feature = "native-plugin")`). Verify with `cargo check -p querymt --all-features`; failures in the three native providers are expected until group 7.
- [x] 1.3 Add the workspace member `crates/native-plugin-fixture`:
  - package `querymt-native-plugin-fixture`, `publish = false`, `crate-type = ["cdylib", "rlib"]`;
  - feature `bench-support`;
  - dev-dependency `criterion = { version = "0.8", features = ["async_tokio"] }`;
  - `build.rs` records `FIXTURE_RUSTC` (from `rustc -V`), `FIXTURE_OPT_LEVEL` and `FIXTURE_RANDOMIZED_LAYOUT`.

  Verify with `cargo check -p querymt-native-plugin-fixture --all-targets --features bench-support`.
- [x] 1.4 Run `cargo hakari generate` and `cargo hakari manage-deps --yes` for the new crate and dependencies. Verify with `cargo hakari generate --diff`, `cargo hakari manage-deps --dry-run` and `cargo hakari verify`, the three commands of the `hakari` job in `.github/workflows/lint.yml`.

## 2. Wire payloads

- [x] 2.1 Add `#[serde(with = "serde_bytes")]` to `MediaSource::Inline::data` (`chat/output.rs`), `SttRequest::audio`, `TtsResponse::audio` and `VoiceConfig::Clone::reference_audio`. Add the tests:
  - `inline_media_bytes_keep_json_shape`: the JSON form of all four fields is unchanged.
  - `binary_fields_encode_as_msgpack_bin`: each field is written as MessagePack `bin`.
  - `tagged_enum_bytes_round_trip_through_msgpack`: `MediaSource::Inline` and `VoiceConfig::Clone` round-trip through MessagePack, and also decode from the JSON number-array form.

  Covers native-plugin-abi / Binary audio crosses the interface unchanged and native-plugin-abi / Inline media and cloned-voice audio cross the interface unchanged (encoding part). Add the mesh-wire **BREAKING** entry under "Unreleased" in `CHANGELOG.md`. Verify with `QM -E 'test(/inline_media_bytes|binary_fields_encode|tagged_enum_bytes/)'`, then `cargo nextest run -p querymt-remote --all-features -E 'test(/provider_protocol/)'`.
- [x] 2.2 In `plugin/native_abi.rs`, add:
  - the `#[repr(C)]` types `QmtBytes` (with `as_slice`), `QmtSink`, `QmtHost` and `QmtNativePlugin` (including `resume` and `set_max_log_level`), with `const` size assertions;
  - the newtypes `CallId` and `ProviderHandle`, and the enums `NativeOp`, `CallStatus` and `EmitControl` with `TryFrom<u32>`;
  - the payload types `ChatRequestRef`/`ChatRequestOwned`, `OpenResult` (with `output_provenance`), `Describe` and `StreamItem`;
  - the `encode`/`decode` helpers over `rmp_serde` with named fields, including an `encode_into(&mut Vec<u8>, …)` form that reuses a buffer.

  Add the following tests, and check `testdata/native_wire_v3.txt` in:
  - `native_wire_encoding_snapshot`: a fixed set of requests, structured outputs, chunks and errors matches the checked-in hex;
  - `native_payload_decode_failure_names_abi`;
  - `error_payloads_round_trip_through_native_encoding`, covering native-plugin-abi / Rate-limit error keeps its retry delay (encoding part);
  - `unknown_codes_are_rejected_not_transmuted`: `TryFrom<u32>` fails for an out-of-range op, status and `emit` code;
  - `null_bytes_with_zero_length_are_an_empty_slice`.

  Verify with `QM -E 'test(/native_wire|native_payload|error_payloads_round_trip_through_native|unknown_codes|null_bytes/)'`.
- [x] 2.3 Run `cargo fmt -p querymt -- --check` and `cargo clippy -p querymt --all-targets --all-features -- -D warnings`.

## 3. Plugin shim (`export_native_plugin!`)

- [x] 3.1 Implement `plugin/native_export.rs` as design §3 describes:
  - the per-library tokio runtime, created in `init`, with `min(available_parallelism, 4)` workers and the `worker_threads = N` macro argument (a current-thread runtime under `cfg(miri)`);
  - the forwarding `log::Log` (borrowed bytes, reused thread-local message buffer) and `set_max_log_level`; this replaces `plugin_log.rs`;
  - the provider handle registry, with `OPEN` via `spawn_blocking` and `close` handing the provider to `spawn_blocking(drop)`;
  - `call`: synchronous decode, `CallControl` inserted before the spawn, the `select!` between cancel and the `catch_unwind`ed work, one exit that calls `done`, and the `DoneGuard` backstop;
  - `cancel`, `resume`, and `emit == 1` as cancel, `emit == 2` as wait-for-resume;
  - `catch_unwind` around every `extern "C"` entry point;
  - poison-tolerant locks, held only for map operations;
  - the `export_native_plugin!` macro, with its helpers in `#[doc(hidden)] pub mod __private`.

  Add unit test `default_worker_count_is_capped_at_four` for the worker-count computation (1, 4 and 16 CPUs, and an explicit override). So that the plugin-only feature set builds every target, the `querymt` examples get `required-features = ["dynamic-plugins"]` and the tests that need `plugin_host` are gated on it (DEV-2). Verify with `cargo check -p querymt --no-default-features --features native-plugin` and `cargo nextest run -p querymt --no-default-features --features native-plugin -E 'test(/default_worker_count/)'`.
- [x] 3.2 Run `cargo fmt -p querymt -- --check` and `cargo clippy -p querymt --all-targets --no-default-features --features native-plugin -- -D warnings`.

## 4. Fixture, in-process paths and codec benchmark

This group makes the benchmark runnable before the host loader exists, so serialization cost is known first.

- [x] 4.1 Implement `FixtureFactory` in `crates/native-plugin-fixture/src/lib.rs`, with the request-driven behaviors, the `stats` counters and the config keys from design §9. Export it through `export_native_plugin!` and statically through `create_factory()`. Verify with `cargo build -p querymt-native-plugin-fixture` and with `nm -gU` (or `dumpbin /exports`) showing `querymt_native_plugin_abi` and `querymt_native_plugin`.
- [x] 4.2 Implement `crates/native-plugin-fixture/src/bench_support.rs`:
  - the case table with the groups, case names and sizes from the `native-plugin-benchmarks` spec;
  - payload builders (text, binary, histories of 10, 100 and 1000 messages with tool calls and results);
  - `CodecOnlyProvider`, which wraps the in-process provider and encodes and decodes every request, result and chunk with the `native_abi` helpers;
  - `run_case_once(case, path)` and `check_paths_equal(case, paths)`.

  Add test `codec_only_path_returns_in_process_results` in `tests/bench_cases.rs`: every case returns equal results on `in_process` and `codec_only`. Verify with `FX -E 'test(/codec_only_path_returns/)'`.
- [x] 4.3 Add `benches/native_abi.rs` (criterion, `harness = false`, `[[bench]] name = "native_abi"`, `required-features = ["bench-support"]`) with:
  - the `in_process` and `codec_only` paths for every group, IDs in the form `<group>/<path>/<case>`;
  - the `codec` group (`msgpack` and `json`, the JSON side with base64 for binary data);
  - `black_box` on inputs and results, payloads built outside the timed closure, `Throughput::Elements`/`Bytes`, and reduced sample sizes for the large cases.

  Add test `formats_are_reported_side_by_side` in `tests/bench_cases.rs`, covering native-plugin-benchmarks / Formats are reported side by side (the case list yields the four IDs per payload). Verify with `FX -E 'test(/formats_are_reported/)'` and `BENCH -- --test`.
- [x] 4.4 Run `cargo fmt -p querymt-native-plugin-fixture -- --check` and `cargo clippy -p querymt-native-plugin-fixture --all-targets --features bench-support -- -D warnings`.

## 5. Host loader and proxies

- [x] 5.1 Rewrite `plugin/host/native.rs` as design §4 describes:
  - the `NativeLibraries` leaked registry and handshake (ABI check, size check, `init` once), and `LoadedLibrary::from_table`;
  - `NativeLoadError` (`thiserror`), with messages that recognize the old interface by probing its symbols;
  - the configured `plugin_api` check;
  - `NativeFactoryProxy`, which caches `DESCRIBE` and blocks on a sync receiver in `from_config`;
  - `NativeProviderProxy`, answering `tools`, `capabilities` and `output_provenance` from `OpenResult`, with `close` on drop;
  - the process-global call ID counter;
  - `CallState<T>` with the generic `emit`/`done` trampolines that decode in the callback, wrapped in `catch_unwind`;
  - the bounded `StreamQueue` (pause at 1024, `resume` at 256), reporting a missing terminal chunk;
  - `cancel` on drop of a pending call or stream;
  - the host log callback wrapped in `catch_unwind`, and `set_plugin_max_log_level`.

  Verify with `cargo check -p querymt --all-features`.
- [x] 5.2 Rewrite the unit tests in `plugin/host/native.rs`, which compile one-line `rustc` fixtures, so they cover:
  - native-plugin-abi / Plugin reports a different ABI version (`plugin_reports_a_different_abi_version`);
  - native-plugin-abi / Library built for the previous native interface is rejected (`library_built_for_the_previous_native_interface_is_rejected`);
  - native-plugin-abi / Configured ABI differs from the host ABI (`configured_abi_differs_from_the_host_abi`);
  - added in review: `a_table_shorter_than_the_host_table_is_rejected` (the size is read before a reference to the table is formed).

  Verify with `QM -E 'test(/plugin_reports_a_different_abi|previous_native_interface|configured_abi_differs/)'`.
- [x] 5.3 Add table-level tests in `plugin/host/native.rs`, driving a minimal factory exported with the macro inside the test module through `LoadedLibrary::from_table`:
  - `native_table_done_inside_call_is_delivered`: an undecodable request ends the call with a plugin error naming ABI 3;
  - `native_table_unknown_operation_is_not_implemented`;
  - `native_table_cancel_before_start_ends_cancelled`;
  - `native_table_resume_for_unknown_call_is_ignored`;
  - `native_table_chat_and_stream_round_trip`;
  - added in review: `panic_while_opening_a_provider_is_reported` (a panic outside the provider's future is reported as a panic, not a cancellation) and `opening_a_provider_inside_an_executor_does_not_panic` (`from_config` waits without entering an executor).

  These are the tests Miri runs in 10.2 (the filter matches the `native_table_tests` module). Verify with `QM -E 'test(/native_table_/)'`.
- [x] 5.4 Add `crates/native-plugin-fixture/tests/support/mod.rs` with `fixture_library()` (honoring `QMT_NATIVE_FIXTURE_PATH`, adding `--release` when the caller is optimized). In `tests/native_abi.rs`, add one test per scenario, loading through `PluginRegistry` and `NativeLoader`:
  - native-plugin-abi / Plugin built for the host ABI loads (`plugin_built_for_the_host_abi_loads`);
  - native-plugin-abi / Configured ABI equals the host ABI (`configured_abi_equals_the_host_abi`);
  - native-plugin-abi / Provider is created from a valid config (`provider_is_created_from_a_valid_config`);
  - native-plugin-abi / Plugin rejects a provider config (`plugin_rejects_a_provider_config`);
  - native-plugin-abi / Locked entry with a different factory name (`locked_entry_with_a_different_factory_name`);
  - native-plugin-abi / Chat result matches the in-process provider (`chat_result_matches_the_in_process_provider`);
  - native-plugin-abi / Binary audio crosses the interface unchanged (`binary_audio_crosses_the_interface_unchanged`: the transcription's `<len>:<checksum>` equals the host's for the request audio, and `audio:N` speech bytes compare equal, DEV-3);
  - native-plugin-abi / Inline media and cloned-voice audio cross the interface unchanged (`inline_media_and_cloned_voice_audio_cross_the_interface_unchanged`);
  - native-plugin-abi / Operation not implemented by the plugin (`operation_not_implemented_by_the_plugin`);
  - native-plugin-abi / Output provenance is reported (`output_provenance_is_reported`, with and without the `provenance` config key);
  - chat-output-roundtrip / Structured output through a native plugin (`structured_output_through_a_native_plugin`).

  Verify with `FX -E 'test(/host_abi_loads|configured_abi_equals|valid_config|rejects_a_provider_config|different_factory_name|in_process_provider|binary_audio|inline_media_and_cloned|not_implemented_by|output_provenance|structured_output_through/)'`.
- [x] 5.5 Add stream, cancellation, flow-control, error and runtime tests to `tests/native_abi.rs`:
  - native-plugin-abi / Stream delivers chunks in order (`stream_delivers_chunks_in_order`);
  - native-plugin-abi / Dropping a stream stops plugin generation (`dropping_a_stream_stops_plugin_generation`; `stats` shows the cancellation);
  - native-plugin-abi / Dropping an in-flight call cancels it (`dropping_an_in_flight_call_cancels_it`);
  - native-plugin-abi / Slow plugin call does not block the host executor (`slow_plugin_call_does_not_block_the_host_executor`, on a `current_thread` runtime);
  - native-plugin-abi / Dropped calls leave no bookkeeping behind (`dropped_calls_leave_no_bookkeeping_behind`: 10 000 calls and streams dropped at varying points, then `stats` shows no call in flight);
  - native-plugin-abi / Slow consumer pauses the plugin stream (`slow_consumer_pauses_the_plugin_stream`: `stats` shows at most 1024 chunks produced before the host reads, then all 100 000 arrive in order);
  - native-plugin-abi / Paused stream is cancelled (`paused_stream_is_cancelled`);
  - native-plugin-abi / Rate-limit error keeps its retry delay (`rate_limit_error_keeps_its_retry_delay`);
  - native-plugin-abi / Panicking chat call (`panicking_chat_call`);
  - native-plugin-abi / Panic while streaming (`panic_while_streaming`);
  - native-plugin-abi / Provider spawns async tasks (`provider_spawns_async_tasks`, called from a tokio task and from `std::thread`);
  - native-plugin-abi / Plugin runtime worker count is capped (`plugin_runtime_worker_count_is_capped`: `stats` reports `min(4, available_parallelism)`).

  Verify with `FX -E 'test(/chunks_in_order|stops_plugin_generation|in_flight_call|block_the_host_executor|no_bookkeeping|pauses_the_plugin_stream|paused_stream_is_cancelled|retry_delay|panicking_chat|panic_while_streaming|spawns_async_tasks|worker_count_is_capped/)'`.
- [x] 5.6 Add logging and lifetime tests to `tests/native_abi.rs`:
  - native-plugin-abi / Plugin warning appears in host logs (`plugin_warning_appears_in_host_logs`, with a capturing `log::Log`);
  - native-plugin-abi / Records above the host level are not forwarded (`records_above_the_host_level_are_not_forwarded`);
  - native-plugin-abi / Host raises the plugin log level after load (`host_raises_the_plugin_log_level_after_load`, through `set_plugin_max_log_level`);
  - native-plugin-abi / Host logger panics on a plugin record (`host_logger_panics_on_a_plugin_record`: the host logger panics for one target; the call that logged still returns its result);
  - native-plugin-abi / Provider outlives its factory (`provider_outlives_its_factory`);
  - native-plugin-abi / Same library configured twice (`same_library_configured_twice`; `stats` shows one `init`);
  - native-plugin-abi / Dropping a provider does not block the host thread (`dropping_a_provider_does_not_block_the_host_thread`: `slow_drop_ms = 2000` on a `current_thread` runtime; `stats` on a second provider later shows the release);
  - native-plugin-abi / Stream outlives its dropped provider (`stream_outlives_its_dropped_provider`).

  Verify with `FX -E 'test(/host_logs|above_the_host_level|log_level_after_load|host_logger_panics|outlives_its_factory|configured_twice|does_not_block_the_host_thread|outlives_its_dropped_provider/)'`.
- [x] 5.7 Add the two ignored tests that need `QMT_NATIVE_FIXTURE_PATH`. Each runs a chat, a stream, an error and a log through the plugin:
  - `plugin_built_with_a_different_compiler_release`, covering native-plugin-abi / Plugin built with a different compiler release. It asserts that the plugin's `FIXTURE_RUSTC` differs from the test binary's.
  - `plugin_built_with_randomized_type_layout`, covering native-plugin-abi / Plugin built with randomized type layout. It asserts the plugin's `FIXTURE_RANDOMIZED_LAYOUT`.

  Verify locally with (the test targets require `bench-support`, and the beta build gets its own target directory so it does not replace the stable plugin in `target/release`, DEV-10):

  ```
  cargo +beta build -p querymt-native-plugin-fixture --release --target-dir target/beta
  QMT_NATIVE_FIXTURE_PATH=<artifact> cargo +stable nextest run -p querymt-native-plugin-fixture --features bench-support --run-ignored only -E 'test(/different_compiler_release/)'
  RUSTFLAGS=-Zrandomize-layout cargo +nightly build -p querymt-native-plugin-fixture --release --target-dir target/randomized
  QMT_NATIVE_FIXTURE_PATH=<artifact> cargo +stable nextest run -p querymt-native-plugin-fixture --features bench-support --run-ignored only -E 'test(/randomized_type_layout/)'
  ```

  CI runs both in 10.1 (the extended workflow).
- [x] 5.8 Run `cargo fmt -p querymt -p querymt-native-plugin-fixture -- --check`, `cargo clippy -p querymt --all-targets --all-features -- -D warnings` and `cargo clippy -p querymt-native-plugin-fixture --all-targets --features bench-support -- -D warnings`.

## 6. Benchmark through the native interface

- [x] 6.1 Add the `native` path to `benches/native_abi.rs` for every group outside `codec`, and make each case call `check_paths_equal` on all three paths before timing. Make the benchmark stop with an error when `stats` reports `FIXTURE_OPT_LEVEL` 0. Verify with `BENCH -- --test`.
- [x] 6.2 Add tests in `tests/bench_cases.rs`:
  - native-plugin-benchmarks / Benchmark runs offline without models (`benchmark_runs_offline_without_models`: every case runs once on all three paths using only the fixture, with no model, network or GPU code);
  - native-plugin-benchmarks / Paths are reported side by side (`paths_are_reported_side_by_side`: every case outside `codec` yields exactly the three IDs);
  - native-plugin-benchmarks / Paths return identical results (`paths_return_identical_results`: a deliberately mismatched result makes `check_paths_equal` fail, naming the case and the path);
  - native-plugin-benchmarks / Unoptimized plugin is refused (`unoptimized_plugin_is_refused`: the guard returns an error naming the plugin file and the build command for opt-level 0, and passes for 3);
  - native-plugin-benchmarks / Latency of a small chat call (`latency_of_a_small_chat_call`);
  - native-plugin-benchmarks / Latency to the first stream chunk (`latency_to_the_first_stream_chunk`: the timed future resolves after the first chunk, and the plugin's call then ends; DEV-12);
  - native-plugin-benchmarks / Latency of creating and dropping a provider (`latency_of_creating_and_dropping_a_provider`);
  - native-plugin-benchmarks / Round trip with a long history (`round_trip_with_a_long_history`: the plugin receives all 1000 messages unchanged);
  - native-plugin-benchmarks / Host thread time for a long history (`host_thread_time_for_a_long_history`: the `call_return` measurement runs on all three paths and each call still completes with `ack:1000:`; DEV-12);
  - native-plugin-benchmarks / Throughput of a long stream (`throughput_of_a_long_stream`: 100 000 chunks received on all paths);
  - native-plugin-benchmarks / Throughput of a stream of large chunks (`throughput_of_a_stream_of_large_chunks`: 10 000 chunks of 1 KiB received unchanged);
  - native-plugin-benchmarks / Throughput of sixteen concurrent streams (`throughput_of_sixteen_concurrent_streams`: 160 000 chunks in total);
  - native-plugin-benchmarks / Throughput of sixty-four concurrent calls (`throughput_of_sixty_four_concurrent_calls`: 64 results received);
  - native-plugin-benchmarks / Bandwidth of a large binary request (`bandwidth_of_a_large_binary_request`: the plugin receives the 16 MiB unchanged);
  - native-plugin-benchmarks / Bandwidth of a large text response (`bandwidth_of_a_large_text_response`: the host receives the 16 MiB unchanged).

  Verify with `FX -E 'test(/offline_without_models|side_by_side|identical_results|unoptimized_plugin|latency_of|latency_to|round_trip_with|host_thread_time|throughput_of|bandwidth_of/)'`.
- [x] 6.3 Add `examples/native_abi_report.rs` (`required-features = ["bench-support"]`) and the percentile and table rendering in `bench_support.rs`. Add test `report_prints_tail_latency_and_bandwidth` in `tests/bench_cases.rs`, covering native-plugin-benchmarks / Report prints tail latency and bandwidth: rendering fixed samples yields one row per case with the three paths, p50/p90/p99/max for latency rows and MiB/s for bandwidth rows. Document both commands in `docs/docs/plugins/development.md`. Verify with `FX -E 'test(/report_prints_tail/)'` and by running `cargo run --release -p querymt-native-plugin-fixture --features bench-support --example native_abi_report`.
- [x] 6.4 Run the full benchmark (`BENCH`) and the report once on one machine. Record in design.md ("Benchmark-driven decisions"): the machine, the report tables, and for each of the four optimizations the measured value and the outcome under its rule. Implement each optimization whose rule applies, re-run its deciding case, and record the before and after numbers; update `testdata/native_wire_v3.txt` if chunk batching is added. Verify that design.md contains the tables and four recorded outcomes, and that `FX` and `QM -E 'test(/native_wire/)'` pass after any optimization.
- [x] 6.5 Run `cargo fmt -p querymt-native-plugin-fixture -- --check` and `cargo clippy -p querymt-native-plugin-fixture --all-targets --features bench-support -- -D warnings`.

## 7. Migrate providers and remove the old surface

- [x] 7.1 In `crates/providers/{llama-cpp,mrs,izwi}`:
  - replace the hand-written exports with `querymt::export_native_plugin!(…)`;
  - remove `plugin_init_logging`;
  - make each `native` feature enable `querymt/native-plugin`.

  Verify with `cargo check -p qmt-<name> --no-default-features --features native` for each provider, the `nm` export check from 4.1 on `cargo build -p qmt-llama-cpp --release`, and `cargo clippy -p qmt-<name> --all-targets --no-default-features --features native -- -D warnings`. mrs tests are not run because they download models.
- [x] 7.2 Remove the `plugin_http_factory` exports from the 14 HTTP provider crates (alibaba, anthropic, codex, deepseek, google, groq, kimi-code, mistral, moonshot, ollama, openai, openrouter, xai, zai). Verify with `cargo check -p qmt-<name> --no-default-features --features native` and `cargo build -p qmt-<name> --release --target wasm32-wasip1` for each, and with `cargo nextest run -p qmt-openai --no-default-features --features native` (statically linked tests still pass).
- [x] 7.3 Delete from `querymt::plugin`: `FactoryCtor`, `HTTPFactoryCtor`, `LogCallbackFn`, `PluginInitLoggingFn`, the `plugin_log` module, `NativeFactoryWrapper` and `NATIVE_PLUGIN_API`. Verify that `rg 'plugin_http_factory|plugin_init_logging|querymt_plugin_api|NATIVE_PLUGIN_API|FactoryCtor' crates docs` returns only the old-interface probe and its test in `plugin/host/native.rs`, then run `cargo check -p querymt --all-features`.
- [x] 7.4 Rewrite the native sections of `docs/docs/plugins/interface_spec.md` and `docs/docs/plugins/development.md` around `export_native_plugin!`:
  - the ABI 3 rule;
  - `panic = "unwind"` is required;
  - the runtime's worker cap and the `worker_threads` argument;
  - streams are flow-controlled;
  - HTTP providers are Wasm or statically linked.

  Add the native-interface and HTTP-native removal entries under "Unreleased" in `CHANGELOG.md`, marked **BREAKING**. Verify with `mkdocs build --strict` from `docs/`.

## 8. Host ABI pre-check and plugin cache

- [x] 8.1 In `oci.rs`, add (design §7):
  - `check_native_manifest_abi` and the `AbiMismatch` error, which carries the reference, the artifact's ABI or its absence, the host's ABI and the release tag for the host's version (the host version is a parameter of the function that builds the tag);
  - `store_pulled_artifact(…, fetch)`: check, download through the `fetch` closure, store the file, then write the cache metadata;
  - `artifact_from_cache_or_registry(…, load_cached, pull)`: chooses between the cached artifact and a fresh pull.

  Call them from `pull_and_extract`: the cache choice before the cache-hit path, and the store step in place of the inline download and persist code. Tests (a closure that must not run panics if called):
  - plugin-artifact-distribution / Artifact built for another ABI (`artifact_built_for_another_abi`);
  - plugin-artifact-distribution / Native artifact without an ABI annotation (`native_artifact_without_an_abi_annotation`);
  - plugin-artifact-distribution / Release host on the stable alias after an ABI bump (`release_host_on_the_stable_alias_after_an_abi_bump`: for host version `0.6.0` the error names `ghcr.io/querymt/llama-cpp:0.6.0-metal`; a second case without a feature annotation names `ghcr.io/querymt/llama-cpp:0.6.0`; both messages mention updating the host);
  - plugin-artifact-distribution / Cached artifact from an older host (`cached_artifact_from_an_older_host`: the pull closure fails; the error names the cached ABI 2 and the host ABI 3, and the cached artifact is not returned);
  - plugin-artifact-distribution / Stale cached artifact is replaced when the registry is reachable (`stale_cached_artifact_is_replaced_when_the_registry_is_reachable`: the pull closure returns an ABI 3 artifact, which is the result; the cache closure never runs);
  - plugin-artifact-distribution / Failed update keeps the cached plugin (`failed_update_keeps_the_cached_plugin`: a cache entry for ABI 3 in a temp directory; the store step with an ABI 4 manifest fails; the metadata file is byte-identical and `load_from_cache` still returns the ABI 3 file);
  - plugin-artifact-distribution / Update whose download fails keeps the cached plugin (`update_whose_download_fails_keeps_the_cached_plugin`: the same setup with a `fetch` closure that fails).

  Update `test_load_from_cache_native` with an ABI 3 annotation. Verify with `QM -E 'test(/another_abi|without_an_abi_annotation|stable_alias_after|older_host|stale_cached_artifact|keeps_the_cached_plugin|load_from_cache/)'`.
- [x] 8.2 Add tests for native-plugin-abi / Configured ABI is not an unsigned integer (`configured_abi_is_not_an_unsigned_integer`), covering `-1` and `"3"`:
  - in `crates/querymt/src/plugin/host/config.rs`, for `[[providers]] plugin_api`;
  - in `crates/agent-runtime/src/profile_host.rs`, for `[profile.providers.<name>] plugin_api` (`ProfileProviderRequirement`).

  Verify with `QM -E 'test(/configured_abi_is_not/)'` and `RT -E 'test(/configured_abi_is_not/)'`.
- [x] 8.3 In `docs/docs/plugins/configuration.md` and `docs/docs/plugins/oci_plugins.md`, document:
  - `plugin_api` (type, default, allowed value 3, error on mismatch);
  - the ABI check before download, the mismatch error and the tag it tells the user to pin;
  - that a cached artifact for another ABI is pulled again, and that a failed update keeps the cached plugin.

  Verify with `mkdocs build --strict` from `docs/`.
- [x] 8.4 Run `cargo fmt -p querymt -p querymt-agent-runtime -- --check`, `cargo clippy -p querymt --all-targets --all-features -- -D warnings` and `cargo cl-runtime`.

## 9. Publishing: tags and annotations

- [x] 9.1 Add the scripts `scripts/release/plugin-tags.sh` (including `--check-release-ref`) and `native-plugin-abi.sh`, with cases in `scripts/release/test-release-scripts.sh`:
  - plugin-artifact-distribution / Native release build tags (`native_release_build_tags`);
  - plugin-artifact-distribution / Wasm release build tags (`wasm_release_build_tags`);
  - plugin-artifact-distribution / Release tag does not match the crate version (`release_tag_does_not_match_the_crate_version`);
  - plugin-artifact-distribution / Main build after a release (`main_build_after_a_release`: the `main` channel lists the `-dev.<sha7>` tags and `latest*`, and no plain version or `stable*` tag);
  - plugin-artifact-distribution / Main build before its version is released (`main_build_before_its_version_is_released`: the `main` channel output is the same whether or not a release exists);
  - plugin-artifact-distribution / Wasm main build tags (`wasm_main_build_tags`);
  - plugin-artifact-distribution / No unversioned per-platform tag (`no_unversioned_per_platform_tag`: no channel and kind yields `<os>-<arch>-<feature>` without a version);
  - plugin-artifact-distribution / Annotations match the built library (`annotations_match_the_built_library`: `native-plugin-abi.sh` prints 3 for the real `plugin/mod.rs` and fails on a file without the constant).

  Verify with `scripts/release/test-release-scripts.sh`.
- [x] 9.2 Rewire `.github/actions/native-publish/action.yml`, `.github/workflows/native-create-manifests.yml` (index creation, signing, validation, plus a final `cosign verify` of every listed tag) and `.github/workflows/publish-providers.yml` (Wasm push and signing; the provider index step stays as it is) to `plugin-tags.sh`. Add the annotations `mt.query.plugin.api=$(native-plugin-abi.sh)` and `mt.query.plugin.revision=${GITHUB_SHA}`. Add a test-release-scripts case, `workflows_take_tags_from_the_script`, that fails if one of the three files still builds a tag from the crate version itself or pushes the unversioned per-platform tag. Verify with `scripts/release/test-release-scripts.sh`. plugin-artifact-distribution / Development tags are signed is verified by the `cosign verify` step on the first `main` run after merge; record the run URL in the PR.
- [x] 9.3 Update `docs/docs/core/available-providers.md` and `docs/docs/core/providers.md`:
  - the channel text: `stable*` is the newest release and the recommendation for release hosts; `latest*` is the newest `main` build, for nightly hosts; `<version>*` names one release for good; `<version>-dev.<sha7>*` names one `main` commit;
  - how to pin a release (`:0.6.0-metal`);
  - the recipes, which use `latest*` today, switch to `stable*`, and so does `providers.example.toml`.

  Add the entries to `CHANGELOG.md`: version tags are written by releases only, and the unversioned per-platform tags are retired (**BREAKING**). Add test `providers_example_config_parses`, which loads `providers.example.toml`. Verify with `mkdocs build --strict` and `QM -E 'test(/providers_example_config_parses/)'`.

## 10. CI

- [ ] 10.1 Add the CI jobs for the fixture plugin, in two workflows so that ordinary pull requests pay only for the fast one (DEV-13):
  - `.github/workflows/test-native-abi.yml`, job `fixture`: runs on pull requests and pushes to `main` that touch what crosses the interface (`crates/querymt/src/plugin/**`, the serialized types in `chat`, `completion`, `embedding`, `stt`, `tts` and `error.rs`, `crates/querymt/Cargo.toml`, `crates/native-plugin-fixture/**`). It builds the debug fixture first, then runs `FX`;
  - `.github/workflows/test-native-abi-extended.yml`, job `fixture-extended`: runs on pushes to `main` with the same paths, every Monday, on `workflow_dispatch`, and on a pull request that carries the label `test-native`. It builds the debug and release fixture, runs `FX` (schedule and dispatch only), runs `BENCH -- --test`, then installs beta, builds the fixture with `cargo +beta build --release` and runs `plugin_built_with_a_different_compiler_release` under stable with `QMT_NATIVE_FIXTURE_PATH`, then installs nightly, builds the fixture with `RUSTFLAGS=-Zrandomize-layout` into its own target directory and runs `plugin_built_with_randomized_type_layout` the same way.

  `test-querymt.yml` is unchanged: it no longer lists the fixture crate or `scripts/release/**`, which `release.yml` and `nightly.yml` already test.

  Verify on a run of PR 1288 with the label `test-native`: `Fixture tests` is green on the PR without the label, both extended jobs are green with it, and a deliberately broken bench case (a local experiment, not committed) turns `fixture-extended` red.

  Status: the workflows are written and `actionlint` passes. Their commands passed locally on macOS: `FX` (50 passed, 2 ignored), `BENCH -- --test`, the beta-built plugin test and the randomized-layout plugin test (1 passed each). The first CI run of the old single job failed two bench tests, which DEV-12 fixes. Still open: the runs on GitHub, which cannot run from this session.
- [ ] 10.2 Add the job `miri` to `.github/workflows/test-native-abi-extended.yml` (same triggers and label gate as `fixture-extended`): nightly with the `miri` and `rust-src` components, then `MIRIFLAGS=-Zmiri-ignore-leaks cargo +nightly miri nextest run -p querymt --no-default-features --features native,native-plugin -E 'test(/native_table_/)'`. Verify on the labelled run that the job is green and that it ran the seven tests of the `native_table_tests` module.

  Status: the job is written. Locally, `cargo +nightly miri nextest run … -E 'test(/native_table_/)'` ran the seven tests and passed with `MIRIFLAGS=-Zmiri-ignore-leaks` (macOS, aarch64). Getting there needed three changes: the tests of the `native,native-plugin` feature set now compile (the OCI tests in `host/mod.rs` are gated on `extism_host`, and `tempfile` is a dev-dependency); the Miri runtime enables only the time driver (`kqueue` is not available in Miri); and the flag above, because the plugin's runtime thread lives for the whole process. Still open: the run on GitHub.

## 11. Unchanged chat-output-roundtrip scenarios and integration

- [x] 11.1 Confirm that the unchanged scenarios of the modified requirement still pass with their existing tests:
  - chat-output-roundtrip / Older remote or plugin peer (`requests_advertise_item_aware_contract_only_when_needed` in querymt-remote, and `plugin_built_against_the_previous_contract_asks_for_a_rebuild` in querymt);
  - chat-output-roundtrip / Existing stored history (`complete_old_history_normalizes_resaves_and_exports_without_hidden_state`, `old_message_json_normalizes_to_canonical_payload`);
  - chat-output-roundtrip / Canonical portable history targets an older peer (`portable_output_strips_native_state_but_keeps_call_identity`);
  - chat-output-roundtrip / Item-aware state targets an older peer (`requests_advertise_item_aware_contract_only_when_needed`).

  If reading one of these tests shows it does not assert the scenario's THEN outcome, add a test named after the scenario next to it. Verify with `QM -E 'test(/previous_contract_asks|complete_old_history|old_message_json|portable_output_strips/)'` and `cargo nextest run -p querymt-remote --all-features -E 'test(/requests_advertise_item_aware/)'`.

  Result: the cited tests for the stored-history and portable-history scenarios assert their THEN outcomes. `requests_advertise_item_aware_contract_only_when_needed` asserts only the advertised version, and the plugin test asserts only the rejection, so two scenario-named tests were added: `older_remote_or_plugin_peer` (querymt `plugin::extism_impl::host` and querymt-remote `provider_host_actor`: the item-aware operation fails before generation, the legacy one still works) and `item_aware_state_targets_an_older_peer` (querymt-remote `provider_host_actor`: opaque continuation state is rejected for no or an older advertised version, accepted for the current one).
- [x] 11.2 Check the downstream packages from `cargo tree -i querymt --workspace --depth 1`:
  - `cargo check` for `querymt-remote`, `querymt-cli`, `querymt-mobile-ffi` and `querymt-extism-macros`;
  - `cargo check` for `querymt-py` with `PYO3_PYTHON` set to Python 3.10 or newer;
  - `RT --no-run` and `AGT --no-run`;
  - `cargo nextest run -p querymt-remote --all-features`;
  - `cargo build --release --target wasm32-wasip1` for `qmt-openai` and `qmt-anthropic`.

  No workspace-wide runs.

  Result: `cargo check` passed for querymt-remote, querymt-cli, querymt-mobile-ffi, querymt-extism-macros, querymt-py and querymt-agent-py (`PYO3_PYTHON=/opt/homebrew/bin/python3.14`); `cargo t-runtime --no-run` and `cargo t-agent --no-run` built; `qmt-openai` and `qmt-anthropic` build for `wasm32-wasip1`; `cargo nextest run -p querymt-remote --all-features` passed 314 of 314. The first run failed `encoded_envelope_size_matches_the_real_cbor_codec`: its two images were sized to cross the 1 MiB legacy limit as integer arrays, and 2.1 makes them `bytes`, which are about half the size. The test now uses two 540 kB images.
- [x] 11.3 Run `openspec validate stabilize-native-plugin-abi --strict` and confirm it reports the change as valid.

## Workflow follow-up

- After merge, check that the first `main` run publishes only `latest*` and `*-dev.<sha7>*` tags with `mt.query.plugin.api=3`, and that the next release tag publishes `<version>*` and `stable*`.
- Archive the change once released.
