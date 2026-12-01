# Proposal

## Why

Native provider plugins (llama-cpp, mrs, izwi) are shared libraries that hand Rust trait objects, `String`s, `Vec`s, futures and streams to the host. Rust gives none of these a stable layout across compiler versions, so a plugin built with a different rustc than the host can crash or corrupt memory. This has happened in practice.

Nothing detects the mismatch. The only check is a hand-bumped `NATIVE_PLUGIN_API = 2`. CI installs a floating `stable` toolchain for host and plugins separately, and the Nix host uses a toolchain fixed by `flake.lock`.

Publishing makes mismatches likely too. Every push to `main` overwrites the version tags (`<version>`, `<version>-<feature>`) of native and Wasm plugins, so no tag names a release's artifacts for good. The docs also use `:latest` in every example, and `latest` is the newest `main` build. A released host therefore routinely pulls a plugin built later, from different source, by a different compiler.

The goal: a 0.6.x host loads any 0.6.x plugin published for its ABI, whichever compiler built either side. Breaking changes are allowed; they show up as an explicit ABI version bump and a clear load error, never as memory corruption. Backward compatibility with ABI 2 plugins, older mesh peers and older caches is not a goal.

## What Changes

- **BREAKING (native plugin interface): replace the trait-object boundary with a C-ABI boundary that passes only serialized bytes.**
  - The plugin exports two C functions: `querymt_native_plugin_abi()` and `querymt_native_plugin()`. The second returns a `#[repr(C)]` table of function pointers.
  - Requests and results cross as serialized bytes (MessagePack) through borrowed buffers. Results, stream chunks, errors and logs come back through C callbacks, which decode them in place.
  - No Rust type layout, allocator, `std` copy or async runtime is shared between host and plugin.
  - The ABI version starts at 3. Host and plugin must match exactly; there is no compatibility window.
- **Streams are flow-controlled.** The host holds at most 1024 undelivered chunks per stream. It pauses the plugin's stream when a consumer falls that far behind and resumes it once the consumer has caught up.
- **BREAKING: plugin authors use one export macro.** Plugins export through `querymt::export_native_plugin!(factory)` behind a new `native-plugin` feature, and keep implementing `LLMProviderFactory` and `LLMProvider` unchanged.
  - The macro's shim runs provider calls on a tokio runtime that the plugin owns, with at most four worker threads by default.
  - It catches panics and turns them into plugin errors.
  - It forwards cancellation from the host to the running call.
  - It forwards logs to the host, and follows a log level the host sets after load.
  - It releases a dropped provider on the plugin's runtime, so the host thread that dropped it does not wait.
- **Native providers report their output provenance** to the host, as stated when the provider is created.
- **BREAKING (Rust API): remove the old export surface from `querymt::plugin`.** Removed:
  - the exported symbols `plugin_factory`, `plugin_http_factory`, `querymt_plugin_api`, `querymt_plugin_name` and `plugin_init_logging`;
  - the public types `FactoryCtor`, `HTTPFactoryCtor`, `LogCallbackFn`, `PluginInitLoggingFn`, the `plugin_log` module and `NATIVE_PLUGIN_API`;
  - `NATIVE_PLUGIN_ABI` replaces `NATIVE_PLUGIN_API`.
- **BREAKING: HTTP providers can no longer be loaded as native shared libraries.** The 14 HTTP providers (anthropic, openai, …) lose their `plugin_http_factory` export. They are still distributed as Wasm (Extism) plugins and can still be linked statically (`register_static_http`).
- **BREAKING (mesh wire): binary payload fields are sent as MessagePack `bin`.** This covers inline media, transcription audio, speech audio and cloned-voice reference audio. A mesh peer built before this change cannot decode inline media or cloned-voice audio sent by a new peer. No negotiation is added; all peers of a mesh upgrade together. JSON payloads (Extism, stored session history) keep their shape.
- **The host never unloads a native plugin library**, and initializes each library once per process. Providers, in-flight calls and streams can therefore never outlive the library's code.
- **New benchmark target for the native interface.** It runs without models, GPU or network. Every case runs on three paths, so the cost of serialization and the cost of the channel can be told apart: in process, in process with encoding and decoding, and through the loaded plugin. It reports:
  - call latency, including the time the calling host thread is busy;
  - the cost of long conversation histories;
  - stream throughput, alone and for concurrent streams, and throughput of concurrent calls;
  - request and response bandwidth (MiB/s) for text and binary payloads;
  - MessagePack against JSON on the same payloads;
  - a report command that prints p50, p90, p99 and maximum latency and MiB/s as Markdown tables.
