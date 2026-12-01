# Plugin Interface Specification

To be compatible with QueryMT, a plugin must conform to a specific interface. The interface differs depending on whether you are building a **Native Plugin** (a shared library) or an **Extism Plugin** (a Wasm module).

---

## 1. Native Plugin Interface

Native plugins are Rust `cdylib` crates (any language that can export C symbols works in principle) that export a **versioned C function table**. Only integers, pointers and `extern "C"` function pointers cross the boundary; requests, results and stream chunks travel as MessagePack bytes. Host and plugin therefore share no Rust type layout, allocator or runtime, and the host can load a plugin built by any compiler release.

Plugin authors do not write these exports by hand: `querymt::export_native_plugin!` generates them (see the [Development Guide](development.md#developing-native-plugins)). This section describes what the generated code and the host agree on.

### The ABI rule

The ABI version is `NATIVE_PLUGIN_ABI` (**3**), defined in `crates/querymt/src/plugin/mod.rs`. Host and plugin must report exactly the same version; there is no compatibility window. The version is bumped whenever the function table, an operation, a status or `emit` code, or the meaning of any payload changes so that an existing peer can no longer decode it. A new optional field does not require a bump. The test `native_wire_encoding_snapshot` pins the wire encoding and fails on any change.

### Exports

A native plugin exports exactly two symbols:

```rust
extern "C" fn querymt_native_plugin_abi() -> u32;                  // == NATIVE_PLUGIN_ABI
extern "C" fn querymt_native_plugin() -> *const QmtNativePlugin; // static table
```

The host reads the ABI version first and calls nothing else of a library that reports another version (or none). It then reads the table's size, rejects a table smaller than its own, and calls `init` once per process and library file.

| Table entry | Purpose |
|---|---|
| `init(host)` | Hands the plugin the host's log callback and maximum log level; builds the plugin runtime. |
| `call(target, op, call_id, request, sink)` | Starts an operation. `target` is `0` for the factory, otherwise a provider handle returned by `OPEN`. |
| `cancel(call_id)` | Cancels a running call. Unknown IDs are ignored. |
| `resume(call_id)` | Resumes a paused stream. Unknown IDs are ignored. |
| `close(provider)` | Releases a provider; returns at once and drops it on the plugin's runtime. |
| `set_max_log_level(level)` | Changes the level up to which the plugin forwards log records. |

Operations: `DESCRIBE`, `LIST_MODELS`, `OPEN` (factory) and `CHAT`, `CHAT_STREAM`, `COMPLETE`, `EMBED`, `TRANSCRIBE`, `SPEECH`, `CALL_TOOL` (provider). An unknown operation completes with a not-implemented error.

### Calls and callbacks

Every `QmtBytes` (pointer and length) is borrowed for the duration of the call or callback that receives it; each side decodes what it keeps, so no memory is ever freed across the boundary. A call reports through its sink:

-   `emit(ctx, item) -> u32` delivers one stream item. It returns `0` to continue, `1` to stop (the plugin cancels the call) or `2` to pause (the item was accepted; the plugin delivers nothing more until `resume`).
-   `done(ctx, status, payload)` ends the call **exactly once**: `OK` (payload is the result), `ERROR` (an `LLMErrorPayload`), `PANIC` (the panic message) or `CANCELLED`. `done` may run before `call` returns.

Callbacks may run on any plugin thread and never block or unwind.

### Streams are flow-controlled

The host holds at most 1024 undelivered chunks per stream. At that point `emit` returns `2`, and the plugin stops producing for that call. The host calls `resume` once 256 or fewer chunks remain. A paused call stays cancellable.

### Errors, panics and logs

-   Errors keep their kind and details (message, HTTP status, provider failure kind and code, retry-after delay) as `LLMErrorPayload`.
-   Plugins are built with `panic = "unwind"`. The shim catches a panic in any entry point or provider future and reports it as `PANIC`; a panic never unwinds into the host. The host likewise catches panics in its callbacks.
-   Log records are forwarded as level, target and message through the host's log callback.

### Factory and provider traits

The exported factory implements `querymt::plugin::LLMProviderFactory`; its providers implement `querymt::LLMProvider`. HTTP-shaped providers (`HTTPLLMProviderFactory`) are **not** native plugins any more: ship them as Wasm plugins (section 2) or link them statically.

---

### `HTTPLLMProviderFactory` Trait Methods

HTTP providers (Wasm or statically linked) implement these methods:

-   `name() -> &str`: Returns the display name of the provider.
-   `config_schema() -> Value`: Returns a `serde_json::Value` representing the JSON schema for the provider's configuration.
-   `from_config(&Value) -> Result<Box<dyn HTTPLLMProvider>, Box<dyn Error>>`: Validates the user's configuration and creates an instance of your provider struct that implements the `HTTPLLMProvider` trait.
-   `list_models_request(&Value) -> Result<Request<Vec<u8>>, LLMError>`: Constructs an `http::Request` to fetch the list of available models.
-   `parse_list_models(Response<Vec<u8>>) -> Result<Vec<String>, Box<dyn Error>>`: Parses the `http::Response` from the models list request into a vector of model names.
-   `api_key_name() -> Option<String>`: (Optional) Returns the name of an environment variable for an API key.
-   `account_request(&str) -> Result<Option<Request<Vec<u8>>>, LLMError>`, `parse_account(Response<Vec<u8>>) -> Result<ProviderAccount, LLMError>` and `account_hosts() -> Vec<String>`: (Optional) Report plan, usage limits and credits for the credential in the configuration. See [Account snapshots](#3-account-snapshots).

Your provider struct created in `from_config` will then need to implement `HTTPChatProvider`, `HTTPEmbeddingProvider`, and `HTTPCompletionProvider`. See the [Development Guide](development.md#http-providers-wasm-or-statically-linked) for a full example.

---

## 2. Extism (Wasm) Plugin Interface

Extism plugins are Wasm modules that export a set of functions that the host calls. Data is passed between the host and plugin as JSON-encoded byte arrays. The `impl_extism_http_plugin!` macro can generate all of these exports for you.

### Core Exported Functions

1.  **`name() -> String`**: Returns the human-readable name of the plugin.
2.  **`api_key_name() -> Option<String>`**: Returns the name of an environment variable for an API key.
3.  **`config_schema() -> String`**: Returns a JSON string representing the JSON Schema for the plugin's configuration.
4.  **`from_config(config: Json<YourConfigType>) -> Result<Json<YourConfigType>, Error>`**: Validates the plugin-specific configuration.
5.  **`list_models(config: Json<serde_json::Value>) -> Result<Json<Vec<String>>, Error>`**: Dynamically lists available models, usually by making an HTTP request from within the Wasm module.
6.  **`base_url() -> String`**: Returns the default base URL for the provider, used by the host to configure network access for the sandbox.

### LLM Operation Functions

These functions handle the core LLM tasks. Their inputs are wrapper structs that bundle the configuration with the request data.

7.  **`chat(input: ExtismChatRequest<YourConfigType>) -> Result<Json<ExtismChatResponse>, Error>`**: Handles chat completion requests.
8.  **`embed(input: ExtismEmbedRequest<YourConfigType>) -> Result<Json<Vec<Vec<f32>>>, Error>`**: Generates embeddings.
9.  **`complete(input: ExtismCompleteRequest<YourConfigType>) -> Result<Json<CompletionResponse>, Error>`**: Handles text completion.

### Optional Speech Functions

These exports are optional. If absent, the host will treat the capability as unsupported.

10. **`transcribe(input: ExtismSttRequest<YourConfigType>) -> Result<Json<ExtismSttResponse>, Error>`**: Speech-to-text transcription.

11. **`speech(input: ExtismTtsRequest<YourConfigType>) -> Result<Json<ExtismTtsResponse>, Error>`**: Text-to-speech synthesis.

### Optional Account Functions

Generated by `impl_extism_http_plugin!`. A plugin built without them answers every account query as unsupported.

12. **`account_request(input: Json<ExtismAccountRequest>) -> Result<Json<Option<SerializableHttpRequest>>, Error>`**: Builds the account request for the resolved configuration, or `null` when this credential has no account data.
13. **`parse_account_response(input: Json<ExtismAccountParseRequest>) -> Result<Json<ProviderAccount>, Error>`**: Maps the success response to a snapshot.
14. **`account_hosts() -> Json<Vec<String>>`**: Hosts besides the base-URL host that account requests may target. Initial account requests must use HTTPS, unless they target the exact origin of an explicitly configured HTTP `base_url`.

See [Data Structures](data_structures.md) for details on the `Extism*` request/response types.

## 3. Account snapshots

A provider can report what it knows about the credential it runs under: an optional `plan`, a list of usage `limits` and optional `credits`. Clients read the result through the `querymt/auth/account` ACP method.

```json
{
  "plan": "pro",
  "limits": [
    {"id": "primary", "used_percent": 42.0, "window_seconds": 604800, "resets_at": 1795798467, "reached": false},
    {"id": "weekly:Api", "scope": "Api", "used_percent": 15.0, "reached": false}
  ],
  "credits": {"balance": "12.34", "currency": "USD", "unlimited": false}
}
```

-   `used_percent` is never negative and may exceed 100. `resets_at` is Unix seconds (UTC). `reached` is the provider's own blocking flag, or `used_percent >= 100`. `balance` is a decimal string.
-   Build values with `ProviderAccount::new()`, `UsageLimit::new(id, percent)` and `CreditBalance::new()` and their `with_*` methods; the structs are `#[non_exhaustive]`. `querymt::plugin::account::parse_rfc3339_utc` converts UTC RFC 3339 timestamps.
-   **Decline per credential.** Return `Ok(None)` from `account_request` when the configured credential has no account data, for example an API key on a provider that reports usage only for subscription logins. The host performs the request; a non-success status is classified like model listing, so `parse_account` only sees success responses.
-   **Tolerate missing fields.** Account endpoints are often undocumented. Treat every mapped field as optional, so a dropped field removes one value instead of failing the snapshot, and return `LLMError::ResponseFormatError` (with an empty `raw_response`) only for a body that is not the expected JSON shape. Response bodies can contain personal data and must not be echoed in errors.
-   **Hosts.** For Wasm plugins the host issues an account request only to an allowed host (the base-URL host or `[providers.config].allowed_hosts`) or to a host returned by `account_hosts()`. Declare a host there only when the account endpoint is not on the base-URL host; declared hosts are used for account requests only and do not widen what the plugin itself may reach.
