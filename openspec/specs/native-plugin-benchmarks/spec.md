# Native Plugin Benchmarks Specification

## Purpose

Provides a repeatable benchmark target that measures the latency, throughput and bandwidth of the native plugin interface against an in-process baseline, and separates the cost of serialization from the cost of the channel, so the cost of the interface stays known and regressions are visible.

## Requirements

### Requirement: Native interface benchmark runs on any development machine
The workspace SHALL provide a benchmark target, run with `cargo bench -p querymt-native-plugin-fixture --features bench-support --bench native_abi`. It SHALL measure the native plugin interface using a test plugin built from the workspace. It SHALL NOT need model files, a GPU, network access or credentials, and SHALL run on Linux, macOS and Windows.

#### Scenario: Benchmark runs offline without models
- **WHEN** the benchmark target is run on a machine with no network access and no model files
- **THEN** every benchmark case completes and reports its measurements.

### Requirement: Each case is measured on three paths
Every case outside the `codec` group SHALL be measured on three paths that run the same provider implementation with the same payloads:
- `in_process`: the provider linked into the benchmark and called directly;
- `codec_only`: the same linked provider, with every request and result encoded and decoded as the native interface does;
- `native`: the plugin library loaded through the native interface.

Each measurement SHALL be named `<group>/<path>/<case>`.

#### Scenario: Paths are reported side by side
- **WHEN** the benchmark completes
- **THEN** every case outside the `codec` group appears once each as `<group>/in_process/<case>`, `<group>/codec_only/<case>` and `<group>/native/<case>`.

#### Scenario: Paths return identical results
- **WHEN** a benchmark case starts
- **THEN** it first checks that all three paths return equal results for its payload
- **AND** it aborts with an error naming the case and the differing path if they differ, instead of reporting timings.

### Requirement: Timings come from an optimized plugin
The benchmark and the report SHALL time only a test plugin that was built with optimizations. Given a test plugin built without them, they SHALL stop with an error that names the plugin file and says how to build it, instead of reporting timings.

#### Scenario: Unoptimized plugin is refused
- **WHEN** the benchmark is pointed at a test plugin built without optimizations
- **THEN** it stops before timing any case, with an error naming the plugin file and the build command to use.

### Requirement: Call latency is measured
The `latency` group SHALL report the time of one complete round trip for these cases:
- `chat_small`: a non-streaming chat call with a short text request and a short text result.
- `stream_first_chunk`: a streamed chat call, timed until its first chunk.
- `not_implemented`: a call to an operation the provider does not implement.
- `open_close`: creating a provider from a config and dropping it.

#### Scenario: Latency of a small chat call
- **WHEN** the `latency` group runs
- **THEN** it reports the time per call for `chat_small` on all three paths.

#### Scenario: Latency to the first stream chunk
- **WHEN** the `latency` group runs
- **THEN** it reports the time from starting a streamed chat until its first chunk arrives, on all three paths.

#### Scenario: Latency of creating and dropping a provider
- **WHEN** the `latency` group runs
- **THEN** it reports the time to create a provider and drop it for `open_close`, on all three paths.

### Requirement: Conversation history cost is measured
The `history` group SHALL report the time and the bytes per second of one chat round trip whose request carries a conversation of 10, 100 and 1000 messages with text, tool calls and tool results, and whose result is short. The cases SHALL be named `messages_10`, `messages_100` and `messages_1000`. Bytes SHALL be counted as the size of the encoded request.

#### Scenario: Round trip with a long history
- **WHEN** the `history` group runs `messages_1000`
- **THEN** it reports the time per call and the bytes per second on all three paths.

### Requirement: Time spent on the calling host thread is measured
The `call_return` group SHALL report how long the host thread that issues a chat call is busy before the call first yields, for requests carrying 10, 100 and 1000 messages. The cases SHALL be named `history_10`, `history_100` and `history_1000`.

#### Scenario: Host thread time for a long history
- **WHEN** the `call_return` group runs `history_1000`
- **THEN** it reports the time from issuing the call until the call first yields, on all three paths.

### Requirement: Stream throughput is measured
The `stream` group SHALL report how many chunks per second one streamed chat delivers to the host. The cases `chunks_100`, `chunks_10000` and `chunks_100000` SHALL stream that many 16-byte text chunks, and `chunks_10000_1KiB` SHALL stream 10 000 chunks of 1 KiB text. Each SHALL be reported in elements per second.

