# Design

## Context

See proposal.md (Why) for motivation and `specs/apple-foundation-models-provider/spec.md` for the required behaviour.

What exists today:

- **Reference integration.** `spottr/Sources/SpottrCore/AskRunner.swift` `AskRunner.runModel` opens a `LanguageModelSession` on `SystemLanguageModel.default` and attaches `SpotlightSearchTool`. It collects result paths from `tool.searchResults` (`SourceCollector`), maps `SystemLanguageModel.Availability` to messages (`status(of:)`, `describe(_:)`) and compiles to a stub outside `#if canImport(_CoreSpotlight_FoundationModels) && arch(arm64)` / `#available(macOS 27.0, *)`. `spottr/Sources/SpottrCore/Wait.swift` `ModelWait.ensureReady` polls readiness.
- **FoundationModels has only a Swift API.** There is no Objective-C or C interface, so `objc2`-style bindings are impossible; Rust must call a Swift shim.
- **Native provider plugin shape.**
  - `crates/providers/izwi/src/lib.rs` shows the exports (`plugin_factory`, `querymt_plugin_api`, `plugin_init_logging`), a `LLMProviderFactory` impl (`IzwiFactory`) and `create_provider` for static use.
  - `crates/providers/izwi/src/provider.rs` `IzwiProvider` shows a provider that returns `LLMError::NotImplemented` for the traits it does not serve.
  - In-flight `stabilize-native-plugin-abi` replaces these exports with `querymt::export_native_plugin!`.
- **Chat contract.**
  - `crates/querymt/src/chat/mod.rs`: `ChatProvider::chat` / `chat_stream` take `ChatCall { messages, tools, options }`; capabilities come from `ChatCapabilities` (`streaming`, `options: GenerationOptionSupport`).
  - `crates/querymt/src/chat/output.rs`: `ChatOutput { items, finish_reason, usage, extensions, .. }` with `ChatOutputItem::{Message, FunctionCall, ..}`.
  - `FinishReason` has `Stop`, `Length`, `ContentFilter` and `ToolCalls`.
- **Local providers stream legacy chunks.** `crates/providers/llama-cpp/src/tools/streaming.rs` and `crates/providers/mrs/src/streaming.rs` emit `StreamChunk::{Text, ToolUseStart, ToolUseInputDelta, ToolUseComplete, Done}`, not canonical `StructuredStreamEvent`s.
- **Structured output is provider config.** `crates/querymt/src/builder.rs` `LLMBuilder::schema` stores `json_schema: Option<StructuredOutputFormat>`, and `crates/providers/llama-cpp/src/config.rs` reads `json_schema`.
- **Error kinds.** `crates/querymt/src/error.rs` defines `ProviderErrorKind::ContextWindowExceeded` (not retryable), `LLMError::RateLimited` (retryable), `LLMError::InvalidRequest` and `LLMError::Cancelled`.
- **Workspace layout.** The root `Cargo.toml` lists `crates/providers/*` as members but keeps heavy native providers out of `default-members`. Native providers are published per crate (`.github/workflows/publish-izwi.yml`) through `.github/actions/native-publish`.

## Goals / Non-Goals

**Goals:**
- Keep all Swift in one small package with a JSON-in, JSON-out C interface. Keep all policy that can be tested on Linux (config validation, history mapping, schema conversion, error mapping, output assembly) in Rust.
- One crate that compiles everywhere, with a stub on unsupported targets. No Swift toolchain needed off macOS.
- No dedicated async runtime in the plugin; Swift's concurrency does the work, and Rust bridges with runtime-agnostic channels.

**Non-Goals:**
- Sharing the Swift shim with spottr. spottr stays a separate CLI; this design copies its availability and Spotlight logic rather than depending on it.
- Making the C interface itself a stable public ABI. It is private to the crate and versioned with it.

## Decisions

### D1. Swift static library behind a JSON C interface

The crate holds a Swift package at `crates/providers/apple-fm/swift` (product `AppleFmShim`, static library). It exports `@_cdecl` functions. Requests cross as borrowed UTF-8 JSON (`*const u8`, `len`), and events come back through one C callback carrying JSON.

