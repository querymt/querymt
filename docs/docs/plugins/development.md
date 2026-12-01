# Plugin Development

This guide provides instructions for developing both **Native** and **Extism (Wasm)** plugins for QueryMT.

---

## Developing Native Plugins

Native plugins are shared libraries (`cdylib`) that run inside the host process. They are meant for providers that cannot be written as Wasm: local inference engines with GPU access (llama.cpp, mistral.rs) and other trusted, performance-critical integrations.

Only serialized data and C function pointers cross the boundary between host and plugin (native plugin **ABI 3**). Host and plugin share no Rust type layout, allocator, standard library instance or async runtime state, so a plugin works with any host of the same ABI version, whichever Rust compiler built either side. A mismatch is a clean load error, never undefined behavior.

!!! note "HTTP providers are Wasm or statically linked"
    Native plugins no longer export `plugin_http_factory`. A provider that only talks HTTP ships as an [Extism (Wasm) plugin](#developing-extism-wasm-plugins) or is linked into the host statically (`PluginRegistry::register_static_http`). See [HTTP providers](#http-providers-wasm-or-statically-linked).

### 1. Prerequisites

-   Rust Toolchain: Install Rust from [rust-lang.org](https://www.rust-lang.org/).

### 2. Project Setup

1.  **Create a new Rust library project**:
    ```bash
    cargo new my_native_plugin --lib
    cd my_native_plugin
    ```

2.  **Update `Cargo.toml`**:

    ```toml
    [package]
    name = "my_native_plugin"
    version = "0.1.0"
    edition = "2024"

    [lib]
    crate-type = ["cdylib"] # Important for shared libraries

    [features]
    default = ["native"]
    native = ["querymt/native-plugin"]

    [dependencies]
    querymt = { version = "0.6", default-features = false }
    async-trait = "0.1"
    serde = { version = "1.0", features = ["derive"] }
    serde_json = "1.0"
    ```

3.  **Keep `panic = "unwind"`** (the default). The plugin shim catches a panic in provider code and reports it as a plugin error for that one call. A plugin built with `panic = "abort"` gets no containment: a panic aborts the host process.

### 3. Implementing the Plugin

Implement `LLMProviderFactory` and the provider traits as for a statically linked provider, then export the factory with `export_native_plugin!`. The macro generates the two exports `querymt_native_plugin_abi` and `querymt_native_plugin`, and everything behind them: the plugin's own async runtime, call bookkeeping, cancellation, flow control, panic containment and log forwarding.

```rust
// src/lib.rs
use async_trait::async_trait;
use querymt::chat::{ChatCall, ChatCapabilities, ChatOutput, ChatProvider, FinishReason};
use querymt::completion::{CompletionProvider, CompletionRequest, CompletionResponse};
use querymt::embedding::EmbeddingProvider;
use querymt::error::LLMError;
use querymt::plugin::{Fut, LLMProviderFactory};
use querymt::LLMProvider;

pub struct MyFactory;

impl LLMProviderFactory for MyFactory {
    fn name(&self) -> &str { "my_provider" }

    fn config_schema(&self) -> String {
        r#"{"type":"object","properties":{"model":{"type":"string"}}}"#.to_string()
    }

    fn from_config(&self, _cfg: &str) -> Result<Box<dyn LLMProvider>, LLMError> {
        Ok(Box::new(MyProvider))
    }

    fn list_models<'a>(&'a self, _cfg: &str) -> Fut<'a, Result<Vec<String>, LLMError>> {
        Box::pin(async { Ok(vec!["my-model".to_string()]) })
    }
}

pub struct MyProvider;

#[async_trait]
impl ChatProvider for MyProvider {
    async fn chat(&self, call: &ChatCall<'_>) -> Result<ChatOutput, LLMError> {
        let text = call.messages.last().map(|m| m.text()).unwrap_or_default();
        Ok(ChatOutput::from_projections(None, Some(format!("echo: {text}")), None, None, Some(FinishReason::Stop)))
    }

    fn capabilities(&self) -> ChatCapabilities { ChatCapabilities::NONE }
}

#[async_trait]
impl CompletionProvider for MyProvider {
    async fn complete(&self, _req: &CompletionRequest) -> Result<CompletionResponse, LLMError> {
        Err(LLMError::NotImplemented("completion".into()))
    }
}

#[async_trait]
impl EmbeddingProvider for MyProvider {
    async fn embed(&self, _input: Vec<String>) -> Result<Vec<Vec<f32>>, LLMError> {
        Err(LLMError::NotImplemented("embeddings".into()))
    }
}

impl LLMProvider for MyProvider {}

// Export the factory. `MyFactory` is created once, when the host loads the library.
#[cfg(feature = "native")]
querymt::export_native_plugin!(MyFactory);
```

`export_native_plugin!(MyFactory, worker_threads = 2)` sets the worker count of the plugin's runtime (see below). The expression is evaluated once per loaded library.

### 4. What the Interface Guarantees

-   **ABI 3, exact match.** The host loads a library only when `querymt_native_plugin_abi()` returns the host's `NATIVE_PLUGIN_ABI` (3). Every other version, and every library without that export, is rejected with an error naming the path and both versions. There is no compatibility window: rebuild plugins against the `querymt` release of the host. A library built for the previous interface (`plugin_factory`, `plugin_http_factory`, `querymt_plugin_api`) is recognised and rejected with a hint to install a plugin built for this host or, for HTTP providers, to use the Wasm plugin.
-   **Own runtime.** Provider operations run on a tokio runtime that belongs to the plugin, so `tokio::spawn` and `Handle::current()` work whichever host thread issued the call. The runtime has at most four worker threads (fewer on machines with fewer CPUs). Use `worker_threads = N` for another count. Blocking work such as model loading runs through `spawn_blocking` (`from_config` does so automatically).
-   **Streams are flow-controlled.** The host holds at most 1024 undelivered chunks per stream. When a consumer falls that far behind, the plugin stops polling the provider's stream until the host has read it down to 256 chunks. A paused stream stays cancellable and loses or reorders nothing. A provider that produces into its own unbounded channel keeps buffering inside the plugin while the stream is paused.
-   **Cancellation.** Dropping a stream or an in-flight call on the host drops the provider's future or stream at its next `.await`. A blocking call that never awaits cannot be cancelled.
-   **Panics are contained.** A panic in a future or stream poll fails that one call with a plugin error that contains the panic message, and the provider stays usable. Panics on threads that the provider spawns itself are outside the shim; the stream then ends with a plugin error.
-   **Providers are released off the host thread.** Dropping a provider on the host returns at once; its destructor runs on the plugin's runtime.
-   **Logging.** `log` records of the plugin are forwarded to the host logger with their level, target and message, limited by the host's maximum level at load time and by `set_plugin_max_log_level`. Do not install your own logger in the plugin.
-   **Never unloaded.** A loaded library stays mapped until the process exits, and loading the same file twice reuses it without a second initialization.

Payloads cross as MessagePack with named fields; binary fields (audio, inline media) travel as MessagePack `bin`. See the [Plugin Interface Specification](interface_spec.md#1-native-plugin-interface) for the details.

### 5. Building the Plugin

Compile your Rust library into a shared object:
```bash
cargo build --release
```
The compiled library will be at `target/release/libmy_native_plugin.so` (or `.dll`/`.dylib`). This is the file you configure in `providers.toml`. A configured `plugin_api` must equal the host's ABI version (see [Configuration](configuration.md)).

### 6. Measuring the Native Interface

The workspace crate `crates/native-plugin-fixture` holds a deterministic test plugin and a benchmark of the native interface. It needs no model files, GPU, network access or credentials, and runs on Linux, macOS and Windows. Every case runs on three paths with the same provider and payloads: `in_process` (called directly), `codec_only` (every request, result and chunk encoded and decoded as the native interface does) and `native` (the plugin library loaded through `PluginRegistry` and `NativeLoader`). The cost of serialization is `codec_only` minus `in_process`; the cost of the channel is `native` minus `codec_only`.

Run the benchmark (criterion; `-- --test` runs every case once, with the result equality checks, without timing):

```sh
cargo bench -p querymt-native-plugin-fixture --features bench-support --bench native_abi
```

Print tail latency (p50, p90, p99 and maximum over 1000 calls) and bandwidth (MiB/s) as Markdown tables:

```sh
cargo run --release -p querymt-native-plugin-fixture --features bench-support --example native_abi_report
```

Both commands time only a plugin built with optimizations and stop with an error that names the plugin file otherwise. They build the plugin themselves; set `QMT_NATIVE_FIXTURE_PATH` to time a plugin you built yourself (`cargo build --release -p querymt-native-plugin-fixture`).

---

## HTTP Providers: Wasm or Statically Linked

A provider that only builds HTTP requests and parses responses implements `HTTPLLMProviderFactory` and the `HTTP*Provider` traits. It reaches the host in one of two ways:

-   as an [Extism (Wasm) plugin](#developing-extism-wasm-plugins), with the `impl_extism_http_plugin!` macro;
-   statically linked into the host, registered with `PluginRegistry::register_static_http` (the `create_http_factory()` function of the provider crates).

The provider crates keep a `native` feature for the static-link tests; it exports nothing.

```rust
// src/lib.rs
use querymt::plugin::http::HTTPLLMProviderFactory;
use querymt::chat::http::HTTPChatProvider;
use querymt::completion::http::HTTPCompletionProvider;
use querymt::embedding::http::HTTPEmbeddingProvider;
use querymt::{
    HTTPLLMProvider, CompletionRequest, CompletionResponse,
    ChatMessage, ChatResponse, Tool, ToolCall, LLMError
};
use serde::{Serialize, Deserialize};
use schemars::{JsonSchema, schema_for};
use std::collections::HashMap;
use std::error::Error;

// 1. Define your plugin's configuration structure
#[derive(Serialize, Deserialize, JsonSchema, Clone, Debug)]
pub struct MyPluginConfig {
    pub api_key: String,
    pub model_name: Option<String>,
    #[serde(default = "default_base_url")]
    pub base_url: String,
}
fn default_base_url() -> String { "https://api.examplellm.com/v1".to_string() }

// 2. Define your provider struct. It holds the config.
#[derive(Clone)]
pub struct MyProvider {
    config: MyPluginConfig,
}

// 3. Implement the core HTTP provider traits for your provider struct.
// This defines how to build requests and parse responses.
impl HTTPChatProvider for MyProvider {
    // ... implement prepare_chat_request() and parse_chat() ...
    fn prepare_chat_request(&self, call: &ChatCall<'_>, _stream: bool) -> Result<PreparedChatRequest, LLMError> { /* ... */ Ok(PreparedChatRequest::stateless(http::Request::default())) }
    fn parse_chat(&self, resp: http::Response<Vec<u8>>, _context: serde_json::Value) -> Result<ChatOutput, LLMError> { /* ... */ Ok(ChatOutput::default()) }
}
impl HTTPEmbeddingProvider for MyProvider { /* ... */
    fn embed_request(&self, inputs: &[String]) -> Result<http::Request<Vec<u8>>, LLMError> { Ok(http::Request::default()) }
    fn parse_embed(&self, resp: http::Response<Vec<u8>>) -> Result<Vec<Vec<f32>>, Box<dyn Error>> { Ok(vec![]) }
}
impl HTTPCompletionProvider for MyProvider { /* ... */
    fn complete_request(&self, req: &CompletionRequest) -> Result<http::Request<Vec<u8>>, LLMError> { Ok(http::Request::default()) }
    fn parse_complete(&self, resp: http::Response<Vec<u8>>) -> Result<CompletionResponse, Box<dyn Error>> { Ok(CompletionResponse{text:"...".into()}) }
}

// This blanket impl turns your provider struct into an HTTPLLMProvider
impl HTTPLLMProvider for MyProvider {}

// 4. Implement the factory, which knows how to create your provider.
pub struct MyFactory;

impl HTTPLLMProviderFactory for MyFactory {
    fn name(&self) -> &str {
        "My Native HTTP Plugin"
    }

    fn config_schema(&self) -> serde_json::Value {
        serde_json::to_value(schema_for!(MyPluginConfig)).unwrap()
    }

    fn from_config(&self, cfg: &serde_json::Value) -> Result<Box<dyn HTTPLLMProvider>, Box<dyn Error>> {
        let config: MyPluginConfig = serde_json::from_value(cfg.clone())?;
        let provider = MyProvider { config };
        Ok(Box::new(provider))
    }

    // Implement list_models_request, parse_list_models, api_key_name...
    fn list_models_request(&self, cfg: &serde_json::Value) -> Result<http::Request<Vec<u8>>, LLMError> { Ok(http::Request::default()) }
    fn parse_list_models(&self, resp: http::Response<Vec<u8>>) -> Result<Vec<String>, Box<dyn Error>> { Ok(vec![]) }
}

```

#### Honouring per-request generation options (optional)

Callers can override `max_tokens` and `reasoning_effort` for one request (see [Chat Interactions](../core/chat.md#per-request-generation-options)). `HTTPChatProvider::prepare_chat_request` receives the whole `ChatCall`, so a plugin applies `call.options` while building the request, and reports what it honours from `capabilities()`. Streaming and non-streaming requests are built by the same function, keyed by `stream`.

```rust
use querymt::chat::{ChatCall, ChatCapabilities, GenerationOptionSupport};
use querymt::chat::http::{HTTPChatProvider, PreparedChatRequest};

impl HTTPChatProvider for MyProvider {
    // ... parse_chat(resp, context) and chat_stream_parser(context) as above ...

    fn capabilities(&self) -> ChatCapabilities {
        ChatCapabilities::NONE
            .with_streaming(true)
            .with_options(GenerationOptionSupport::ALL) // or only the fields you honour
    }

    fn prepare_chat_request(
        &self,
        call: &ChatCall<'_>,
        stream: bool,
    ) -> Result<PreparedChatRequest, LLMError> {
        // Apply the overrides to a copy of the config, then build the request
        // as usual, so configured and per-request values share one code path.
        let mut cfg = self.clone();
        if let Some(max_tokens) = call.options.max_tokens {
            cfg.max_tokens = max_tokens;
        }
        cfg.stream = Some(stream);
        Ok(PreparedChatRequest::stateless(cfg.build_request(call.messages, call.tools)?))
    }
}
```

Guidelines:

*   Do not mutate `self`. An override must never leak into the next request.
*   Re-derive anything that depends on an overridden value. For example, Anthropic fits its thinking budget to `max_tokens`, so it recomputes the budget after applying the override.
*   Requests built without options must stay byte-identical to before.

#### Extism plugin contract

Extism plugins built with `impl_extism_http_plugin!` export `prepare_chat_request`, `parse_chat_response`, the stream-parser functions and `capabilities`. The host checks `prepared_chat_contract_version`; a plugin built against an older contract fails with "rebuild the plugin". Rebuild plugins after upgrading `querymt`.

## Developing Extism (Wasm) Plugins

Extism plugins provide security and portability by running in a Wasm sandbox.

### 1. Prerequisites

-   Rust Toolchain: Install Rust from [rust-lang.org](https://www.rust-lang.org/).
-   Wasm Target: Add the Wasm target: `rustup target add wasm32-wasip1`.

### 2. Project Setup

1.  **Create a new Rust library project**:
    ```bash
    cargo new my_extism_plugin --lib
    cd my_extism_plugin
    ```

2.  **Update `Cargo.toml`**:
    ```toml
    [package]
    name = "my_extism_plugin"
    # ...

    [lib]
    crate-type = ["cdylib"]

    [dependencies]
    extism-pdk = "1.0.0"
    serde = { version = "1.0", features = ["derive"] }
    serde_json = "1.0"
    schemars = "0.8"
    querymt = { path = "../../..", features = ["extism_plugin"] } # Note the feature

    [profile.release]
    lto = true
    opt-level = 'z'
    strip = true
    ```

### 3. Implementing the Plugin

The easiest way to create an HTTP-based Wasm plugin is using the `impl_extism_http_plugin!` macro. The implementation logic for the HTTP traits is identical to the native plugin example, but it's all wrapped in the macro.

```rust
// src/lib.rs
use querymt::plugin::extism_impl::impl_extism_http_plugin;
use querymt::chat::http::HTTPChatProvider;
use querymt::plugin::http::HTTPLLMProviderFactory;
// ... other trait imports

// 1. Define your config struct (same as native example)
#[derive(serde::Serialize, serde::Deserialize, schemars::JsonSchema, Clone, Debug)]
pub struct MyPluginConfig { /* ... */ }
// ... with default_base_url() function

// 2. Implement the HTTP provider traits for your config struct
impl HTTPChatProvider for MyPluginConfig { /* ... */ }
// ... HTTPEmbeddingProvider, HTTPCompletionProvider ...

// 3. Create a marker struct for your factory logic
struct MyPluginFactory;

// 4. Implement the factory trait for the marker struct
impl HTTPLLMProviderFactory for MyPluginFactory { /* ... */ }

// 5. Use the macro to export all necessary Extism functions
impl_extism_http_plugin!(
    config = MyPluginConfig,
    factory = MyPluginFactory,
    name = "My Example Extism HTTP Plugin"
);
```

### 4. Building the Plugin

Compile your Rust library to Wasm:
```bash
cargo build --target wasm32-wasip1 --release
```
The Wasm file will be at `target/wasm32-wasip1/release/my_extism_plugin.wasm`. This is the file you configure in `plugins.toml`.