- **Release artifacts are no longer overwritten, for native and Wasm plugins.** The aliases keep their meaning: `stable*` is the newest release and `latest*` the newest `main` build.
  - Only release (`v*`) builds write the version tags (`<version>`, `<version>-<feature>`, `<version>-<os>-<arch>-<feature>`) and `stable*`.
  - Builds from `main` write `latest*` and new immutable revision tags (`<version>-dev.<sha7>*`). They no longer write the plain version tags.
  - **BREAKING (artifact tags):** the unversioned per-platform tags (`<os>-<arch>-<feature>`) are no longer published. Both channels overwrote them.
- **Native artifacts carry their real ABI version** in the `mt.query.plugin.api` annotation (today it is hardcoded) and their source revision in a new `mt.query.plugin.revision` annotation.
- **The host checks the ABI before it downloads a native plugin.**
  - It rejects an artifact whose ABI annotation differs from its own. The error names the version tag to pin, for example `ghcr.io/querymt/llama-cpp:0.6.0-metal` on a 0.6.0 host.
  - A cached artifact for another ABI is pulled again instead of loaded.
  - A failed plugin update keeps the cached plugin.
- **The docs recommend `stable*` for release hosts** and `latest*` for nightly hosts. Today every example uses `:latest`.
- **CI proves the compiler independence:** a fixture plugin built with the `beta` toolchain, and one built with randomized type layout, are loaded by a host test built with `stable`. The interface's `unsafe` code runs under Miri.

## Non-goals

- Running plugins in a separate process. A ggml `abort()` still ends the host process. The byte-based ABI keeps this possible later.
- Any compatibility window between ABI versions, or loading plugins built for ABI 2.
- Compatibility with mesh peers built before this change for binary payloads.
- Pinning an exact Rust toolchain. Once this lands, compiler versions no longer affect compatibility.
- Forwarding `tracing` spans from plugins to the host. Only `log` records are forwarded, as today.
- API-key resolvers (`set_key_resolver`) for native providers. None of the three native providers use them.
- Changing the Extism (Wasm) host/plugin contract or its contract versions.
- Benchmarking through the Extism interface. It only hosts HTTP-shaped providers, so a deterministic test provider cannot run through it offline. The benchmark compares the two serialization formats instead.
- Backpressure into a provider's own producer thread. Flow control stops the plugin shim from pulling chunks; llama-cpp's generation thread keeps its own unbounded channel.
- Choosing a plugin tag from the host's version. A reference is pulled as written, and one without a tag keeps meaning `latest`.
- A floating `<major>.<minor>` alias. Staying on one minor line means naming each patch release.
- Changing what the `stable*` and `latest*` aliases mean, or the provider index files (`stable.json`, `latest.json`, `<version>.json`).
- Deleting existing tags from the registry.
- Simplifying izwi's or mrs's own runtime handling beyond what the new shim makes unnecessary.

## Capabilities

### New Capabilities
- `native-plugin-abi`: how the host loads native provider plugins and calls them through a compiler-independent, versioned C interface:
  - the handshake and its errors;
  - factory and provider operations, streaming, flow control and cancellation;
  - error and panic handling, logging, and library and provider lifetime.