```c
// all strings: borrowed for the duration of the call/callback; Rust copies
char *afm_availability(const uint8_t *req, size_t len);      // sync; free with afm_free
void  afm_free(char *s);
void *afm_start(const uint8_t *req, size_t len,              // returns handle
                void *ctx, void (*on_event)(void *ctx, const uint8_t *json, size_t len));
void  afm_cancel(void *handle);                               // idempotent
void  afm_release(void *handle);                              // after terminal event
uint32_t afm_shim_version(void);                              // checked at load
```

`afm_start` serves both `chat` and `chat_stream`. The request's `stream` flag controls whether `delta` events are sent. Events:

- `{"type":"delta","text":…}`
- `{"type":"tool_call","id":…,"name":…,"arguments":…}`
- `{"type":"done","finish":"stop|length|content_filter|tool_calls","text":…,"sources":[…]}`
- `{"type":"error","kind":"context_window|rate_limited|invalid_request|not_ready|unavailable|cancelled|provider","message":…}`

The Swift side guarantees exactly one terminal event (`done` or `error`) per handle, including after `afm_cancel`.

`afm_availability` also returns `context_size` (from `SystemLanguageModel.contextSize`, 4096 when the build SDK predates 26.4), which the provider reports as the chat capability `context_window` (DEV-9).

Alternatives considered:
- `swift-bridge` / `swift-rs`: typed bindings, but they add a codegen dependency and still need hand-written async bridging. JSON keeps both sides independently testable, and the payloads are small next to generation time.
- An OpenAI-compatible sidecar process reused through `qmt-openai`: no linking, but a second process to supervise and package. The user chose the in-process plugin.

### D2. Build and link only on macOS/aarch64

`build.rs`:
- When `CARGO_CFG_TARGET_OS == "macos"`, `CARGO_CFG_TARGET_ARCH == "aarch64"` and `QMT_APPLE_FM_SKIP_SWIFT` is unset, it runs `xcrun swift build -c release --package-path swift --product AppleFmShim`. The deployment target is macOS 14, set via `-Xswiftc -target arm64-apple-macosx14.0`. It emits `cargo:rustc-cfg=apple_fm_shim`.
- It links the static library, `-weak_framework FoundationModels` (and `CoreSpotlight`), and the Swift runtime search paths: `xcrun --show-sdk-path`/`usr/lib/swift`, plus rpath `/usr/lib/swift`.
- Weak linking lets the plugin load on macOS 15. The shim checks `#available(macOS 26, *)` before touching the framework, which gives the "Plugin loads on older macOS" scenario.
- Without `apple_fm_shim`, `src/ffi.rs` is replaced by `src/unavailable.rs`. That module answers availability with "needs macOS 26 or later on Apple silicon", so the "Provider creation fails on Linux" scenario holds.
- `QMT_APPLE_FM_SKIP_SWIFT=1` lets clippy and the Linux-portable unit tests run on a Mac without Xcode 26.
- As built (DEV-9): the macOS 14 deployment target comes from `platforms: [.macOS(.v14)]` in `Package.swift`, and the cdylib force-loads the static library and exports the six `afm_*` symbols (`-Wl,-force_load`, `-Wl,-exported_symbol`), without which the dylib does not carry them.

**Spotlight gating.** A cargo feature `spotlight` passes `-Xswiftc -DAPPLE_FM_SPOTLIGHT`. Swift code under that condition also requires `canImport(_CoreSpotlight_FoundationModels)`. If the SDK lacks it, `build.rs` fails the build with a message naming the macOS 27 SDK, so a "spotlight" artifact never silently lacks Spotlight. Without the feature, a configured `spotlight` table fails creation as "not supported by this build".

The crate is native only: `[package.metadata.qmt] type = "native"`, no `extism` feature, and it is never built for `wasm32-wasip1`. `publish-providers.yml` already builds only crates whose `[package.metadata.qmt] type` is `wasm`, so it skips this crate without changes (task 8.3 confirms this).

### D3. Rust side: thin provider and channel bridge, no tokio

