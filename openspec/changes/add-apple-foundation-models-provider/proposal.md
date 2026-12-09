# Proposal

## Why

Macs with Apple Intelligence ship an on-device language model (Apple's Foundation Models framework, `SystemLanguageModel`). It runs fully offline once downloaded, needs no API key and costs nothing per request. QueryMT has no way to use it. The sibling project spottr (`spottr/Sources/SpottrCore/AskRunner.swift`) shows the model and Apple's `SpotlightSearchTool` working from a Swift CLI. This change makes the same model available to every QueryMT client (agent, CLI, desktop) as an ordinary provider.

## What Changes

- **New native provider plugin `qmt-apple-fm`** (`crates/providers/apple-fm`, factory name `apple_fm`). It is a Rust `cdylib`/`rlib` with an embedded Swift shim that calls FoundationModels through a small C interface. Requests and results cross that interface as JSON, so no Swift or Rust type layouts are shared.
- **Models.** `list_models` returns `system` (the general-purpose model) and `content-tagging` (Apple's content-tagging use case) when the model is available, and an empty list otherwise.
- **Availability is reported, not crashed on.** The plugin builds and loads on every platform the workspace targets. On non-macOS, non-arm64 or macOS older than 26, and when Apple Intelligence is off, the device is ineligible or the model is still downloading, provider creation fails with an actionable message. The wording comes from spottr's `describe()`. An optional `wait_until_ready` setting waits for a model that is still downloading.
- **Chat.** `chat` and `chat_stream` take the full querymt history and replay it into a fresh `LanguageModelSession` on every call, so the provider keeps no conversation state. Streaming turns Apple's cumulative snapshots into text deltas. Cancelling a request or dropping its stream cancels the Swift task.
- **Function tools.** querymt tools are offered to the model through proxy tools generated from their JSON Schemas. When the model calls one, the provider ends the turn and returns a `FunctionCall` item, so the agent still runs the tool itself (with its normal approval flow). Tool results from the next request are replayed into the session history. At most one tool call is returned per turn.
- **Structured output.** The provider's `json_schema` setting (the same key the builder's `schema()` and qmt-llama-cpp use) constrains every response through Apple's guided generation.
- **Generation settings.** Configurable `temperature`, `sampling` (greedy, or top-k / top-p with an optional seed) and `max_tokens`. An optional `adapter_path` loads a custom Apple adapter file onto the `system` model. The per-request `max_tokens` override is honoured; `reasoning_effort` is ignored and not advertised.
- **Errors mapped to querymt semantics.** Context overflow → `ContextWindowExceeded`; guardrail or refusal → `ContentFilter` finish reason; rate limits and concurrent-request limits → retryable `RateLimited`; unsupported language or locale → `InvalidRequest`; image input → `InvalidRequest`.
- **Optional Spotlight search (macOS 27+).** A `spotlight` config table (`scopes`, `limit`) adds Apple's `SpotlightSearchTool`, which Apple's framework runs during generation over the user's local Spotlight index. Sources it returned are attached to the output. Without the macOS 27 SDK or on macOS 26, configuring `spotlight` fails provider creation with a clear error.
- **Build, CI and publishing.** A macOS-only Swift build step in `build.rs` (needs Xcode 26; Spotlight needs the macOS 27 SDK), macOS and Linux-stub test jobs, a darwin/arm64 publish workflow, and docs.

## Non-goals

- Apple's Private Cloud Compute models. The FoundationModels framework does not expose them.
- Image or audio input, embeddings, completion (`CompletionProvider`) and speech providers. These return `NotImplemented`.
- Multiple parallel tool calls in one turn, and tool calls that Apple's framework runs (other than Spotlight).
- Training or bundling custom adapters. Loading one from a path is in scope; producing or downloading adapters is not.
- A querymt-wide concept of provider-hosted tools. Spotlight stays a setting of this one provider.
- An out-of-process (OpenAI-compatible sidecar) integration.
- iOS / iPadOS / `querymt-mobile-ffi` integration, and Intel Macs (Apple Intelligence requires Apple silicon).
- Reporting token usage; the framework does not expose per-request counts. Usage is left unset.

## Capabilities

### New Capabilities
- `apple-foundation-models-provider`: the `apple_fm` provider. It covers platform and model availability, configuration, history replay, function-tool proxying, structured output, streaming and cancellation, error mapping and the optional Spotlight search tool.

### Modified Capabilities
- None. The provider plugs into existing contracts (`chat-generation-options`, `item-aware-chat-output`, `item-aware-chat-streaming`, `provider-resolution`) without changing their requirements.

## Impact

**Packages**
- New: `qmt-apple-fm` (features `native` (default) and `api`; `spotlight` enables the macOS 27 SDK code path). It is not a default workspace member, like `qmt-llama-cpp`, `qmt-izwi` and `qmt-mrs`.
- One change to `querymt-agent-runtime`: model catalog listing (`model_registry.rs`, `session/provider_config.rs`) no longer requires a configured `model` from native factories that do not support custom models, and reports resolution failures in `provider_errors` (see DEV-11). No changes to `querymt`, the other `querymt-agent-*` crates, `querymt-remote` or `querymt-gpui`.

**Public API and config**
- New provider config schema (`deny_unknown_fields`): `model`, `adapter_path`, `temperature`, `sampling`, `max_tokens`, `json_schema`, `wait_until_ready`, `wait_timeout_secs`, `spotlight { scopes, limit }`. System messages in the conversation become the model's instructions, so there is no separate instructions key. This is additive; there are no agent-config, hook, middleware, ACP, Extism or DB-schema changes, and nothing is **BREAKING**.
- Output for Spotlight-enabled requests carries a provider extension `apple_fm.spotlight_sources` (array of strings). The item-aware output shape does not change.

**Native plugin ABI**
- The plugin uses whichever native export surface is current when it is implemented. If `stabilize-native-plugin-abi` lands first, it exports through `querymt::export_native_plugin!`; otherwise it copies today's `plugin_factory` / `querymt_plugin_api` / `plugin_init_logging` exports from `qmt-izwi`. The provider logic is the same either way.
- If `report-local-model-context-window` lands first, the provider reports its context window through the new capability field.

**Build and CI**
- New dependency on the Swift toolchain (Xcode 26+) for macOS builds of this crate only.
- CI: `.github/workflows/test-providers-native.yml` gains `apple-fm` jobs (Linux stub; macOS with Xcode 26). The new `.github/workflows/publish-apple-fm.yml` publishes darwin/arm64 only, through `.github/actions/native-publish`. `publish-providers.yml` already skips non-wasm crates and needs no change.
- Live-model tests need Apple Intelligence on the runner, which hosted runners lack. They are `#[ignore]` and run manually.

**Docs**
- New `docs/docs/plugins/apple_fm.md`; CHANGELOG "Unreleased" entry.

**Follow-ups**
- querymt-desktop: none required. The provider appears through the agent's model listing once the catalog change above is in (DEV-11); without it the agent skipped `apple_fm` unless its config named a `model`.