#### Scenario: Throughput of a long stream
- **WHEN** the `stream` group runs the `chunks_100000` case
- **THEN** it reports chunks per second on all three paths, counting every chunk the host received.

#### Scenario: Throughput of a stream of large chunks
- **WHEN** the `stream` group runs the `chunks_10000_1KiB` case
- **THEN** it reports chunks per second on all three paths, counting every chunk the host received.

### Requirement: Concurrent stream throughput is measured
The `concurrent_stream` group SHALL report total chunks per second when 1, 4 and 16 streamed chats of 10 000 chunks each run at the same time against one provider. The cases SHALL be named `streams_1`, `streams_4` and `streams_16`.

#### Scenario: Throughput of sixteen concurrent streams
- **WHEN** the `concurrent_stream` group runs the `streams_16` case
- **THEN** it reports the total chunks per second received by the host across all 16 streams, on all three paths.

### Requirement: Concurrent call throughput is measured
The `concurrent_calls` group SHALL report total calls per second when 1, 8 and 64 small non-streaming chat calls run at the same time against one provider. The cases SHALL be named `calls_1`, `calls_8` and `calls_64`.

#### Scenario: Throughput of sixty-four concurrent calls
- **WHEN** the `concurrent_calls` group runs the `calls_64` case
- **THEN** it reports the total calls per second completed across all 64 callers, on all three paths.

### Requirement: Payload bandwidth is measured
The `bandwidth` group SHALL report bytes per second for payloads of 1 KiB, 64 KiB, 1 MiB and 16 MiB, in four directions:
- `request_text`: chat request text sent to the provider.
- `response_text`: chat result text returned to the host.
- `request_binary`: transcription audio sent to the provider.
- `response_binary`: speech audio returned to the host.

Cases SHALL be named `<direction>_<size>`, for example `request_binary_16MiB`.

#### Scenario: Bandwidth of a large binary request
- **WHEN** the `bandwidth` group runs `request_binary_16MiB`
- **THEN** it reports bytes per second for sending 16 MiB of audio to the provider, on all three paths.

#### Scenario: Bandwidth of a large text response
- **WHEN** the `bandwidth` group runs `response_text_16MiB`
- **THEN** it reports bytes per second for returning 16 MiB of chat text to the host, on all three paths.

### Requirement: Serialization formats are compared
The `codec` group SHALL report bytes per second for encoding and for decoding the same payloads in the native interface's format (`msgpack`) and in JSON with base64 for binary data (`json`), the form the Wasm plugin interface uses. The payloads SHALL be `history_1000`, `stream_chunk`, `text_1MiB` and `binary_1MiB`. Measurements SHALL be named `codec/<format>/<encode|decode>_<payload>`, and bytes SHALL be counted as the size of the unencoded payload.

#### Scenario: Formats are reported side by side
- **WHEN** the `codec` group runs
- **THEN** every payload appears as `codec/msgpack/encode_<payload>`, `codec/msgpack/decode_<payload>`, `codec/json/encode_<payload>` and `codec/json/decode_<payload>`.

### Requirement: A latency and bandwidth report is available
The workspace SHALL provide a report command, `cargo run --release -p querymt-native-plugin-fixture --features bench-support --example native_abi_report`. It SHALL print Markdown tables with, for every `latency`, `history` and `call_return` case and path, the p50, p90, p99 and maximum time over at least 1000 calls, and for every `bandwidth` case and path the MiB per second.

#### Scenario: Report prints tail latency and bandwidth
- **WHEN** the report command is run
- **THEN** it prints one row per case with the `in_process`, `codec_only` and `native` values side by side
- **AND** latency rows give p50, p90, p99 and maximum, and bandwidth rows give MiB per second.

### Requirement: Benchmark cases are smoke-tested in CI
CI SHALL run every benchmark case once in quick mode (`cargo bench -p querymt-native-plugin-fixture --features bench-support --bench native_abi -- --test`) on Linux, so a benchmark that no longer builds, panics or reports mismatched results fails the build. CI SHALL NOT compare timings against thresholds.

#### Scenario: Quick mode in CI
- **WHEN** CI runs the benchmark target in quick mode
- **THEN** every case runs once, including the result equality checks
- **AND** the job fails if any case fails to run or its results differ between paths.