```
crates/providers/apple-fm/src/
  lib.rs          factory + exports (cfg(feature = "native"))
  config.rs       AppleFmConfig (serde deny_unknown_fields + schemars) + validate()
  request.rs      ChatCall + config → shim request JSON (history replay, D4)
  schema.rs       JSON Schema → schema IR (D6)
  events.rs       shim events → ChatOutput / StreamChunk; error mapping (D8)
  ffi.rs          cfg(apple_fm_shim): extern decls, Handle RAII, callback trampoline
  unavailable.rs  cfg(not(apple_fm_shim)): same API, always "unavailable"
  provider.rs     AppleFmProvider: ChatProvider + LLMProvider (+ NotImplemented traits)
```

As built (DEV-9): `bridge.rs` holds the events, the `Shim` trait, the trampoline and `Handle`, shared by `ffi.rs` and `unavailable.rs` so tests can substitute a fake shim (`testing.rs`); provider tests live in `tests.rs`; the factory lives in `lib.rs`.

How a call is bridged:
- `ffi::start` boxes a `futures::channel::mpsc::UnboundedSender<Event>` as `ctx`.
- The `extern "C"` trampoline parses the JSON, sends it and wraps everything in `catch_unwind`. It frees `ctx` on the terminal event.
- `Handle` calls `afm_cancel` and then `afm_release` on `Drop`. Dropping the stream or the `chat` future therefore cancels the Swift `Task`, which gives the "Dropped stream stops generation" scenario.
- `chat` drains events into one `ChatOutput`; `chat_stream` maps each event to `StreamChunk`s.
- Swift callbacks run on Swift executor threads, so nothing depends on a tokio reactor (unlike `IzwiProvider::on_izwi_rt`).

**Dependencies.** All are crate-local or workspace, none with default features beyond what siblings use: `querymt` (optional, `api`), `serde`, `serde_json`, `schemars`, `async-trait`, `futures`, `log`. No new workspace dependency.

### D4. Stateless history replay through `Transcript`

Each call builds `LanguageModelSession(model:tools:transcript:)` from the request:

| querymt message | Transcript entry |
|---|---|
| system messages (joined with `\n\n`, in order; they arrive as the `system` config key, see below) | `.instructions` (with tool definitions) |
| user text | `.prompt` |
| assistant text | `.response` |
| assistant function call (`id`, `name`, `arguments`) | `.toolCalls` (`Transcript.ToolCall(id:toolName:arguments:)`) |
| tool result (`call_id`, content) | `.toolOutput` (`id`, `toolName` from the matching call) |
| assistant reasoning | omitted |
| image/audio/binary | rejected in Rust before the FFI call |

System prompts (DEV-6): `ChatRole` has only `User` and `Assistant`, so a querymt conversation carries no system messages; the builder's `system()` reaches providers as the config key `system` (as in `qmt-llama-cpp`). The provider therefore accepts an optional `system` key (string, structured part or array, parsed with `querymt::params::deserialize_system_vec`) and uses its entries, joined with `\n\n` in order, as the instructions. It is not a separate instructions setting; it is how querymt delivers system messages.

The final user or tool-result message is not put in the transcript. It is sent through `respond(to:)` or `streamResponse(to:)`; a trailing tool result is sent as its output entry plus an empty continuation prompt. Rust does the validation: it rejects an empty history, a trailing assistant message, orphan tool results and media. It sends the shim a flat, already-validated turn list.

Fallback: if the SDK did not expose public `Transcript.*` initializers, the shim would render earlier turns into the instructions as tagged text. Tool calls would become `<tool_call id name>{json}</tool_call>` and outputs `<tool_output id>…</tool_output>`.

**Spike result (task 1.1): the Transcript path is chosen; the tagged-text fallback is not needed.** Environment: macOS 27.2.1 (26B131), Xcode 27.2 (27B52), Swift 6.4.2, SDK `MacOSX27.2.sdk`, arm64, `SystemLanguageModel.default.availability == .available`. The spike target compiled with `platforms: [.macOS("26.0")]`.