- `native-plugin-benchmarks`: a benchmark target and a report that measure latency, throughput and bandwidth of the native plugin interface against an in-process baseline, and split serialization cost from channel cost.
- `plugin-artifact-distribution`: which OCI tags and annotations release and `main` builds publish for provider plugins, and how the host rejects or replaces ABI-incompatible native artifacts and keeps its cache through a failed update.

### Modified Capabilities
- `chat-output-roundtrip`:
  - the requirement "Compatibility failures are explicit" loses its sentence on native plugins ("checked under the coordinated build/version contract");
  - a new requirement, "Native plugin compatibility is checked by the ABI handshake", replaces that sentence. It also requires structured output to cross the native boundary in the same serialized form used by other transports.

## Impact

- **Packages and features:**
  - `querymt`: `native` feature (host loader, proxies), `extism_host` feature (ABI check and cache handling in the OCI downloader) and a new `native-plugin` feature (export macro and plugin-side shim). Gains an optional `rmp-serde` dependency, gated behind `native` and `native-plugin` only, so `wasm32-wasip1` provider builds are unaffected. Gains `serde_bytes` (always on).
  - `qmt-llama-cpp`, `qmt-mrs`, `qmt-izwi`: `native` feature (export through the macro).
  - `qmt-alibaba`, `qmt-anthropic`, `qmt-codex`, `qmt-deepseek`, `qmt-google`, `qmt-groq`, `qmt-kimi-code`, `qmt-mistral`, `qmt-moonshot`, `qmt-ollama`, `qmt-openai`, `qmt-openrouter`, `qmt-xai`, `qmt-zai`: `native` feature (export removed; the feature stays for static linking and tests).
  - New unpublished workspace crate `querymt-native-plugin-fixture` (test plugin, integration tests, benchmark, report), with feature `bench-support`.
  - `querymt-agent-runtime`: one new parse test for `plugin_api` in profile provider requirements; no behavior change.
  - `querymt-workspace-hack`: regenerated.
  - Recompile only, no source changes: `querymt-py` (uses `querymt/desktop`), `querymt-cli`, `querymt-agent` and `querymt-remote`. `querymt-mobile-ffi` does not enable `native` and is unaffected.
- **Public Rust API:** the removals listed under What Changes. New: `export_native_plugin!`, `NATIVE_PLUGIN_ABI` and `plugin::host::native::set_plugin_max_log_level`. **BREAKING.**
- **Provider wire shapes:**
  - The native plugin boundary changes from Rust trait objects to MessagePack payloads. **BREAKING:** plugins built for ABI 2 are rejected.
  - The Extism contract is unchanged.
  - The mesh/remote wire changes for binary fields (`bin` instead of an integer array). **BREAKING** for mixed-version meshes, as described under What Changes.
- **Config:**
  - `[[providers]] path` is unchanged: a reference is pulled as written, and one without a tag means `latest`.
  - `[[providers]] plugin_api` and `[profile.providers.<name>] plugin_api` keep their meaning: the required native ABI, which must equal the host's. The only accepted value becomes 3.
- **Artifact tags:** version tags are written by release builds only, `<version>-dev.<sha7>*` is new for `main` builds, and `stable*` and `latest*` keep their meaning. Applies to native and Wasm. **BREAKING:** the unversioned per-platform tags are retired. The provider index (`repo.query.mt`) is unchanged.
- **CI:** `native-publish`, `native-create-manifests`, `publish-llama-cpp`, `publish-mrs`, `publish-izwi` and `publish-providers` change their tag logic and annotations; a cross-toolchain check, a randomized-layout check and a Miri job are added to `test-querymt`; new release-script tests.
- **Docs:** `docs/docs/plugins/{interface_spec,development,configuration,oci_plugins}.md`, `docs/docs/core/{available-providers,providers}.md`, `providers.example.toml`, and "Unreleased" entries in `CHANGELOG.md`.
- **Not affected:** session DB schema, ACP, hooks/middleware, typeshare types and Python binding APIs. No querymt-desktop UI follow-up is needed, and `querymt-gpui` does not load native plugins.