Scope of the evidence (see DEV-3): the task asked for the Xcode 26 SDK, but no Xcode 26 and no macOS 26 machine were available. All runtime results below (in D4, D5 and Open Questions) were observed on macOS 27.2.1 only. Statements about macOS 26 come from the `@available`/`@backDeployed` annotations and inlined bodies in the 27.2 SDK's `.swiftinterface`, not from runs. At review, a file using every replay initializer below, `ProxyTool`/`ToolCallError`, `GeneratedContent(json:)`/`jsonString`, `contextSize` and the `GenerationError` cases also type-checked with `swiftc -typecheck -target arm64-apple-macos26.0` against the Command Line Tools `MacOSX26.5.sdk`. SDKs older than 26.5 (Xcode 26.0–26.3) were not checked; the first shim build on the Xcode 26 CI job (tasks 2.2, 8.1) confirms them, and the tagged-text fallback below stays the documented plan B. Runtime behaviour on macOS 26 (error types thrown, tool concurrency, snapshots) is to be confirmed by the live tests of groups 4–6 on a macOS 26 machine when one is available.
- All five entry kinds are built with public initializers (checked in the `.swiftinterface`, available since macOS 26.0) and `LanguageModelSession(model:tools:transcript:)` accepts them:
  - `Transcript(entries: [Transcript.Entry])`
  - `Transcript.Segment.text(Transcript.TextSegment(content:))` (`id` defaults to a UUID)
  - `.instructions(Transcript.Instructions(segments:, toolDefinitions: [Transcript.ToolDefinition]))`; `Transcript.ToolDefinition(tool:)` or `(name:description:parameters:)`. The latter's `parameters` property is macOS 27+, the initializer is not.
  - `.prompt(Transcript.Prompt(segments:))`
  - `.response(Transcript.Response(assetIDs: [], segments:))` (the 26.0 initializer needs `assetIDs`; `init(metadata:segments:)` is macOS 27+)
  - `.toolCalls(Transcript.ToolCalls([Transcript.ToolCall(id:toolName:arguments: GeneratedContent)]))`; build `arguments` with `GeneratedContent(json:)`
  - `.toolOutput(Transcript.ToolOutput(id:toolName:segments:))`
- Runtime (`testA2`, `testA3`, passed on 2 runs): a `.prompt`/`.response` pair set a code word that the next `respond(to:)` repeated, and the session's `transcript` afterwards held `instr, prompt, resp, prompt, resp`. A `.toolCalls`/`.toolOutput` pair holding "Blizzard, -37 degrees" was used in the answer, and no tool `call` ran during replay.
- The combined 6-entry test (`testA`) failed its assertion on a model-quality point, not an SDK one: the answer used the tool output but replied "I am a foundation model" to "what was my name". The decisive evidence is `testA2`/`testA3`. Task 4.x tests should use unambiguous probes.
- `Transcript.Entry` also has `.reasoning` (macOS 27+) and `.data` (macOS 27.2+). Both are unused because reasoning is omitted and media is rejected. `Entry` is `@nonexhaustive`, so Swift `switch` statements need `default`.
- Replay needs no API annotated newer than macOS 26.0, which fits the macOS 26 availability check in D2.

Alternative rejected: keeping a live session per conversation keyed by a history hash. Callers rewrite history (compaction, edits, mesh failover), sessions would leak, and the provider would become stateful.

### D5. Function tools stop the turn through proxy tools

```mermaid
sequenceDiagram
    participant Agent
    participant Rust as qmt-apple-fm (Rust)
    participant Swift as AppleFmShim
    participant FM as LanguageModelSession
    Agent->>Rust: chat(history, tools=[get_weather])
    Rust->>Swift: afm_start(turns, tool IR, options)
    Swift->>FM: respond(to: prompt) with ProxyTool(get_weather)
    FM->>Swift: ProxyTool.call(arguments)
    Swift->>Swift: record {id, name, arguments.jsonString}
    Swift-->>FM: throw ProxyStop
    FM-->>Swift: ToolCallError(underlying: ProxyStop)
    Swift->>Rust: tool_call event, done(tool_calls)
    Rust->>Agent: ChatOutput[FunctionCall], finish=ToolCalls
    Agent->>Agent: approve + run tool
    Agent->>Rust: chat(history + call + result)
    Rust->>Swift: afm_start(... .toolCalls, .toolOutput ...)
    Swift->>FM: new session from transcript
    FM-->>Swift: response text
    Swift->>Rust: done(stop, text)
```

How the proxy works:
- `ProxyTool` uses `Arguments = GeneratedContent` and has a `parameters: GenerationSchema` built from the IR (D6).
- Its `call` records the first invocation into a per-request recorder and throws `ProxyStop`.
- The shim catches `LanguageModelSession.ToolCallError` whose `underlyingError is ProxyStop`. It emits `tool_call` with a fresh id (`call_` + UUID) and `done(tool_calls)`. Any streamed text seen before the call is kept (the spike saw none; see below).
- Any later concurrent invocation in the same turn is dropped, which gives the "One tool call per turn" scenario.

**Spike result (task 1.1): proxy-throw behaviour is confirmed; keep the throwing proxy, not the "fixed output + cancel" alternative.** Same environment as D4.
- `LanguageModelSession.ToolCallError` (`public var tool: any Tool`, `public var underlyingError: any Error`, `init(tool:underlyingError:)`) is thrown from `respond(to:)`. `underlyingError is ProxyStop` was `true` in every run (5 runs across the tests; also from `streamResponse`).
- **Tools run concurrently.** With two tools and a prompt that needs both, both `call(arguments:)` bodies ran before the error surfaced (both were recorded in each run, in either order). They also finished before the `ToolCallError` reached the caller; nothing ran later in the next 1.5 s. So the expectation "before any later tool runs" is false; "later invocations are dropped" in the paragraph above still holds, but must be implemented in the recorder.
- `ToolCallError.tool` is not always the first recorded call (in one run `get_time` was recorded first but the error named `get_weather`). The recorder must therefore be lock-protected (`ProxyTool` is `Sendable`, `call` is `@concurrent`), and the shim picks the call by a fixed rule: the first invocation to enter the recorder, ignoring `e.tool`. The rule is fixed but its outcome is not: when the model emits two calls in parallel, which one enters first can vary between runs. "The first call" in the spec scenario One tool call per turn therefore means the first call recorded by the shim; the model exposes no other order before the throw. This is harmless because proxy `call` bodies only record and throw and never run a real tool, so the dropped call has no side effect and the model can make it in a later turn. This refines the paragraph above (DEV-4); the observable behaviour (exactly one call returned) is unchanged.
- Partial text before the call: in the streaming variant (`streamResponse`, instructions asking for "Checking now." first) the last snapshot before the throw was empty and `session.transcript` still held only the instructions. No text before the call could be obtained; this is one prompt and one model sample, so the shim should still keep and emit any text it has seen. No spec scenario requires text before a call, so nothing in the specs depends on this. With `respond(to:)` (non-streaming `chat`) the throw discards any partial text, so `chat` returns only the function call.
- `Tool` protocol: `Arguments: ConvertibleFromGeneratedContent`, so `GeneratedContent` works as `Arguments`, `parameters: GenerationSchema`, and `@concurrent func call(arguments:) async throws -> Output`. `GeneratedContent.jsonString` renders `{"city": "Paris"}`.
- On macOS 27 SDKs `GenerationError` is deprecated in favour of `LanguageModelError` (see D8).

Alternative rejected: suspending `call()` until Rust delivers the result in a later `chat()`. That couples two independent requests, holds a session across agent approval delays, and breaks remote and mesh relaying.

### D6. JSON Schema → schema IR (Rust) → `DynamicGenerationSchema` (Swift)

`schema.rs` normalizes a JSON Schema into a small IR that Swift maps one to one:

```json
{"root": NODE, "defs": [{"name": "Name", "node": NODE}]}
NODE = {"kind":"object","name":…,"description":…,"properties":[{"name","description","optional","schema":NODE}]}
     | {"kind":"array","items":NODE,"min":n?,"max":n?}
     | {"kind":"string","enum":[…]?} | {"kind":"number"} | {"kind":"integer"} | {"kind":"boolean"}
     | {"kind":"any_of","choices":[NODE]} | {"kind":"ref","name":…}
```

`defs` is an array and a property's node sits under `schema` because Swift decodes with `convertFromSnakeCase`, which would rewrite map keys (DEV-9).

Rules:
- `type: [T, "null"]` on a property becomes `optional`.
- `const` becomes a one-value string `enum`.
- `DynamicGenerationSchema` can name only objects, string enums and `anyOf`, so a `$ref` to any other definition (plain string, number, array, another `$ref`) is inlined and that definition is dropped from `defs`; a recursive chain through such definitions fails conversion, and so does a schema needing more than 1024 such inlinings (references to the same definition at every level would otherwise grow the output exponentially). A definition name present in both `$defs` and `definitions` fails conversion, because references are resolved by name.
- `enum` (like `const`) is supported only on strings; on `number`, `integer` or `boolean` it fails conversion rather than being dropped, since the IR could not keep the allowed values.
- Structural keywords that cannot be expressed fail with the keyword name: `oneOf`, `allOf`, `not`, `if`/`then`/`else`, `patternProperties`, schema-valued `additionalProperties`, `prefixItems`, and multi-type arrays other than `[T,"null"]`.
- Validation-only keywords are dropped and logged at debug level: `pattern`, `format`, `minimum`, `maximum`, `minLength`, `maxLength`, `multipleOf`, `uniqueItems`, `default`, `examples`. Tool arguments are validated again by the agent (`tool-argument-handling`).
- Tool schemas are converted per request, and errors name the tool. `json_schema.schema` is converted at provider creation, and errors name `json_schema`.

Swift builds `DynamicGenerationSchema` nodes and then `GenerationSchema(root:dependencies:)`. Structured output uses `respond(to:schema:)` and returns `GeneratedContent.jsonString` as text.

Putting conversion in Rust makes the supported subset unit-testable on Linux and keeps Swift mechanical.

### D7. Availability and waiting live in Swift

- `afm_availability` returns `{"state":"ready"|"not_ready"|"unavailable","reason":…,"message":…,"spotlight":bool}`. Messages are spottr's `describe(_:)` wording.
- `from_config` validates the config, then calls it:
  - `unavailable` (ineligible, Apple Intelligence off, OS too old, no shim) fails creation;
  - `not_ready` fails creation unless `wait_until_ready`.
- `list_models` returns `["system","content-tagging"]` only when the state is `ready`.
- When `wait_until_ready` is set, each request carries `wait_timeout_secs`. The shim's `Task` first polls `model.availability` every 2 s (as in spottr's `ModelWait`) inside the same cancellable task, so cancellation and timeout need no Rust timer. A timeout emits `error(not_ready)`.
- Adapter loading (`SystemLanguageModel.Adapter(fileURL:)`) is attempted at creation through `afm_availability` with the adapter path, so an incompatible adapter fails creation.
- No model cache is needed: the OS owns the model, and provider creation is cheap.

### D8. Output assembly and error mapping (Rust)

| Shim outcome | querymt result |
|---|---|
| `done(stop, text)` | `ChatOutput[Message(text)]`, `Stop` |
| `done(length)` (hit `maximumResponseTokens`) | `Length` |
| `GenerationError.guardrailViolation` / `.refusal` | `done(content_filter, partial text)` → `ContentFilter`, success |
| `tool_call` + `done(tool_calls)` | `[Message(text)?, FunctionCall]`, `ToolCalls` |
| `.exceededContextWindowSize` | `LLMError::ProviderResponseError(ProviderFailure::new(ContextWindowExceeded, msg))` |
| `.rateLimited`, `.concurrentRequests` | `LLMError::RateLimited` |
| `.unsupportedLanguageOrLocale`, `.unsupportedGuide` | `LLMError::InvalidRequest` |
| `.decodingFailure`, `.assetsUnavailable`, other | `LLMError::ProviderError` |
| `CancellationError` | `LLMError::Cancelled` |

The framework reports no finish reason, so the shim emits `length` when `SystemLanguageModel.tokenCount(for:)` of the response reaches `maximumResponseTokens` (DEV-9). That API needs macOS 26.4 at runtime and the 26.4+ SDK at build time; elsewhere a capped response finishes with `stop`.

Spike note (task 1.1): the table uses the macOS 26 `LanguageModelSession.GenerationError` cases. The macOS 27 SDK deprecates them in favour of `LanguageModelError` (`.contextSizeExceeded`, `.rateLimited`, `.guardrailViolation`, `.refusal`, `.unsupportedLanguageOrLocale`, `.unsupportedGenerationGuide`, `.timeout`, ...; macOS 27.0+) and `SystemLanguageModel.Error` (assets). The shim must map both families. The new one is used under `#available(macOS 27, *)` and must also be guarded at compile time (for example `#if compiler(>=6.4)` or an SDK check), because the shim must still build with the Xcode 26 SDK, where `LanguageModelError` does not exist. Which family the macOS 27 runtime throws to a shim built against the Xcode 26 SDK was not observed; mapping both covers either case. See DEV-1.

As built (DEV-8): instead of typed `catch` clauses with `#available` and compile-time guards, `classify(_:)` matches the reflected type name (`GenerationError`, `LanguageModelError`, `SystemLanguageModel.Error`, `LanguageModelSession.Error`) and the enum case name. The source names no macOS 27 type, so it builds with any Xcode 26 or 27 SDK and maps whichever family the runtime throws. `ErrorMappingTests` and `RealErrorTests` pin the case names against stand-ins and, where the SDK has them, the real framework values.

Usage is always `None` (spec: Usage reporting).

**Streaming.** `streamResponse` yields cumulative snapshots. Swift keeps the emitted prefix and sends only the suffix. If a snapshot does not extend the prefix, it sends the suffix after the common prefix and logs a warning. Deltas already sent are not retracted, so for such a stream the concatenated deltas can differ from the final text (emitted `abc`, then snapshot `axc`, reassembles to `abcxc`); `done.text` still carries the last snapshot. A snapshot that is a strict prefix of the emitted text emits nothing. The spec's reassembly guarantee (scenario "Deltas reassemble the response") covers only snapshots that extend the earlier text, which is all that has been observed; the diverging case is the scenario "Snapshot that does not extend the emitted text" (DEV-5, option (a)). Tool calls stream as `ToolUseStart{index: 0, id, name}`, one `ToolUseInputDelta` with the full JSON, then `ToolUseComplete`. Every stream ends with `Done{finish_reason}`, matching `qmt-mrs`.

**Capabilities.** `ChatCapabilities { streaming: true, options: max_tokens only, prompt_cache: NONE, tool_updates: false }`. As built, `ChatCapabilities::with_context_window` exists, so the provider also reports `context_window` from the `context_size` that `afm_availability` returns (D1, Open Questions); it is omitted only if the shim reports none.

### D9. Spotlight (feature `spotlight`, macOS 27)

`AskRunner.runModel` is ported almost verbatim:
- `FileSource(fetchAttributes: [.title, .displayName, .path, .contentURL, .contentDescription, .contentModificationDate])` with `scopes` and `maximumResultCount = limit`.
- `SpotlightSearchTool(configuration: .init(sources: [.files(files)], guide: .focused(.documents)))`, added next to the proxy tools.
- An observer task drains `tool.searchResults` into an ordered, de-duplicated collector, using `location(of:)`: the item's `path`, else its `contentURL`, else its `displayName` (file name). The shim waits 50 ms after completion, then puts `sources` on the `done` event.

Scopes are advisory (DEV-7, option (b)). The provider passes `scopes` to `FileSource` and does not filter results itself. On macOS 27.2.1 the framework returned items carrying only `displayName` (`path`, `contentURL` and `title` nil although requested) and returned a file outside `FileSource.scopes`; the reference `spottr ask --in <scope>` behaves the same. Without paths the provider cannot filter by scope, so files outside the scopes may reach the model, and `apple_fm.spotlight_sources` may hold file names instead of paths. The feature stays off by default and is not published (the `spotlight` publish matrix entry stays commented out).

Rust stores non-empty `sources` under `ChatOutput.extensions["apple_fm.spotlight_sources"]`. Legacy stream chunks have no extension channel, so streamed requests do not report sources (spec scenario "Streaming requests carry no sources").

Config validation (non-empty scopes, existing directories, limit 1–100) runs in Rust. The OS-version check runs in the shim and is reported through availability (`spotlight: false`).

### D10. Plugin export

The factory is `AppleFmFactory`: `name() = "apple_fm"`, `config_schema` from schemars, `supports_custom_models() = false`. If `stabilize-native-plugin-abi` has landed, it is exported with `querymt::export_native_plugin!`; otherwise the three `izwi` exports are copied. A public `create_provider(AppleFmConfig)` supports static registration and tests, as in `qmt-izwi`.

## Risks / Trade-offs

- **[`Transcript` entries lack public initializers in the shipping SDK]** → Task 1.1 spikes this first. D4's tagged-text fallback keeps the specs satisfiable; record the outcome in this file before group 4.
- **[`ToolCallError` wrapping or proxy-throw behaviour differs from what is assumed]** → Same spike. Alternative within D5: the proxy returns a fixed output and the shim cancels the session's task after recording; observable behaviour stays the same.
- **[Small context window (4096 tokens on macOS 26; reported by `contextSize`, 8192 observed on macOS 27.2) is too small for agent system prompts plus tool schemas]** → Clear `ContextWindowExceeded` errors that compaction already handles; docs recommend it for short tasks and lightweight profiles, not as the default coding model.
- **[Apple rate-limits non-foreground processes]** → Mapped to retryable `RateLimited`; documented. Validate with `qmtcode` running as a background daemon (task 8.5).
- **[Swift runtime linking inside a `dlopen`ed Rust cdylib]** → The runtime is the OS copy (`/usr/lib/swift`, present since macOS 12); there is no embedded runtime. Load is tested on the oldest supported macOS the CI offers.
- **[Code signing / library validation if a signed host enables hardened runtime library validation]** → Same constraint as existing native plugins; no new handling. Noted in the docs.
- **[Hosted CI runners lack Apple Intelligence; macOS 27 SDK may not be on runners yet]** → Live tests are `#[ignore]`, gated by `QMT_RUN_LIVE_APPLE_FM=1`, and run manually on a Mac with Apple Intelligence (groups 3–7). The publish matrix builds `spotlight` only once a runner has the SDK; until then only the `default` tag is published.
- **[SpotlightSearchTool API is new and may change between SDK seeds]** → Kept behind `#if` and the `spotlight` feature; the core provider does not depend on it.
- **[Lossy schema conversion (dropped validation keywords)]** → The agent validates tool arguments; dropped keywords are logged.

## Migration Plan

Additive. There are no config, DB or wire migrations. Users opt in by adding a provider entry pointing at the plugin (local path or `oci://ghcr.io/querymt/apple-fm`). Rollback is removing that entry.

## Open Questions

- **Resolved (task 1.1).** Yes: `SystemLanguageModel.contextSize: Int` (synchronous, `@available(macOS 26.0)`, `@backDeployed(before: macOS 26.4)`). In the SDK it returns the hard-coded `4096` on OS versions before 27 and the model's real size (`_contextSize`) on macOS 27+. On the spike machine (macOS 27.2.1) it returned `8192`. `SystemLanguageModel.tokenCount(for:)` (`async throws`, macOS 26.4+) also exists; it returned 3 for "hello world". Once `report-local-model-context-window` lands, report `contextSize`; per the SDK's inlined getter it is 4096 on macOS 26 and the model's size on 27, so no hard-coded value is needed. Building against `contextSize` needs the macOS 26.4+ SDK (it is `@backDeployed`); with an older Xcode 26 SDK, use 4096. The "about 4K" context in Risks and in the docs (task 3.5) holds only on macOS 26; both now state the limit per OS version. Specs are unaffected (they do not state a size).
- Streaming snapshots (task 1.1 (c)), resolved: for `String` content, `streamResponse` snapshots are cumulative: one run gave 7 snapshots of lengths `73,117,171,171,214,214,214`, each having the previous one as a prefix. Repeated (identical-length) snapshots occur, so Swift should skip empty suffixes. This confirms the D8 streaming design; the prefix-mismatch handling there stays as a safeguard.
- When will hosted macOS runners ship the macOS 27 SDK? This only decides when the `spotlight` artifact starts publishing.
