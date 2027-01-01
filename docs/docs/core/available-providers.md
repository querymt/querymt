# Available Providers

QueryMT ships WASM plugins for remote HTTP APIs and local HTTP services, and native plugins for local inference on your hardware. This page covers how to configure each type, how to pick the right build variant for your hardware, and provides copy-pasteable configuration recipes.

For tested providers and how to set them up, see [External Providers](external-providers.md).

---

## Provider Repository (`repo.query.mt`)

QueryMT maintains an always-up-to-date provider repository at **[`https://repo.query.mt`](https://repo.query.mt)**.

- **[`latest.json`](https://repo.query.mt/latest.json)** — updated on every push to `dev` (default)
- **[`stable.json`](https://repo.query.mt/stable.json)** — updated on every tagged release

If no providers config exists at `~/.qmt/providers.toml` (or `.json` / `.yaml`), QueryMT automatically fetches `latest.json` and caches it to `~/.qmt/providers.json` on first run.

```sh
# Refresh to the latest provider list
qmt update
```

Override the source URL:

```sh
QMT_PROVIDERS_URL=https://repo.query.mt/stable.json qmt update
```

!!! note
    The provider repository currently covers **WASM providers only**. Native providers must be configured manually in your providers config.

---

## WASM Providers (API-based)

WASM providers call HTTP APIs (remote services or a local server). They are sandboxed WebAssembly modules that run on any platform. Plugins listed in the provider repository do not need a manual `providers.toml` entry unless you want to pin a version or customise settings.

| Name | Description | API Key Env Var |
|---|---|---|
| `alibaba` | Alibaba Cloud Qwen models (OpenAI-compatible) | `ALIBABA_API_KEY` |
| `anthropic` | Anthropic Claude models | `ANTHROPIC_API_KEY` |
| `codex` | OpenAI Codex / coding-optimised models | OAuth (`qmt auth login codex`) |
| `deepseek` | DeepSeek models (OpenAI-compatible) | `DEEPSEEK_API_KEY` |
| `google` | Google Gemini models | `GEMINI_API_KEY` |
| `groq` | Groq-hosted models (OpenAI-compatible) | `GROQ_API_KEY` |
| `kimi-code` | Kimi Code specialised coding model | OAuth (`qmt auth login kimi-code`) |
| `mistral` | Mistral AI models | `MISTRAL_API_KEY` |
| `moonshot` | Moonshot AI Kimi models (OpenAI-compatible) | `MOONSHOT_API_KEY` |
| `ollama` | Ollama local server (Ollama HTTP API) | `OLLAMA_API_KEY` (optional) |
| `openai` | OpenAI GPT / o-series models | `OPENAI_API_KEY` |
| `openrouter` | OpenRouter multi-provider gateway | `OPENROUTER_API_KEY` |
| `xai` | xAI Grok models (OpenAI-compatible) | `XAI_API_KEY` |
| `zai` | Z.AI GLM models (OpenAI-compatible) | `ZAI_API_KEY` |

### Minimal WASM configuration

You only need to specify a provider if you want to override defaults or pin a version. Most users can skip this entirely.

=== "anthropic"
    ```toml
    [[providers]]
    name = "anthropic"
    path = "oci://ghcr.io/querymt/anthropic:stable"
    ```

=== "openai"
    ```toml
    [[providers]]
    name = "openai"
    path = "oci://ghcr.io/querymt/openai:stable"
    ```

=== "google"
    ```toml
    [[providers]]
    name = "google"
    path = "oci://ghcr.io/querymt/google:stable"
    ```

=== "mistral"
    ```toml
    [[providers]]
    name = "mistral"
    path = "oci://ghcr.io/querymt/mistral:stable"
    ```

=== "groq"
    ```toml
    [[providers]]
    name = "groq"
    path = "oci://ghcr.io/querymt/groq:stable"
    ```

=== "ollama"
    ```toml
    [[providers]]
    name = "ollama"
    path = "oci://ghcr.io/querymt/ollama:stable"
    ```

=== "openrouter"
    ```toml
    [[providers]]
    name = "openrouter"
    path = "oci://ghcr.io/querymt/openrouter:stable"
    ```

=== "alibaba"
    ```toml
    [[providers]]
    name = "alibaba"
    path = "oci://ghcr.io/querymt/alibaba:stable"
    ```

=== "moonshot"
    ```toml
    [[providers]]
    name = "moonshot"
    path = "oci://ghcr.io/querymt/moonshot:stable"
    ```

=== "kimi-code"
    ```toml
    [[providers]]
    name = "kimi-code"
    path = "oci://ghcr.io/querymt/kimi-code:stable"
    ```

=== "xai"
    ```toml
    [[providers]]
    name = "xai"
    path = "oci://ghcr.io/querymt/xai:stable"
    ```

=== "codex"
    ```toml
    [[providers]]
    name = "codex"
    path = "oci://ghcr.io/querymt/codex:stable"
    ```

---

## Native Providers (local inference)

Native providers run LLMs **locally on your machine**. They are distributed as platform-specific shared libraries (`.so` / `.dylib` / `.dll`) packaged into OCI images. Unlike WASM providers, QueryMT resolves native providers at download time by inspecting the OCI image index for a manifest that matches your OS and architecture. If a match is found, the native library is downloaded; if not, QueryMT falls back to the WASM variant if one exists.

There are four native providers:

| Name | Underlying engine | Description |
|---|---|---|
| `llama-cpp` | [llama.cpp](https://github.com/ggerganov/llama.cpp) | GGUF models, vision support, broad hardware compatibility |
| `izwi` | [izwi-core](https://github.com/agentem-ai/izwi) | Efficient local inference with Flash Attention |
| `mrs` | [mistral.rs](https://github.com/EricLBuehler/mistral.rs) | High-performance inference for Mistral and compatible architectures |
| `vllm_cpp` | [vllm.cpp](https://github.com/localai-org/vllm.cpp) | vLLM-style scheduler for safetensors and GGUF models; built from source, no image yet ([details](#vllm_cpp)) |

!!! warning "Native providers must be configured manually"
    Native providers are not included in the `repo.query.mt` provider repository. You must add them to your `~/.qmt/providers.toml` explicitly.

### Tag channels and pinning

Every plugin image is published under tags that name a channel:

| Tag | Meaning |
|---|---|
| `stable*` | The newest **release**. This is the recommendation for release hosts, and what the recipes below use. |
| `latest*` | The newest build of the `dev` branch. Use it with nightly hosts. Wasm plugins are rebuilt on every change to `dev`; native plugins (llama-cpp, mrs, izwi) nightly, so their `latest*` can be up to a day behind. |
| `<version>*` (e.g. `0.6.0-metal`) | One release, for good. Written by the release build only and never overwritten. |
| `<version>-dev.<sha7>*` | One commit of `dev`. For native plugins, only the commits a nightly build ran on. |

`*` stands for the feature suffix described below (`stable`, `stable-metal`, `0.6.0`, `0.6.0-metal`, ...). Builds of `dev` never write a `<version>` or `stable` tag, so a release's artifacts cannot be replaced by a later commit. Tags without a version per platform (`darwin-arm64-metal`) are no longer published.

A native plugin is tied to the host's native plugin ABI. After an ABI change, `stable*` moves to a plugin that older hosts reject, and the error names the release tag to pin. To keep a host on the plugin of its own release, pin the version:

```toml
[[providers]]
name = "llama-cpp"
path = "oci://ghcr.io/querymt/llama-cpp:0.6.0-metal"
```

See [OCI Plugins](../plugins/oci_plugins.md#native-plugin-abi-check) for the ABI check.

### Feature tags

Each native provider is published with multiple OCI tags corresponding to different hardware backends. The tag you specify in `path` controls which binary is downloaded.

| Tag suffix | Hardware | Availability |
|---|---|---|
| `stable` / `stable-default` | CPU only | Linux (x86_64, arm64), macOS (x86_64, arm64), Windows (x86_64) |
| `stable-metal` | macOS Metal GPU | macOS (x86_64, arm64) |
| `stable-accelerate` | macOS Accelerate framework | macOS (x86_64, arm64) — izwi, mrs only |
| `stable-vulkan` | Vulkan GPU | Linux (x86_64, arm64), Windows (x86_64) — llama-cpp only |
| `stable-cuda12.9` | NVIDIA CUDA 12.9 | Linux x86_64, Windows x86_64 — llama-cpp only |
| `stable-cuda12.6` | NVIDIA CUDA 12.6 (Jetson Orin, JetPack 6) | Linux arm64 — llama-cpp only |
| `stable-cuda13.0` | NVIDIA CUDA 13.0 (Jetson AGX Thor, GH200, GB200, GB300, DGX Spark, Graviton) | Linux arm64 — llama-cpp only |
| `stable-rocm7.2` | AMD ROCm 7.2 | Linux x86_64 only - llama-cpp only; GPU runtime validation pending |
| `stable-cuda12.9-sm80` | NVIDIA CUDA SM 80 | Linux x86_64 — izwi, mrs only |
| `stable-cuda12.9-sm86` | NVIDIA CUDA SM 86 | Linux x86_64 — izwi, mrs only |
| `stable-cuda12.9-sm87` | NVIDIA CUDA SM 87 (Jetson Orin) | Linux arm64 — izwi, mrs only |
| `stable-cuda12.9-sm89` | NVIDIA CUDA SM 89 | Linux x86_64 — izwi, mrs only |
| `stable-cuda12.9-sm120` | NVIDIA CUDA SM 120 | Linux x86_64 — izwi, mrs only |

Version-pinned variants follow the same pattern with the crate version prepended: `0.1.0-metal`, `0.1.0-cuda12.9-sm89`, etc.

!!! note "llama-cpp CUDA vs. izwi/mrs CUDA"
    `llama-cpp` uses a single combined `cuda12.9` build that covers the NVIDIA desktop and data-center GPUs (compiled code for the common architectures, PTX for JIT compilation on the others) — no SM selection needed. On Linux arm64 there are two CUDA builds instead. `cuda12.6` is for Jetson Orin (SM 87) on JetPack 6: it is built with the Jetson CUDA 12.6 toolkit and contains SM 87 code only, because a Jetson cannot run the code of another architecture and a JetPack 6 driver cannot JIT the PTX of a newer toolkit. `cuda13.0` is for every other arm64 NVIDIA GPU: Jetson AGX Thor (SM 110, JetPack 7), GH200, GB200 (SM 100), GB300, DGX Spark and Graviton instances with a T4G. It needs a driver 580 or newer (CUDA 13); on an older driver use the `vulkan` build. Both arm64 builds need glibc 2.35 or newer (Ubuntu 22.04, JetPack 6, Debian 12; not Amazon Linux 2023). `izwi` and `mrs` compile Flash Attention kernels ahead of time, which requires a specific SM architecture to be selected at build time.

    A fatal ggml error aborts the whole process. With `log = "off"` (the default) the plugin keeps ggml's last error lines and prints them with the abort message, together with advice that fits the error; a GPU architecture or driver mismatch is reported as such and not as out-of-memory.

### NVIDIA GPU to SM architecture

Use this table to find the correct `cuda12.9-smXX` suffix for your GPU.

| GPU | Architecture | SM | Tag suffix |
|---|---|---|---|
| RTX 3050 / 3060 / 3070 / 3080 / 3090 | Ampere | 86 | `cuda12.9-sm86` |
| RTX 3050 Ti (laptop) | Ampere | 86 | `cuda12.9-sm86` |
| A10 / A40 | Ampere | 86 | `cuda12.9-sm86` |
| A30 / A100 | Ampere | 80 | `cuda12.9-sm80` |
| RTX 4060 / 4070 / 4070 Ti / 4080 / 4090 | Ada Lovelace | 89 | `cuda12.9-sm89` |
| RTX 4060 Ti / 4070 Super / 4080 Super | Ada Lovelace | 89 | `cuda12.9-sm89` |
| L4 / L40 / L40S | Ada Lovelace | 89 | `cuda12.9-sm89` |
| RTX 5070 / 5070 Ti / 5080 / 5090 | Blackwell | 120 | `cuda12.9-sm120` |
| B100 / B200 / GB200 | Blackwell | 120 | `cuda12.9-sm120` |
| Jetson AGX Orin / Orin NX / Orin Nano | Ampere (aarch64) | 87 | `cuda12.9-sm87` (izwi, mrs); llama-cpp: `cuda12.6` (arm64) |
| Jetson AGX Thor | Blackwell (aarch64) | 110 | llama-cpp: `cuda13.0` (arm64) |
| GH200 | Hopper (aarch64) | 90 | llama-cpp: `cuda13.0` (arm64) |
| GB200 | Blackwell (aarch64) | 100 | llama-cpp: `cuda13.0` (arm64) |
| GB300 | Blackwell Ultra (aarch64) | 103 | llama-cpp: `cuda13.0` (arm64) |
| DGX Spark (GB10) | Blackwell (aarch64) | 121 | llama-cpp: `cuda13.0` (arm64) |
| Graviton G5g (T4G) | Turing (aarch64) | 75 | llama-cpp: `cuda13.0` (arm64) |

!!! tip "Not sure which SM your GPU is?"
    Run `nvidia-smi --query-gpu=compute_cap --format=csv,noheader` to print your GPU's compute capability (e.g. `8.9` = SM 89).

### AMD ROCm compatibility

The `llama-cpp` `stable-rocm7.2` variant is built on Ubuntu 24.04 with **ROCm 7.2.1**, matching [llama.cpp's Linux ROCm Docker build](https://github.com/ggml-org/llama.cpp/blob/59d5fad7c111d30a547d690b69235ed9e05c035d/.devops/rocm.Dockerfile). One binary contains all of the upstream build's GPU targets; no per-GPU tag is needed:

| GPU family | Compiled targets |
|---|---|
| Instinct (CDNA) | `gfx908`, `gfx90a`, `gfx942` |
| RDNA 2 | `gfx1030` |
| RDNA 3 | `gfx1100`, `gfx1101`, `gfx1102` |
| Ryzen APUs (RDNA 3.5) | `gfx1150`, `gfx1151` |
| RDNA 4 | `gfx1200`, `gfx1201` |

!!! warning "Initial ROCm release: GPU runtime validation pending"
    CI compiles the provider and checks ROCm linkage without an AMD GPU. Actual inference, performance, and model/backend combinations have not yet been validated on AMD hardware. The targets listed here describe compiled coverage, not a tested hardware support guarantee.

The OCI artifact contains the provider library only, **not** ROCm or GPU drivers. Use Ubuntu 24.04 or a compatible environment with the ROCm 7.2.1 HIP runtime, hipBLAS, and rocBLAS (including its GPU kernel data) installed. Follow [AMD's ROCm 7.2.1 installation instructions](https://rocm.docs.amd.com/projects/install-on-linux/en/docs-7.2.1/install/install-methods/package-manager/package-manager-ubuntu.html) and check the GPU/driver requirements for your hardware. The dynamic linker must be able to resolve `libamdhip64.so`, `libhipblas.so`, `librocblas.so`, and their dependencies. Nonstandard installations, including NixOS, require an environment providing those libraries; the downloaded artifact is not self-contained.

The process also needs permission to access the AMD GPU (`/dev/kfd` and the appropriate `/dev/dri` render node). GPUs outside the compiled list can use `stable-vulkan` or a source build with a custom target list. This initial ROCm variant is not published for Windows or Linux arm64.

### Choosing a feature tag

```mermaid
flowchart TD
    os{"What OS are you on?"}
    os --> mac_arm["macOS Apple Silicon (M1/M2/M3/M4)"]
    os --> mac_intel["macOS Intel"]
    os --> linux["Linux"]
    os --> windows["Windows"]

    mac_arm --> t_metal["stable-metal"]
    mac_intel -->|izwi / mrs| t_accel["stable-accelerate"]
    mac_intel -->|llama-cpp| t_default["stable-default"]

    linux --> l_nv["NVIDIA GPU"]
    linux --> l_rocm["AMD GPU + ROCm 7.2 (x86_64)"]
    linux --> l_other["Other AMD / Intel GPU"]
    linux --> l_cpu["CPU only"]
    l_nv -->|llama-cpp, Jetson Orin| t_cuda126["stable-cuda12.6 (arm64)"]
    l_nv -->|llama-cpp, other arm64 NVIDIA GPUs| t_cuda13["stable-cuda13.0 (arm64, driver 580+)"]
    l_nv -->|llama-cpp, x86_64 NVIDIA GPUs| t_cuda["stable-cuda12.9"]
    l_nv -->|izwi / mrs| t_sm["stable-cuda12.9-sm{XX} (see table above)"]
    l_rocm --> t_rocm["stable-rocm7.2 (llama-cpp; validation pending)"]
    l_other --> t_vulkan["stable-vulkan (llama-cpp only)"]
    l_cpu --> t_cpu["stable (or stable-default)"]

    windows --> w_nv["NVIDIA GPU"]
    windows --> w_cpu["CPU only"]
    w_nv --> t_wcuda["stable-cuda12.9 (llama-cpp only)"]
    w_cpu --> t_wcpu["stable"]
```

---

## Provider reference

### anthropic

Claude models through the Anthropic Messages API. Requests are shaped per model, so the same session settings are valid on every Claude generation.

#### Model classes and "auto" effort

The model ID (including Bedrock, Vertex and router forms such as `us.anthropic.claude-opus-4-7-v1:0`, `claude-sonnet-4-6@20260101` or `anthropic/claude-sonnet-5-5`) is parsed into family and version and falls into one class:

| Class | Models | "auto" (no effort set) | Explicit effort (`low`, `medium`, `high`, `max`) |
|---|---|---|---|
| Default-on adaptive | Claude 5 or later, Fable, Mythos (including Mythos Preview) | No `thinking`, no effort: the API defaults apply | `thinking: {type: "adaptive"}` + `output_config.effort` |
| Opt-in adaptive | Opus and Sonnet 4.6 to 4.8 | `thinking: {type: "adaptive"}` | `thinking: {type: "adaptive"}` + `output_config.effort` |
| Budget | Everything older, and IDs that can't be parsed | No `thinking` | `thinking: {type: "enabled", budget_tokens}` |

!!! warning "Behaviour change for Opus 4.6-4.8 and Sonnet 4.6"
    "auto" now turns adaptive thinking **on** for these models. This raises cost and latency, and responses may contain thinking blocks. There is no "off" reasoning level yet.

!!! note "\"auto\" on Claude 5.x does not bound thinking"
    Default-on models keep their API default effort (`high` on most models), and nothing in the request limits how much they think. The documented controls are `max_tokens` and `effort`. Thinking spend is reported as `reasoning_tokens` in usage so it is visible, but it is not capped by this provider.

#### Effort and budget fitting

On adaptive models the effort is sent unchanged as `output_config.effort`. On budget models the budget is `reasoning_budget_tokens` when configured, otherwise a default per effort (low 1,024, medium 8,000, high 16,000, max 31,999). It is then fitted to the request: at least 1,024 and at most half of `max_tokens`. When `max_tokens` is below 2,048 thinking is omitted. Budget models never receive `output_config`.

#### Sampling parameters

- On Opus 4.7 or later and on every Claude 5 or later, Fable or Mythos model, `temperature`, `top_p` and `top_k` are **never sent**.
- On other models, whenever thinking is sent, `temperature` and `top_k` are omitted and `top_p` is sent only if it is between 0.95 and 1.
- Otherwise the configured values are sent.

Each dropped value is logged at debug level.

#### Forced tool choice

A forced `tool_choice` is `any` or a named tool.

- Budget models: thinking is dropped from that request.
- Opus 5.5 or later, Sonnet 5.5 or later, Fable 5.1 or later, Mythos 5.1 or later: the API rejects forced tool choice, so the request fails locally with an invalid-request error.
- Other adaptive models: sent unchanged.

#### Thinking replay, usage and stop reasons

Each thinking block becomes its own reasoning item with its own signature. Signed blocks are replayed unchanged, even when their text is empty (the default `display: "omitted"` on Opus 4.7+ and Claude 5). `redacted_thinking` blocks are kept and replayed with their opaque data. `output_tokens_details.thinking_tokens` is reported as `reasoning_tokens` and subtracted from the inclusive `output_tokens`, so ordinary output and reasoning never overlap. Streaming usage ends with the final `message_delta` values: the provisional output count in `message_start` is not emitted as ordinary output, fields a later event omits (input, cache) keep their earlier values, and an explicit zero replaces them. Cache writes keep the returned `cache_creation` five-minute and one-hour counts as a breakdown of the aggregate `cache_creation_input_tokens` (never added on top); with no breakdown the tiers stay absent rather than assumed. Stop reasons map as: `end_turn`/`stop_sequence` to stop, `tool_use` to tool calls, `max_tokens`/`model_context_window_exceeded` to length, `refusal` to content filter, `pause_turn` to other.

#### Prompt cache breakpoints

Anthropic accepts at most four `cache_control` breakpoints per request and rejects a request with more. The provider counts the markers that are actually on the wire (portable `cache` hints and native `cache_control` alike; a hint on a block that cannot carry a marker, such as `redacted_thinking`, costs nothing) and, when there are more than four, keeps in this order:

1. the last marked system block;
2. the last marked message block, then the second-to-last;
3. the first marked system block;
4. remaining message markers, newest first;
5. remaining system markers, last first.

All other markers are removed and one warning reports how many were dropped. OAuth identity and billing blocks carry no marker, so they never change which system block is "first" or "last".

Breakpoint lifetimes must not increase in request order (a `1h` breakpoint may not follow a `5m` one). After excess markers are dropped, an earlier marker with a shorter or default lifetime is raised to the longest lifetime that follows it. A `1h` cache write costs more than a `5m` one, so a raised marker is billed at the `1h` rate.

#### `adaptive_thinking` override

An optional provider config field overrides the class derived from the model ID:

```toml
[providers.anthropic]
adaptive_thinking = true   # force opt-in adaptive thinking
```

- `true` sends adaptive thinking explicitly. This is the right choice for a proxy or custom model ID that can't be parsed but fronts an adaptive model.
- `false` forces budget thinking. The API **rejects** budget thinking on Opus 4.7+ and every Claude 5 or later model.

The sampling and forced-tool-choice rules always use the parsed model ID and ignore this override.

#### Strict tool use (`strict_tools`)

Strict tool use makes the API enforce a tool's input schema during sampling. One optional provider setting controls it:

```toml
[providers.anthropic]
strict_tools = ["edit", "multiedit", "replace_symbol"]
```

A tool is eligible when its definition sets `strict: true` or its unprefixed name is in `strict_tools` (names are matched before the OAuth `mcp_` prefix is applied). The provider itself has no default list: when `strict_tools` is unset or empty, no tool is selected by name, but tools whose definitions explicitly set `strict: true` stay eligible. The QueryMT agent fills in `["edit", "multiedit", "replace_symbol"]` for Anthropic when you have not set `strict_tools`; set `strict_tools = []` to turn that off. Builtin tool definitions never set `strict`, so OpenAI Responses behaviour is unchanged.

Eligible tools are sent with `"strict": true` only when every check passes:

- **Model.** Opus and Sonnet 4.5 or later, Haiku 4.5 or later, and all Fable and Mythos models. Older or unrecognised model IDs send no `strict` field and the original schemas (logged at debug level).
- **Schema.** Strict mode accepts a subset of JSON Schema, so the provider converts a *copy* of each schema: fixed-property objects are closed (`additionalProperties: false`), and numeric limits, string-length limits, `maxItems` and `minItems` above 1 move into the property description, for example `(minimum: 0)`. Required and optional properties are unchanged. The agent still validates calls against the original schema. A tool whose schema cannot be converted safely (external or recursive references, dictionaries or open objects, `pattern`, unsupported formats, `oneOf`/`allOf`/`not` and other unknown keywords) is sent non-strict with its original schema and a warning naming the tool and the unsupported feature. Other eligible tools stay strict. This applies to explicit and name-selected strictness alike.
- **Budgets.** Counted over the successfully converted tools only: at most 20 strict tools, 24 optional properties and 16 union properties (`anyOf` or type arrays). If any limit is exceeded, *every* tool in that request is sent non-strict with its original schema and a warning names the limit.

Strict tools work the same over API key and OAuth: OAuth strict requests were verified against the live API on `claude-sonnet-4-5` and `claude-sonnet-5-5` (see `scripts/verify-anthropic-strict.sh`).

### Usage normalization across API providers

Every provider adapter reports usage in the same exclusive categories: uncached input, ordinary output, reasoning, cache reads and cache writes. Each token appears in one category, so totals and cost estimates never count it twice. What each wire format needs to get there:

| Provider | Wire shape | Normalization | Limitations |
| --- | --- | --- | --- |
| OpenAI Chat, OpenRouter, xAI, Mistral, Alibaba | `prompt_tokens` includes `prompt_tokens_details.cached_tokens` and `cache_write_tokens`; `completion_tokens` includes `reasoning_tokens` | Cache reads and writes are subtracted from the prompt; reasoning is subtracted from the completion | A missing detail object means zero, not unknown |
| DeepSeek | Flat `prompt_cache_hit_tokens` / `prompt_cache_miss_tokens` | An explicit miss count, including `0`, is used as uncached input instead of a derived value | Cache writes are not reported (they are billed as ordinary input) |
| OpenAI Responses, Codex | `input_tokens` includes `input_tokens_details.cached_tokens` and `cache_write_tokens`; `output_tokens` includes `reasoning_tokens` | Same subtraction as Chat | Only terminal usage is authoritative; each attempt carries its own usage |
| Google Gemini | `promptTokenCount` includes `cachedContentTokenCount`; `candidatesTokenCount` excludes `thoughtsTokenCount`; `toolUsePromptTokenCount` is separate | Cached tokens are subtracted from the prompt, thoughts become reasoning, tool-use prompt tokens count as input | Gemini reports no cache-write counter (implicit cache writes and cache storage time are not metered here) |
| Anthropic | See [Thinking replay, usage and stop reasons](#thinking-replay-usage-and-stop-reasons) | `input_tokens` is already uncached; thinking is subtracted from `output_tokens` | Catalog prices cover base-duration cache writes; one-hour writes need an explicit one-hour rate |

These adapters only report what the response states. They never infer a cache counter from the requested cache settings or the provider name.

### llama-cpp

Wraps [llama.cpp](https://github.com/ggerganov/llama.cpp). Supports GGUF models, vision/multimodal models, and streaming. Broadest hardware support of the three native providers.

**Supported platforms:**

| OS | Architecture | CPU | Metal | Accelerate | Vulkan | CUDA 12.9 | ROCm 7.2 |
|---|---|:---:|:---:|:---:|:---:|:---:|:---:|
| Linux | x86_64 | ✓ | — | — | ✓ | ✓ | Build only* |
| Linux | arm64 | ✓ | — | — | ✓ | ✓ | — |
| macOS | x86_64 | — | ✓ | — | — | — | — |
| macOS | arm64 | — | ✓ | — | — | — | — |
| Windows | x86_64 | ✓ | — | — | — | ✓ | — |

*ROCm is published with compiled target coverage; GPU runtime validation is pending. See [AMD ROCm compatibility](#amd-rocm-compatibility).

**Configuration:**

=== "macOS (Metal)"
    ```toml
    [[providers]]
    name = "llama-cpp"
    path = "oci://ghcr.io/querymt/llama-cpp:stable-metal"

    [providers.config]
    model = "/path/to/model.gguf"
    n_ctx = 4096
    n_gpu_layers = 99
    ```

=== "Linux / Windows (CPU)"
    ```toml
    [[providers]]
    name = "llama-cpp"
    path = "oci://ghcr.io/querymt/llama-cpp:stable"

    [providers.config]
    model = "/path/to/model.gguf"
    n_ctx = 4096
    n_gpu_layers = 0
    ```

=== "Linux (CUDA)"
    ```toml
    [[providers]]
    name = "llama-cpp"
    path = "oci://ghcr.io/querymt/llama-cpp:stable-cuda12.9"

    [providers.config]
    model = "/path/to/model.gguf"
    n_ctx = 4096
    n_gpu_layers = 99
    flash_attention = "enabled"
    ```

=== "Linux (ROCm, x86_64)"
    ```toml
    [[providers]]
    name = "llama-cpp"
    path = "oci://ghcr.io/querymt/llama-cpp:stable-rocm7.2"

    [providers.config]
    model = "/path/to/model.gguf"
    n_ctx = 4096
    n_gpu_layers = 99
    ```

=== "Linux (Vulkan)"
    ```toml
    [[providers]]
    name = "llama-cpp"
    path = "oci://ghcr.io/querymt/llama-cpp:stable-vulkan"

    [providers.config]
    model = "/path/to/model.gguf"
    n_ctx = 4096
    n_gpu_layers = 99
    ```

=== "Windows (CUDA)"
    ```toml
    [[providers]]
    name = "llama-cpp"
    path = "oci://ghcr.io/querymt/llama-cpp:stable-cuda12.9"

    [providers.config]
    model = "/path/to/model.gguf"
    n_ctx = 4096
    n_gpu_layers = 99
    flash_attention = "enabled"
    ```

**Key config options:**

| Option | Type | Description |
|---|---|---|
| `model` | string | Local GGUF path, a Hugging Face file `owner/repo:path/file.gguf`, or a Hugging Face quantization tag `owner/repo:Q4_K_M`. See [Model references](#model-references) |
| `revision` | string | Hugging Face revision (branch, tag or commit) every Hugging Face file of the config is fetched at: `model`, `shards`, `mmproj_path`, `speculative.model` and the projector found in the model's repository. Unset: the repository default. A quantization tag (`owner/repo:Q4_K_M`) cannot be combined with it, because Hugging Face resolves tags only at the default branch: name the file instead. A recipe sets it from `[model] revision` |
| `n_ctx` | integer | Context window size in tokens. Unset, the fit picks it: the model's trained size when that fits free memory, else the largest size that fits. When no fit runs (`fit = false`, or `n_gpu_layers`, a device placement option or a `speculative.model` sidecar is set), the load logs a warning and each request sizes its context to the prompt plus `max_tokens`, up to the model's trained size. The window the provider reports to the agent is the configured or fitted size |
| `n_gpu_layers` | integer | Layers to offload to GPU. `0` = CPU only, `99` = all layers |
| `flash_attention` | string | `"auto"` \| `"enabled"` \| `"disabled"` |
| `kv_cache_type_k` | string | KV cache key quantization: `"f16"`, `"q8_0"`, `"q4_0"` |
| `kv_cache_type_v` | string | KV cache value quantization: `"f16"`, `"q8_0"`, `"q4_0"` |
| `swa_full` | bool | Keep a full-size KV cache for sliding-window attention layers (default: `false`, as in `llama-cli`). `true` allows reusing older cached prompt prefixes but can run the GPU out of memory on long contexts (`Decode Error -3`) |
| `cache_prompt` | bool | Keep a context between requests and process only the part of a prompt it does not already hold (`--cache-prompt`, default: `true`). `false` gives every request a context of its own that is freed afterwards. See [Prompt cache](#prompt-cache) |
| `ctx_checkpoints` | integer | Most checkpoints kept with the kept context (`--ctx-checkpoints`, default: `32`, `0` keeps none). Models whose state cannot be rewound resume from a checkpoint. No effect with `cache_prompt = false` |
| `fit` | bool | Fit the model to free device memory at load time, like `llama-server` and `llama-cli --fit` (default: on unless set to `false`). Always chooses `n_gpu_layers`, the tensor split and CPU-resident experts. Picks the context size only when `n_ctx` is unset; with `n_ctx` set it places the model so that context fits. Skipped when `n_gpu_layers`, a device placement option or a `speculative.model` sidecar model is set; `speculative` with bundled MTP tensors is fitted, and the fit counts the MTP draft context as generation creates it, linked to the target context: where llama.cpp can share the compute buffers of the two it counts the larger one once, elsewhere both (raise `fit_margin_mib` to keep room for one more draft compute buffer). The fit measures the model as configured (`shards`, `load_mode`, `lazy_mode`, `override_tensor`, `moe_cache_mib`) and keeps `override_tensor` entries: it may still reduce the context size, and when it would have to move layers it fails with a warning and the model loads with the overrides and llama.cpp's default offload. Loads take longer while the fit measures memory. Set `fit = false` for the previous behaviour (for bundled MTP models too) |
| `fit_min_ctx` | integer | Smallest context `fit` may choose when `n_ctx` is unset (default: `4096`) |
| `fit_margin_mib` | integer | Memory in MiB `fit` leaves free on each device (default: `1024`). `fit` sizes the context of text requests; a request with images creates a larger one (`n_ubatch` = `n_batch`), so raise the margin when sending large images. With `n_ctx` unset the fitted size can take all free memory but this margin, measured once at load: set `n_ctx` or raise the margin on a machine that runs other heavy work |
| `max_tokens` | integer | Maximum tokens to generate (default: 256). A per-request `max_tokens` override takes precedence |
| `temperature` | float | Sampling temperature. `0` = greedy |
| `enable_thinking` | bool | Render the chat template with reasoning enabled (default: `true`) |
| `reasoning_effort` | string | `"low"` \| `"medium"` \| `"high"` \| `"max"`; applied only when the chat template exposes `reasoning_effort`. A per-request override takes precedence |
| `thinking_budget` | integer | Maximum reasoning tokens per reply. When spent, the provider closes the reasoning block so the model must answer. The budget is reduced to fit within `max_tokens` (leaving room for the closing marker and at least one answer token), so with the default cap of 256 a budget of 4,096 allows fewer than 256 reasoning tokens; it is disabled when the cap cannot fit the marker plus one answer token. Unset = unbounded; not applied with `speculative` decoding, with schema-constrained output (`json_schema`), or to plain non-streaming chat calls |
| `devices` | string[] | Backend devices to load the model onto, by ggml name (case-insensitive), e.g. `["CUDA0", "CUDA1"]`. Unset = all detected GPUs. See [Multi-GPU placement](#multi-gpu-placement) |
| `tensor_split` | float[] | Relative share of the model per device, in `devices` order (`[3, 1]` = 75% / 25%). Unset = proportional to free memory |
| `split_mode` | string | `"none"` \| `"layer"` (llama.cpp default) \| `"row"` \| `"tensor"` (experimental) |
| `main_gpu` | integer | Index into `devices` of the GPU used for the whole model (`split_mode = "none"`) or intermediate results (`"row"`). Default `0` |
| `lora` | table[] | LoRA adapter applied on top of `model`: `[{ path = "...", scale = 1.0 }]`. At most one adapter. See [LoRA adapters](#lora-adapters) |
| `load_mode` | string | How llama.cpp reads the model file (`--load-mode`): `"auto"` (default when unset) \| `"none"` \| `"mmap"` \| `"mlock"` \| `"mmap+mlock"` \| `"dio"`. Changing it reloads the model. See [Load options](#load-options) |
| `lazy_mode` | string | On-demand reading of tensors the model marks, such as per-layer token embeddings (`--lazy-mode`): `"on"` \| `"auto"` (default when unset) \| `"off"`. `"on"` needs a memory-mapped load (`load_mode` unset, `"auto"`, `"mmap"` or `"mmap+mlock"`). Changing it reloads the model |
| `override_tensor` | string[] | Place tensors in a buffer type (`-ot`): `["<tensor name regex>=<buffer type>"]`, for example `["per_layer_token_embd=CPU"]`. Default: none. Applied in order, the first match wins. Changing it reloads the model |
| `shards` | string[] | Extra GGUF files loaded with `model`, in order (`--shard` / `--ple`; `ple` is accepted as an alias, not together with `shards`). Local paths or Hugging Face files `hf:<owner>/<repo>:<path>` of any extension. Default: none. With shards only the first part of a split `model` is fetched and loaded. Changing it reloads the model |
| `moe_cache_mib` | integer | GPU cache in MiB for MoE experts kept in host memory (`--moe-cache-mib`). Default: unset = disabled. Target model only; experimental in llama.cpp |
| `moe_cache_cpu_share` | float | Share, `0.0` to `1.0`, of MoE cache misses computed on the CPU instead of uploaded (`--moe-cache-cpu-share`). Default: unset = llama.cpp's default. Experimental in llama.cpp |
| `moe_cache_fit` | bool | Pick the MoE cache arguments from free device memory at load time (`--moe-cache-fit`): for a Mixture-of-Experts model larger than the devices, move the experts to RAM and choose `moe_cache_mib`, `n_ubatch`, the load mode and the thread counts. Default: unset = off. Keeps every configured option. Runs before `fit`, also with `fit = false`, `n_gpu_layers` or a device placement. Not together with `moe_cache_mib = 0`. Changing it reloads the model. See [MoE cache fit](#moe-cache-fit) |
| `cpu_moe` | bool | Keep all MoE expert weights in host memory (`-cmoe` / `--cpu-moe`), the layout the MoE cache serves. Default: unset = off. Not together with `n_cpu_moe`. Changing it reloads the model. See [Load options](#load-options) |
| `n_cpu_moe` | integer | Keep the MoE experts of the first N layers in host memory (`-ncmoe` / `--n-cpu-moe`). Default: unset = none. Not together with `cpu_moe = true`. Changing it reloads the model |
| `no_host` | bool | Bypass the host buffer type (`--no-host`), so host weights are not pinned for GPU transfer (an mlock `load_mode` still locks them in RAM). Default: unset = llama.cpp's default (off). Changing it reloads the model |
| `check_tensors` | bool | Validate the tensor data while the model loads (`--check-tensors`); a model with invalid data fails to load, and loads are slower. Default: unset = llama.cpp's default (off). Also applies to an MTP sidecar. Changing it reloads the model |
| `repack` | bool | Let weights kept on the CPU be repacked into the CPU backend's extra buffer types (`--repack` / `--no-repack`). Default: unset = llama.cpp's default (on). Repacked weights cannot be read back, so the MoE cache does not cache those layers; `false` keeps them cacheable. Also applies to an MTP sidecar. Changing it reloads the model |
| `mmproj_path` | string | Path to multimodal projection file (vision models only) |
| `speculative` | object | Speculative decoding: a draft proposes tokens and the target verifies them, so output is the target's. Keys: `type` (`"mtp"`, `"dflash"` or `"dflash2"`; llama.cpp's `draft-mtp`, `draft-dflash` and `draft-dflash2` are accepted too), `model` (the draft; required for `dflash` and `dflash2`, optional for `mtp`), `n_max` (most draft tokens per step: `mtp` defaults to 3, `dflash` and `dflash2` default to the draft's block size minus one and are clamped to it, with an info message), `n_min`, `p_min`, `n_gpu_layers`, `main_gpu` and `probabilistic` (bool, default `false`: with a sampled request, accept drafts by rejection sampling; see [Speculative decoding](#speculative-decoding)). `dflash` and `dflash2` accept any DFlash-family draft of the target (plain DFlash, DFlash2, DSpark, LiliCorr): the draft's own head selects the driver, and a draft that is not a DFlash draft, or is not compatible with the target, is refused with an error that names the type |
| `grammar_backend` | string | `"llguidance"` (default) \| `"gbnf"`. Engine that enforces tool-call grammars; see [Tool-call grammars](#tool-call-grammars) |

#### Model references

`model` (and `speculative.model`) takes one of three forms:

```toml
# 1. A local GGUF file
model = "/models/Qwen4-35B-A3B-Q8_0.gguf"

# 2. An explicit Hugging Face file; the path may include folders
model = "unsloth/Qwen4-35B-A3B-GGUF:Q8_0/Qwen4-35B-A3B-Q8_0.gguf"
model = "hf:unsloth/Qwen4-35B-A3B-GGUF:Q8_0/Qwen4-35B-A3B-Q8_0.gguf"

# 3. A Hugging Face quantization tag
model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q5_K_M"
```

- **Quantization tag.** The provider asks Hugging Face which GGUF file the tag names (`GET <endpoint>/v2/<owner>/<repo>/manifests/<tag>`, the lookup llama.cpp clients use for `-hf <repo>:<tag>`) and uses the answer as is. No file name is derived from the repository name, so repositories that keep each quantization in a folder work. Hugging Face's choice is final: a partial tag such as `Q4_K_XL` loads the file Hugging Face picks (for example `UD-Q4_K_XL/…`). The pick is logged at info level (`Resolved <repo>:<tag> to <path>`). A tag contains only letters, digits, `.`, `_` and `-`.
- **Explicit file.** The named file is fetched without asking Hugging Face to resolve anything. Use it when you want an exact file, or when a tag is rejected.
- **A repository without a selector** (`owner/repo`) is rejected.
- **Split models.** A file named `<name>-00001-of-00002.gguf` is fetched with all of its parts, from one repository commit, and loaded from its first part. This also applies when an explicit reference names a later part.
- **Without network.** A tag that resolved once keeps working while Hugging Face cannot be reached: the answer is remembered under `<cache dir>/querymt/hf-gguf-tags/`. The record only replaces the resolution request: every file of the model (all parts of a split model) must already be in the local Hugging Face cache, so a download that did not finish cannot be completed offline. A tag Hugging Face rejects is never answered from that record. A tag that was never resolved on the machine fails when offline.
- **`HF_HUB_OFFLINE`.** Set to `1` (or `ON`, `YES`, `TRUE`), as for huggingface_hub, nothing asks Hugging Face: every file comes from the local Hugging Face cache (at `revision`, else at the cached `main`), a tag uses its remembered answer, and the projector of the model's repository is looked for in the cached snapshot. A file that is not cached fails with an error instead of downloading.
- **Errors.** A tag Hugging Face rejects fails with Hugging Face's message and the GGUF files of the repository (a split model once); use `<repo>:<path>.gguf` to pick one. A repository that does not exist or needs access fails with an error naming `HF_TOKEN`.
- **Environment.** `HF_TOKEN` (or `HF_TOKEN_PATH`, or the token file under `HF_HOME`) is sent as a bearer token. `HF_ENDPOINT` selects another Hugging Face endpoint; a mirror that does not serve `/v2/<repo>/manifests/<tag>` fails tags, and explicit files keep working. Files are downloaded to, and cached models and recipe files looked for in, the Hugging Face cache: `HF_HUB_CACHE`, else `hub` in `HF_HOME`, else `~/.cache/huggingface/hub`.
- `lora[].path` and `mmproj_path` are not quantization tags and keep their own rules (see [LoRA adapters](#lora-adapters)).
- Models already downloaded, including those in subfolders and split models, are offered in the model picker by their repository-relative path.

#### Load options

Options for models whose weights are partly kept on disk or in host memory. This is the configuration for Unsloth's recommended Qwen4-35B-A3B command (`--spec-type draft-mtp --spec-draft-n-max 2 -ot per_layer_token_embd=CPU --load-mode mmap --lazy-mode on --ple <engram file> --moe-cache-mib N`), which keeps the n-gram embedding table ("engram") on SSD:

```toml
[providers.config]
model = "unsloth/Qwen4-35B-A3B-GGUF:UD-Q4_K_XL"
speculative = { type = "draft-mtp", n_max = 2 }
override_tensor = ["per_layer_token_embd=CPU"]
load_mode = "mmap"
lazy_mode = "on"
shards = ["hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file"]
moe_cache_mib = 4096
```

To run a Mixture-of-Experts model with its experts in RAM and a 3000 MiB cache of the hot ones on the GPU (llama.cpp's `-cmoe --moe-cache-mib 3000`):

```toml
[providers.config]
model = "ggml-org/Qwen4-35B-A3B-GGUF:Q4_K_M"
cpu_moe = true
moe_cache_mib = 3000
```

| Key | llama.cpp flag | Values |
|---|---|---|
| `load_mode` | `--load-mode` | `auto`, `none`, `mmap`, `mlock`, `mmap+mlock`, `dio` |
| `lazy_mode` | `--lazy-mode` | `on`, `auto`, `off` |
| `override_tensor` | `-ot` | `"<pattern>=<buffer type>"` entries |
| `shards` (`ple`) | `--shard` / `--ple` | local path or `hf:<owner>/<repo>:<path>` |
| `moe_cache_mib` | `--moe-cache-mib` | unsigned integer (MiB) |
| `moe_cache_cpu_share` | `--moe-cache-cpu-share` | `0.0` to `1.0` |
| `moe_cache_fit` | `--moe-cache-fit` | `true`, `false` |
| `cpu_moe` | `-cmoe` / `--cpu-moe` | `true`, `false` |
| `n_cpu_moe` | `-ncmoe` / `--n-cpu-moe` | unsigned integer (layers) |
| `no_host` | `--no-host` | `true`, `false` |
| `check_tensors` | `--check-tensors` | `true`, `false` |
| `repack` | `--repack` / `--no-repack` | `true`, `false` |

All of them default to unset, which keeps llama.cpp's defaults. An unknown value is rejected when the configuration is parsed, with an error naming the key.

- **`lazy_mode = "on"`** reads the rows of marked tensors from disk on demand, which needs the file memory-mapped. With `load_mode` set to `none`, `mlock` or `dio` the configuration is rejected before anything is downloaded.
- **`override_tensor`** entries are split at the last `=`. The pattern is a regular expression (`std::regex`, ECMAScript syntax) searched in tensor names; the buffer type is a name the devices offer (for example `CPU`). An entry without `=`, an invalid pattern or an unknown buffer type is rejected before the model loads, with an error naming `override_tensor[<i>]` (and listing the available buffer types). llama.cpp warns that CPU overrides with mmap can be slower; engram-style lazy tensors need mmap.
- **`shards`** entries are files, never quantization tags: `<owner>/<repo>:<path>` names the file `<path>` whatever its extension. A repository without `:<path>` and a local path that does not exist are rejected before `model` is downloaded. With a non-empty `shards` the model is loaded from the **first part** of `model` followed by exactly the listed shards, in order. A later split part is not fetched and not loaded unless listed, so list every file you want. When llama.cpp rejects the set (the files are not one consistent model) the error names `model` and `shards`. Setting both `shards` and `ple` is rejected.
- **`moe_cache_mib`** and **`moe_cache_cpu_share`** apply to every generation context on the target model, not to speculative draft contexts (bundled MTP or sidecar) or the multimodal projector. They only help when the experts stay in host memory: set `cpu_moe` (or `n_cpu_moe`), place them with `override_tensor`, or let the fit move them. Both are experimental in llama.cpp. When `moe_cache_mib` is set but the cache cannot do anything (the model has no experts, there is no GPU, or every layer is offloaded and nothing is placed on the CPU) the provider logs a warning when the model loads, because llama.cpp's own message is hidden while `log` is `off`.
- **`cpu_moe`** and **`n_cpu_moe`** are shortcuts for `override_tensor` entries that put the expert tensors in the CPU buffer type (llama.cpp's `-cmoe` and `-ncmoe`): `cpu_moe = true` covers every layer, `n_cpu_moe = N` the first N layers (`0` is the same as unset). They are added after the `override_tensor` entries, so an explicit entry for the same tensors wins. Setting both `cpu_moe = true` and `n_cpu_moe` is rejected. As with any tensor override, a fit keeps them and only picks the context size; it does not move other layers. llama.cpp allows 4096 overrides in total.
- **`no_host`** bypasses the host (pinned) buffer type and the MoE cache's automatic registration of memory-mapped experts, so weights that stay in host memory are not pinned for GPU transfer (see "Pinned memory" in the llama.cpp MoE cache notes): uploads to the GPU are then slower. It does not cancel explicit locking: with `load_mode = "mlock"` or `"mmap+mlock"`, host memory is still locked in RAM. Without `no_host`, `load_mode` values `none`, `mlock` and `dio` place the host experts in pinned memory.
- **Models larger than RAM.** With the MoE cache on, llama.cpp streams experts that do not fit in memory straight from the GGUF file with direct I/O (8 threads, pinned buffers), once the memory-mapped host experts exceed 1.2 times the available memory (free RAM, or the container limit if lower). There is no provider option for this. It is Linux and Windows only (macOS reads through mmap), wants a fast local NVMe disk, and falls back to mmap with a warning if a direct read fails. Experts pinned by `load_mode = "none"`, `"mlock"` or `"dio"` never go through it. Set `LLAMA_MOE_CACHE_DIRECT_IO=1` or `0` in the environment to force it on or off. The cache must hold at least the experts one batch selects in one layer, or llama.cpp stops with `the MoE cache is too small for the experts selected in layer N`; give it more MiB.
- **`check_tensors`** makes llama.cpp validate every tensor's data while loading (slower loads); a file with invalid data fails to load. **`repack = false`** keeps CPU weights in their file layout instead of llama.cpp's repacked CPU buffer types; the MoE cache can only cache expert layers that were not repacked.
- **`load_mode`**, **`no_host`**, **`check_tensors`** and **`repack`** also apply to a speculative sidecar model (MTP or DFlash); `lazy_mode`, `override_tensor`, `cpu_moe`, `n_cpu_moe` and `shards` describe the target's files and do not.
- **Reloads.** `load_mode`, `lazy_mode`, `override_tensor`, `cpu_moe`, `n_cpu_moe`, `no_host`, `check_tensors`, `repack` and `shards` are part of a loaded model's identity: a provider with a different value loads the model again instead of reusing the cached one. For a fitted model the MoE cache options are part of it too.
- **Speculative decoding.** `speculative.type` accepts `mtp`, `dflash` and `dflash2`, and llama.cpp's spellings `draft-mtp`, `draft-dflash` and `draft-dflash2`; `--spec-draft-n-max` is `speculative.n_max`. A model with bundled MTP tensors is fitted to device memory like any other (the fit counts the MTP draft context linked to the target, as generation creates it, so compute buffers the two can share are counted once); a `speculative.model` sidecar, which every DFlash type needs, still skips the fit. A DFlash draft keeps feature buffers of the target's hidden states on top of its weights and context, so leave memory free for it when you set `n_gpu_layers` by hand.

#### Speculative decoding

- **Verification.** By default a draft token is accepted when the target samples the same token at its position (sample and match). With `speculative.probabilistic = true`, a request with `temperature > 0` and no grammar or schema is verified by rejection sampling instead: a draft token `x` is accepted with probability `min(1, p(x)/q(x))`, where `p` is the target's distribution after the configured sampler chain (penalties, `top_k`, `top_p`, `min_p`, temperature) and `q` the draft's, and the first rejected position is resampled from the residual. Output then follows the target's distribution. Greedy requests (`temperature` 0 or unset) and requests with a tool grammar or a JSON schema always verify by match, whatever `probabilistic` says; the plain `dflash` head does not sample, so its drafts fall back to match at each position. A fixed `seed` keeps a request reproducible.
- **Media requests.** A request with images or audio uses speculative decoding too. It is processed whole in a context pair of its own, which is not kept: the next request starts from an empty cache, and the kept pair of the model is released first. The automatic fit measures a text request, so it does not reserve this pair (a draft context and `n_ubatch = n_batch`); leave headroom with `fit_margin_mib`, or a media request can fail to create its pair.
- **Reuse.** DFlash and DFlash2 drafts keep no state of their own, so a checkpoint holds the two contexts' states. Reuse of DSpark and LiliCorr drafts, whose heads keep features across steps, is not tested.

#### MoE cache fit

`moe_cache_fit = true` runs llama.cpp's MoE cache fit (`--moe-cache-fit`) before the model is loaded. It measures the model, its context and the free memory of each device without allocating the weights, and picks the MoE cache arguments you did not set. For a Mixture-of-Experts model larger than the GPU, this replaces choosing `cpu_moe`, `moe_cache_mib` and `n_ubatch` by hand:

```toml
[providers.config]
model = "unsloth/GLM-5.3-Flash-GGUF:UD-IQ1_S"
n_ctx = 65536
moe_cache_fit = true
fit_margin_mib = 2816
```

What it can choose, when the model does not fit the devices with `fit_margin_mib` free:

- **Expert placement**: every expert tensor goes to host memory (as `cpu_moe = true`).
- **Cache size** (`moe_cache_mib`): what the devices have left after the model, the context, the compute buffers and the margin, at most the size of the experts in host memory. Applied in whole MiB, rounded down.
- **Ubatch size** (`n_ubatch`): it only grows, from 1024 up to 8192, and never above the batch size.
- **Load mode** (`load_mode`): CUDA only, `none` or `dio`, so that the host experts sit in pinned memory.
- **Thread counts** (`n_threads`, `n_threads_batch`): CUDA with one device and a CPU share above 0 only.

It never chooses `n_batch` or `moe_cache_cpu_share`. A model that has no experts is loaded as configured, and so is a model that fits, unless `moe_cache_mib` above 0 or a tensor placement is configured: with `moe_cache_mib` above 0 and no placement the fit moves every expert to RAM, also for a model that fits, so that the cache has experts to serve. What it chose is used by every generation context on the target model, also by providers that reuse the loaded model; speculative draft contexts get none of it. A request with images or audio keeps `n_ubatch` equal to its batch size when `n_ubatch` is not configured. The provider logs one line with the choices (`MoE cache fit: experts in RAM, cache 9000 MiB, n_batch=4096, n_ubatch=2048, load_mode=none, ...`), or that the fit changed nothing.

An option that is configured is kept, also when its value equals llama.cpp's default:

| Fit choice | Kept when |
|---|---|
| Load mode | `load_mode` is set, or `lazy_mode = "on"` (on-demand reading needs a memory-mapped load) |
| Ubatch size | `n_ubatch` is set |
| Batch size | always |
| Thread count | `n_threads` is set |
| Batch thread count | `n_threads_batch` is set |
| Expert placement | a tensor placement is in effect: an `override_tensor` entry, `cpu_moe = true` or `n_cpu_moe` above 0. The fit then only sizes a cache for what is already in host memory. `cpu_moe = false` and `n_cpu_moe = 0` place nothing, so they do not keep the placement |
| Cache size | `moe_cache_mib` is above 0. `moe_cache_mib = 0` together with `moe_cache_fit = true` is rejected |

- **Order with `fit`.** The MoE cache fit runs first; the layer fit (`fit`) runs after it, keeps the expert placement and the cache size and picks the rest. The MoE cache fit also runs with `fit = false`, with `n_gpu_layers` and with a device placement, which skip the layer fit.
- **`n_ctx` unset.** The fit then measures the model's trained context size, which can be far larger than the context `fit` would pick, and may move every expert to RAM. Set `n_ctx` with `moe_cache_fit`.
- **`fit_margin_mib`** is the memory it leaves free on each device, the same margin as `fit` (default 1024). The fit does not measure the multimodal projector, and the cache takes all memory above the margin: with `mmproj_path` or a vision model, raise the margin by the projector's size.
- **When it does not run.** With a speculative sidecar model (`speculative.model`, always the case for `dflash` and `dflash2`) or `split_mode = "tensor"` the fit is skipped with an info message; in a build without the `common` feature with a warning. The model is then loaded as configured. A fit that fails is logged as a warning and the model loads as configured. Bundled MTP (`speculative = { type = "mtp" }`) is measured together with the target.
- **llama.cpp's own log.** The decision block and the reason for "nothing changed" are written by llama.cpp to stderr, also with `log = "off"`; the provider's own log line says what was applied.
- **One generation at a time.** The cache is sized for one context, so a model whose MoE cache fit changed something runs one generation at a time, like a fitted model. A MoE cache fit that was skipped (see above), failed or changed nothing does not by itself make generations wait; a configured `fit` still does.
- **Reloads.** `moe_cache_fit` and, with it on, every option it measures or keeps (the context options, the MoE cache options, `fit_margin_mib`, `n_threads`, `n_threads_batch`) are part of the loaded model's identity.

#### Multi-GPU placement

Place a model deliberately across several GPUs, for example a small GPU beside a large one:

```toml
[providers.config]
model = "/path/to/model.gguf"
n_gpu_layers = 99
devices = ["CUDA0", "CUDA1"]
tensor_split = [3, 1]        # 75% of the model on CUDA0, 25% on CUDA1
```

- Device names are llama.cpp's ggml names (as printed by `llama-cli --list-devices`). An unknown name fails configuration with an error listing the available devices.
- `tensor_split` shares are relative and parallel to `devices`; they may be shorter than `devices` (remaining devices get no share) but not longer. Shares must be finite, non-negative and not all zero. It cannot be combined with `split_mode = "none"`.
- `main_gpu` is an index into `devices`, and is range-checked against it.
- Changing any placement option reloads the model instead of reusing the cached one.
- A `speculative` sidecar model (an MTP sidecar, or the draft of `dflash` and `dflash2`) is never split: it loads on a single device from the same `devices` list, chosen by `speculative.main_gpu` (default: the target's `main_gpu`). Bundled MTP tensors follow the target model's placement.
- The startup memory advisory estimates against a single GPU, so it can over-warn for split setups.

#### LoRA adapters

Run a fine-tune without merging it into a full model copy. The adapter is a GGUF LoRA file, loaded once with the base model and applied to every generation:

```toml
[providers.config]
model = "/models/base.gguf"
lora = [{ path = "/models/style-lora.gguf", scale = 0.8 }]
```

- `path` is a local GGUF path or a Hugging Face `<repo>:<selector>` reference. A selector ending in `.gguf` names the file; any other selector names `<repo name without -GGUF>-<selector>.gguf` at the repository root (`owner/style-GGUF:shakespeare` is `style-shakespeare.gguf`). Unlike `model`, an adapter selector is never resolved as a quantization tag. A repo without a selector is rejected.
- `scale` is any finite number. It defaults to `1`, `0` keeps the adapter loaded but does not apply it (output matches the base model), and negative values are allowed. `nan` and `inf` are rejected. Unknown keys inside an entry are rejected.
- Only **one** adapter is supported per provider. The option is a list so the limit can be lifted later without changing the config shape; two or more entries fail configuration.
- Adapters must be GGUF. Convert PEFT/safetensors adapters with llama.cpp's `convert_lora_to_gguf.py`.
- Entries are validated before the base model is loaded or downloaded. An adapter that does not match the base model (different architecture or tensor shapes, or a file that is not a LoRA adapter) fails configuration with an error naming `lora[0].path`.
- Changing the adapter **path** reloads the model. Changing only the `scale` reuses the loaded model, so delegates that share a model can use different scales.
- The adapter applies to chat, streaming, completion, tool-call and multimodal generation, and to the target model of speculative decoding.
- The speculative draft model (bundled MTP layers, an MTP sidecar or a DFlash draft) and the multimodal projector do not receive the adapter, so draft acceptance can drop with an adapter; output stays correct because the target verifies every draft token.
- Activated LoRA (aLoRA) files are applied as plain LoRA, without invocation-token handling.
- Adapter memory is not counted in the startup memory advisory.

#### Prompt cache

The provider keeps one context per loaded model between requests, together with the tokens it holds, and a request processes only the part of its prompt that the context does not hold. This is what `llama-server` does. Each agent step then pays for its new messages instead of the whole prompt (system prompt and tool definitions included).

```toml
[providers.config]
model = "/models/base.gguf"
cache_prompt = true
ctx_checkpoints = 16
```

- Both options are named after the server's flags and have the same defaults: `cache_prompt = true`, `ctx_checkpoints = 32`. A value of another type fails configuration with an error naming the option. They are not recipe options.
- Models whose state cannot be rewound (recurrent and hybrid models such as the `qwen35` family, and sliding-window models without `swa_full`) take checkpoints of that state while a prompt is processed, and a later request resumes from the newest checkpoint that its prompt shares. Without a usable checkpoint the whole prompt is processed. `ctx_checkpoints` limits how many are kept; each takes memory.
- Usage reports reused tokens as `cache_read` and processed tokens as `input_tokens`. The prompt size is `input_tokens + cache_read`, as for other providers.
- **Memory:** the context stays allocated while its model stays loaded, where it used to be freed after each request. It is the one context the memory fit already budgets. Set `cache_prompt = false` to free it after each request. Checkpoints come on top of it: one checkpoint of a speculative target and draft pair measured about 171 MB on one MTP model, so the default of 32 can hold about 5.5 GB for such a model (measured for that pair only; other models differ). Lower `ctx_checkpoints` to bound it.
- One context is kept per model, shared by every session that uses the model. A request from another conversation reuses what its prompt shares with the kept tokens (for example the system prompt and tools) and replaces the rest. On a model loaded with `fit = false`, a request that arrives while another runs uses a context of its own and does not change the kept one.
- Requests that carry images or audio, and requests with `backend_sampling = true`, are processed whole, and release the kept context first.
- Changing the context options (`n_ctx`, batch sizes, threads, `flash_attention`, KV cache types, `swa_full`, an adapter or its `scale`) starts a new kept context.
- A streaming text request whose consumer has gone stops between prompt batches; what was processed stays reusable. A request with images or audio processes its prompt whole.
- Speculative decoding (`speculative`) reuses under the same rules. The kept context is then the target and the draft context together: both are checkpointed and restored together (a checkpoint also holds the speculative state), and when the draft state cannot be restored the whole prompt is processed for both. Draft tokens the target rejected are not kept. A request that switches `speculative` on or off, or changes its settings, releases the kept context and processes its whole prompt. Each checkpoint of a speculative model is larger, because it holds the draft state as well; `ctx_checkpoints` bounds the total.

#### Tool-call grammars

While a local model writes a tool call, its output is constrained by a grammar so that the call names a declared tool and can be parsed. The grammar only applies after the format's trigger (`<tool_call>`, `[TOOL_CALLS]`, `<|tool_call>`, ...); text and reasoning before it are unconstrained. All six formats the provider detects are covered: Qwen3 JSON, Qwen XML-function, Ministral, LFM2, FunctionGemma and Gemma 4.

Set the engine with `grammar_backend`, in llama-cpp provider parameters or in an agent profile:

```toml
[agent.parameters]
grammar_backend = "llguidance"   # default; "gbnf" selects llama.cpp's GBNF grammar
```

Any other value fails provider configuration with an error naming `grammar_backend`.

- **`llguidance`** computes token masks from a token trie (about 0.3 ms per token with a 150k vocabulary, against 13 ms to 0.5 s for GBNF inside a long string value). It is schema-aware in every format: parameter names, value types, enums and required parameters follow the tool's JSON schema, and undeclared parameters are allowed only when the schema permits additional properties. Values nested inside Gemma 4 objects and arrays are checked for structure only.
- **`gbnf`** is the previous engine. It checks call structure, and parameter schemas only for the Qwen XML-function format.

Both engines are applied by rejection sampling: the sampled token is checked against the grammar, and the whole vocabulary is masked only when that token is rejected. This holds for streaming, non-streaming, structured output, speculative decoding and tokens forced by `thinking_budget`.

```mermaid
flowchart TD
  A[request with tools] --> B{grammar_backend}
  B -- gbnf --> G[GBNF grammar]
  B -- llguidance --> C[schema grammar]
  C -- schema does not compile --> D[generic grammar: structure and tool names only]
  D -- cannot be built --> G
  C -- matcher error during generation --> G
  D -- matcher error during generation --> G
```

Fallbacks are logged once per request. A mid-request failure switches to GBNF for the rest of that request instead of generating unconstrained. Builds without llguidance use GBNF.

!!! note
    A schema-aware grammar forces the most likely *allowed* token when the model wants something the schema forbids, which can produce a valid but wrong call. The tool schema is the contract. Because rejection sampling consumes an extra random number when a draw is rejected, runs with a fixed `seed` may produce different output than before.

For vision model configuration and the full option reference see the [llama-cpp provider README](https://github.com/querymt/querymt/blob/main/crates/providers/llama-cpp/README.md).

---

### izwi

Wraps [izwi-core](https://github.com/agentem-ai/izwi). Efficient local inference with Flash Attention support. CUDA builds are compiled per SM architecture for maximum performance.

**Supported platforms:**

| OS | Architecture | CPU | Metal | Accelerate | CUDA 12.9 |
|---|---|:---:|:---:|:---:|:---:|
| Linux | x86_64 | ✓ | — | — | SM 80, 86, 89, 120 (+ Flash Attn) |
| Linux | arm64 | ✓ | — | — | SM 87 (+ Flash Attn) |
| macOS | x86_64 | — | ✓ | ✓ | — |
| macOS | arm64 | — | ✓ | ✓ | — |
| Windows | x86_64 | ✓ | — | — | — |

**Configuration:**

=== "macOS (Metal)"
    ```toml
    [[providers]]
    name = "izwi"
    path = "oci://ghcr.io/querymt/izwi:stable-metal"

    [providers.config]
    model = "/path/to/model"
    ```

=== "macOS (Accelerate)"
    ```toml
    [[providers]]
    name = "izwi"
    path = "oci://ghcr.io/querymt/izwi:stable-accelerate"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux / Windows (CPU)"
    ```toml
    [[providers]]
    name = "izwi"
    path = "oci://ghcr.io/querymt/izwi:stable"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux (CUDA — RTX 30xx / A10 / A40)"
    ```toml
    # SM 86: RTX 3060, 3070, 3080, 3090, A10, A40
    [[providers]]
    name = "izwi"
    path = "oci://ghcr.io/querymt/izwi:stable-cuda12.9-sm86"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux (CUDA — RTX 40xx / L4 / L40)"
    ```toml
    # SM 89: RTX 4060, 4070, 4080, 4090, L4, L40, L40S
    [[providers]]
    name = "izwi"
    path = "oci://ghcr.io/querymt/izwi:stable-cuda12.9-sm89"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux (CUDA — A100)"
    ```toml
    # SM 80: A30, A100
    [[providers]]
    name = "izwi"
    path = "oci://ghcr.io/querymt/izwi:stable-cuda12.9-sm80"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux (CUDA — RTX 50xx / Blackwell)"
    ```toml
    # SM 120: RTX 5070, 5080, 5090, B100, B200
    [[providers]]
    name = "izwi"
    path = "oci://ghcr.io/querymt/izwi:stable-cuda12.9-sm120"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux arm64 (CUDA — Jetson Orin)"
    ```toml
    # SM 87: Jetson AGX Orin, Orin NX, Orin Nano
    [[providers]]
    name = "izwi"
    path = "oci://ghcr.io/querymt/izwi:stable-cuda12.9-sm87"

    [providers.config]
    model = "/path/to/model"
    ```

---

### mrs

Wraps [mistral.rs](https://github.com/EricLBuehler/mistral.rs). High-performance inference for Mistral and compatible architectures. CUDA x86_64 builds include both Flash Attention and cuDNN.

**Supported platforms:**

| OS | Architecture | CPU | Metal | Accelerate | CUDA 12.9 |
|---|---|:---:|:---:|:---:|:---:|
| Linux | x86_64 | ✓ | — | — | SM 80, 86, 89, 120 (+ Flash Attn + cuDNN) |
| Linux | arm64 | ✓ | — | — | SM 87 (+ cuDNN, no Flash Attn) |
| macOS | x86_64 | — | ✓ | ✓ | — |
| macOS | arm64 | — | ✓ | ✓ | — |
| Windows | x86_64 | ✓ | — | — | — |
| Windows | arm64 | ✓ | — | — | — |

**Configuration:**

=== "macOS (Metal)"
    ```toml
    [[providers]]
    name = "mrs"
    path = "oci://ghcr.io/querymt/mrs:stable-metal"

    [providers.config]
    model = "/path/to/model"
    ```

=== "macOS (Accelerate)"
    ```toml
    [[providers]]
    name = "mrs"
    path = "oci://ghcr.io/querymt/mrs:stable-accelerate"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux / Windows (CPU)"
    ```toml
    [[providers]]
    name = "mrs"
    path = "oci://ghcr.io/querymt/mrs:stable"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux (CUDA — RTX 30xx / A10 / A40)"
    ```toml
    # SM 86: RTX 3060, 3070, 3080, 3090, A10, A40
    [[providers]]
    name = "mrs"
    path = "oci://ghcr.io/querymt/mrs:stable-cuda12.9-sm86"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux (CUDA — RTX 40xx / L4 / L40)"
    ```toml
    # SM 89: RTX 4060, 4070, 4080, 4090, L4, L40, L40S
    [[providers]]
    name = "mrs"
    path = "oci://ghcr.io/querymt/mrs:stable-cuda12.9-sm89"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux (CUDA — A100)"
    ```toml
    # SM 80: A30, A100
    [[providers]]
    name = "mrs"
    path = "oci://ghcr.io/querymt/mrs:stable-cuda12.9-sm80"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux (CUDA — RTX 50xx / Blackwell)"
    ```toml
    # SM 120: RTX 5070, 5080, 5090, B100, B200
    [[providers]]
    name = "mrs"
    path = "oci://ghcr.io/querymt/mrs:stable-cuda12.9-sm120"

    [providers.config]
    model = "/path/to/model"
    ```

=== "Linux arm64 (CUDA — Jetson Orin)"
    ```toml
    # SM 87: Jetson AGX Orin, Orin NX, Orin Nano
    # Note: cuDNN included; Flash Attention not available on aarch64
    [[providers]]
    name = "mrs"
    path = "oci://ghcr.io/querymt/mrs:stable-cuda12.9-sm87"

    [providers.config]
    model = "/path/to/model"
    ```

### vllm_cpp

Wraps [vllm.cpp](https://github.com/localai-org/vllm.cpp) through the [`vllm-cpp`](https://github.com/querymt/vllm-cpp-rs) bindings: a vLLM-style scheduler (continuous batching, prefix caching) that loads safetensors snapshots and GGUF files. The provider supports text chat, streaming, tool calls, cancellation, token usage and a reported context window. Text completion, embeddings, transcription, speech and image, audio or file input are not supported.

There is no published image yet: build the plugin from a checkout and register the library. No native runtime variables are needed.

**Example:**

```toml
[[providers]]
name = "vllm_cpp"
path = "/path/to/libqmt_vllm_cpp.so"

[providers.config]
model = "Qwen/Qwen3-0.6B"
```

```sh
# CPU (the build without a backend feature)
cargo build --release -p qmt-vllm-cpp --features native
# NVIDIA (needs the CUDA toolkit; one SM per build)
VLLM_CPP_CUDA_ARCHITECTURES=86 cargo build --release -p qmt-vllm-cpp --features native,cuda
```

The library is `target/release/libqmt_vllm_cpp.so` (`.dylib` on macOS). Register it in your `providers.toml` as shown above. The plugin build does not produce `qmt`; use an installed QueryMT CLI or build it separately with `cargo build --release -p querymt-cli --bin qmt` and use `target/release/qmt`.

```sh
qmt --provider vllm_cpp 'What is 17 plus 25?'
```

**Local model recipes:** Pull a format 1 recipe to cache it, then use it from the CLI or a local agent session without contacting the Hub. vLLM recipes are not offered to peers. This recipe pins a safetensors snapshot:

```toml
format = 1
id = "qwen3-06b-vllm"
title = "Qwen3 0.6B"
[provider]
factory = "vllm_cpp"
[model]
ref = "hf:Qwen/Qwen3-0.6B"
revision = "c1899de289a04d12100db370d81485cdf75e47ca"
[config]
max_model_len = 8192
max_tokens = 512
enable_thinking = false
```

Save the example as `qwen3-06b-vllm.toml`, then pull by path and run by id:

```sh
qmt recipes pull ./qwen3-06b-vllm.toml
qmt --recipe qwen3-06b-vllm 'What is 17 plus 25?'
```

For one standalone GGUF, use `ref = "hf:Qwen/Qwen3-0.6B-GGUF:Qwen3-0.6B-Q8_0.gguf"` in `[model]` and omit the snapshot's revision (or pin the GGUF repository's revision instead). Do not use a split GGUF or a projector file.

On CUDA, the provider rejects GGUF files containing IQ3_S, IQ1_M, or MXFP4, except in `token_embd.weight` when `output.weight` is separate. The missing kernels were identified from source, not by running CUDA tests. This check can reject a file the loader would have expanded and run; use another quantization or safetensors.

**Build features and devices:**

| Feature | Backend | Status |
|---|---|---|
| none | CPU | Linux x86_64 verified |
| `cuda` | NVIDIA CUDA | Checked on an RTX 3090 (SM 86); needs `VLLM_CPP_CUDA_ARCHITECTURES` at build time |
| `vulkan` | Vulkan | Qwen3-0.6B exercised on an AMD integrated GPU. Requires Vulkan SDK, an eligible Vulkan 1.1 compute device and 16-bit storage |
| `metal` | Apple Metal | Qwen3-0.6B exercised on Apple silicon. This native pin accepts `OPTForCausalLM` and `Qwen3ForCausalLM` only |
| `rocm` | AMD ROCm | Qwen3-0.6B exercised on gfx1152. Requires a usable HIP runtime and matching `VLLM_CPP_HIP_ARCHITECTURES` |

Never build this crate with `--all-features`: the bindings refuse some combinations and each backend needs its SDK. `mlx` and `triton-aot` are not offered.

For NVIDIA cards, prefer `cuda-cutlass`: the engine builds its CUDA FlashAttention-2 kernels only with the CUTLASS headers. On an RTX 3090 with Qwen3 4B and a 4,000-token context, decode rose from 4.5 to 68 tokens/s. Point `VLLM_CPP_CUTLASS_DIR` at CUTLASS 4.5.0 or newer (4.6.1 tested):

```sh
VLLM_CPP_CUTLASS_DIR=/path/to/cutlass VLLM_CPP_CUDA_ARCHITECTURES=86 \
  cargo build --release -p qmt-vllm-cpp --no-default-features --features native,cuda-cutlass
```

Generated text can differ from a build without CUTLASS and between parallel and single requests. CUTLASS headers are [BSD-3-Clause](https://raw.githubusercontent.com/NVIDIA/cutlass/v4.6.1/LICENSE.txt); binary redistribution must reproduce the copyright notice, conditions, and disclaimer.

`device = "auto"` (the default) is required for Vulkan, Metal and ROCm. An unavailable accelerator, unsupported architecture or failed queue creation can select CPU. The provider logs which device was requested, which backends were built, and the predicted selection when known. A prediction or a correct reply alone does not establish accelerator execution. `device = "cpu"` requires CPU. `device = "cuda"` requires a CUDA build for the device architecture and a working device; it refuses fallback.

On Jetson Orin, build with NVIDIA's Jetson CUDA 12.6 packages and `VLLM_CPP_CUDA_ARCHITECTURES=87` (compute capability 8.7). The CUDA packages for ARM servers fail on Jetson at the first request.

This Vulkan backend has no sampling kernels: at nonzero temperature each token is sent to the CPU for sampling. On one RTX 3090, the same short reply took 1.5 s at temperature 0 versus 57 s at 0.6. Prefer CUDA on NVIDIA cards, or configure `temperature = 0` if greedy decoding suits the task. The provider never changes the configured temperature.

**Configuration options:**

| Key | Type | Default | Range / values | Meaning |
|---|---|---|---|---|
| `model` | string | required | existing path, `owner/repo`, `hf:owner/repo`, `hf:owner/repo:file.gguf` | An existing path takes precedence and needs no Hub access |
| `hf_file` | string | unset | non-empty | Select a GGUF file instead of the safetensors snapshot; it must agree with any filename in `model` |
| `revision` | string | `main` | branch, tag or commit | Recipe-compatible Hugging Face revision, resolved once per engine load. Pin a commit for reproducible loads |
| `hf_revision` | refused | unset | not accepted | Use `revision`; the draft spelling is rejected |
| `hf_cache_dir` | path | default hub cache | | The Hugging Face cache to use |
| `offline` | bool | `false` | | Skip the Hub entirely; a cache miss is an error naming `offline` |
| `device` | string | `auto` | `auto`, `cpu`, `cuda` | See above |
| `n_threads` | integer | native default | 1 to 512 | Shared CPU thread setting |
| `max_model_len` | integer | fitted when estimable | 1 to 2147483647 | Context limit in tokens; reported to the agent as the context window |
| `n_ctx` | refused | unset | not accepted | Use `max_model_len`; this spelling is retained only to report the error |
| `max_num_seqs` | integer | `1` | 1 to 64 | Generations that run at the same time; further requests wait for a free slot |
| `num_blocks` | integer | derived | at least 2 | Size of the KV block pool in blocks, passed to native unchanged |
| `kv_cache_memory_bytes` | integer | unset | at least 1 | Memory budget from which native sizes the KV block pool |
| `prefix_caching` | bool | native default | | Reuse cached prompt prefixes. Native default: on for ordinary models, off for hybrid ones such as Qwen3.5 |
| `tool_parser` | string | detected | a native parser name | See "Tool calls" below |
| `reasoning_parser` | string | detected | a native parser name | Native reasoning parser |
| `system` | string or list | none | | System prompts, joined with a blank line into one system message |
| `max_tokens` | integer | `4096` | at least 1 | Output-token cap of a reply; a per-request value replaces it |
| `temperature` | number | native default | 0 to 2 | Sampling temperature |
| `top_p` | number | native default | greater than 0, at most 1 | Nucleus sampling |
| `top_k` | integer | native default | 0 to 2147483647 | Number of candidates; zero disables |
| `min_p` | number | native default | 0 to 1 | Minimum relative probability |
| `seed` | integer | native default | 0 to 4294967295 | Sampling seed |
| `repeat_penalty` | number | native default | finite, positive | Sent as `repetition_penalty` |
| `presence_penalty` | number | native default | -2 to 2 | Penalize previously seen tokens |
| `frequency_penalty` | number | native default | -2 to 2 | Penalize tokens by frequency |
| `enable_thinking` | bool | unset | true or false | Shorthand for `chat_template_kwargs.enable_thinking`; conflicting values are an error |
| `chat_template_kwargs` | table | unset | not `messages`, `tools`, `chat_template`, `tokenize` | Extra chat-template variables sent with every request, for example `{ enable_thinking = false }` |

The bindings use `HF_ENDPOINT` for online lookup. Revision checks allow two seconds if the requested snapshot or GGUF is fully cached, or 60 seconds otherwise; these deadlines do not apply to downloads. If the Hub is unreachable, the provider warns and uses the complete cached revision. HTTP errors and wrong-commit responses do not fall back.

**Coming from llama.cpp:**

| Setting | `llama_cpp` | `vllm_cpp` |
|---|---|---|
| Checkpoint | `model` (GGUF) | `model` (GGUF or safetensors snapshot) |
| Hub revision | `revision` | `revision` |
| CPU threads | `n_threads` | `n_threads` (shared by the native CPU pools) |
| Context window | `n_ctx` | `max_model_len` |
| Prompt reuse | `cache_prompt` | `prefix_caching` (reuse cached prefixes) |
| System prompts | `system` | `system` |
| Reply token limit | `max_tokens` | `max_tokens` |
| Temperature | `temperature` | `temperature` |
| Sampling controls | `top_p`, `top_k`, `min_p`, `seed`, `repeat_penalty` | Same keys; defaults and ranges can differ |
| Thinking toggle | `enable_thinking` | `enable_thinking` |

Do not copy `devices`, `n_gpu_layers`, or KV cache types into the `vllm_cpp` configuration.

`gpu_memory_utilization` is not a key: native accepts the value and sizes nothing with it. Like every provider, the QueryMT host removes keys the schema does not name before the provider sees them, so a misspelled key in `[providers.config]` is dropped, not reported. A program that opens the provider directly gets an error naming the key.

**Context size and the KV pool.** `model` alone is enough only when the provider can estimate memory. For GGUF, automatic sizing covers Qwen3 (`qwen3`), Muse Glimmer (`muse-glimmer`), Laguna (`laguna`), Kolibri1 (`kolibri1`), and Flint (`flint`) with supported tensor encodings and known KV geometry. It does not cover Qwen3.5 (`qwen35`), Qwen3.5 MoE (`qwen35moe`), Qwen3-Next (`qwen3next`), or Qwen4 (`qwen4exp`). Safetensors fitting also excludes hybrid/recurrent cache layouts such as Qwen3.5, Qwen3.5 MoE, and Qwen3-Next; the bundled Qwen4 loader does not support safetensors.

When fitting is available, the provider tries the trained length capped at 32,768, then strictly smaller 16,384 and 8,192 candidates. It checks weights, KV storage (BF16 by default), and a 1 GiB reserve against available memory, counting shared RAM once. These are estimates, not reservations. When device memory is unreadable, it checks weights and reserve against system RAM and uses 8,192 tokens or the trained length if shorter, warning that device fit is unverified. GGUF weights can partly expand in memory: an 8B Q4_K checkpoint can need about 11 GiB for weights alone.

For an unknown cache layout, set both `max_model_len` and `kv_cache_memory_bytes`. For example, MiMo 9B Q8_0 (`qwen35` GGUF) on a 24 GB card uses `max_model_len = 32768` and `kv_cache_memory_bytes = 2415919104`. An explicit context bypasses fitting but does not guarantee a fit; exceeding the trained length can degrade results.

**Chats with hybrid models.** For Qwen3.5 and other hybrid or recurrent models, set `prefix_caching = true`. Native leaves it off for them and then reads the whole conversation again for every request. With MiMo 9B Q8_0 on an RTX 3090, a 14-turn agent session took 263 seconds with it and 2,040 without. New text is still read slowly there, about 28 seconds for 4,300 tokens. The usage counter reports no cached tokens even when they are reused.

Unless either pool override is set, `num_blocks = max_num_seqs × ceil(max_model_len / 32) + 1` (including native's null block). `8192` with one sequence gives 257 blocks. A model with multiple cache groups may need more blocks; increase `num_blocks` if the load error names the KV capacity. Do not combine `num_blocks` and `kv_cache_memory_bytes`. The native warning about `gpu_memory_utilization` does not mean the provider used that setting.

A prompt that reaches the context limit is refused by native and reported as `context_window_exceeded`, so the agent's compaction can act.

**Tool calls.** No parser setting is needed for Qwen3. If native detects Hermes and the raw template includes the literal `<tool_call>` marker, the provider selects `kolibri1`, which parses Hermes calls without the auto-call constraint that can cause repeated calls. Otherwise native selects the parser. An explicit `tool_parser` wins, including `hermes` and `qwen3`, which can repeat calls. A wrong name may fail only at first chat.

Native reports `tool_calls` whenever it streamed a call, also when the output cap cut the reply. The provider therefore ends a reply as `length` when any call's arguments are not a complete JSON object; calls with complete arguments are still completed, the cut one is not.

**Cancellation.** Native sends keep-alives once a second during prefill by default. The first native keep-alive before output opens the stream with response metadata so the agent can cancel before the first token. Without keep-alives the host can wait until the first token. This does not interrupt model loading or waiting for a free slot. Dropping the stream never joins the worker: it requests a stop at the next native callback. Native computation can continue after that callback returns and delay the next request.

**Environment variables** (read by native; set them in the host's environment, the provider never does):

| Variable | Effect |
|---|---|
| `VT_SERVER_MAX_NEW_TOKENS` | Optional native reply cap, separate from the configured or per-request `max_tokens`. No extra cap by default; a positive cap is logged at load |
| `VT_SERVER_SSE_PING_S` | Prefill keep-alive interval in seconds; default 1, set 0 to disable |
| `VLLM_CPP_CPU_THREADS` | Optional CPU thread override if no `n_threads` has been selected |

The first explicit `n_threads` wins over the thread variable if neither CPU pool has read its setting. Omission does not lock a choice. Later conflicting requests keep the active setting and warn, including on an engine cache hit.

Native writes its own diagnostics to stderr, and logs every chat request there at INFO with the rendered prompt: treat captured stderr as containing prompts.

---

## Complete configuration recipes

Drop one of these into `~/.qmt/providers.toml` and adjust paths as needed.

### Cloud APIs only

No config needed — `repo.query.mt` handles this automatically on first run. If you want explicit control:

```toml
[[providers]]
name = "openai"
path = "oci://ghcr.io/querymt/openai:stable"

[[providers]]
name = "anthropic"
path = "oci://ghcr.io/querymt/anthropic:stable"

[[providers]]
name = "google"
path = "oci://ghcr.io/querymt/google:stable"
```

### Cloud + local llama-cpp on macOS Apple Silicon

```toml
[[providers]]
name = "openai"
path = "oci://ghcr.io/querymt/openai:stable"

[[providers]]
name = "anthropic"
path = "oci://ghcr.io/querymt/anthropic:stable"

[[providers]]
name = "llama-cpp"
path = "oci://ghcr.io/querymt/llama-cpp:stable-metal"

[providers.config]
model = "/path/to/model.gguf"
n_ctx = 8192
n_gpu_layers = 99
flash_attention = "auto"
```

### Fully local on Linux with NVIDIA RTX 40-series

```toml
# llama-cpp: single CUDA build, all SM supported at runtime
[[providers]]
name = "llama-cpp"
path = "oci://ghcr.io/querymt/llama-cpp:stable-cuda12.9"

[providers.config]
model = "/path/to/model.gguf"
n_ctx = 8192
n_gpu_layers = 99
flash_attention = "enabled"

# izwi: SM 89 for RTX 4060/4070/4080/4090
[[providers]]
name = "izwi"
path = "oci://ghcr.io/querymt/izwi:stable-cuda12.9-sm89"

[providers.config]
model = "/path/to/model"

# mrs: SM 89 for RTX 4060/4070/4080/4090
[[providers]]
name = "mrs"
path = "oci://ghcr.io/querymt/mrs:stable-cuda12.9-sm89"

[providers.config]
model = "/path/to/model"
```

### Fully local on macOS Apple Silicon

```toml
[[providers]]
name = "llama-cpp"
path = "oci://ghcr.io/querymt/llama-cpp:stable-metal"

[providers.config]
model = "/path/to/model.gguf"
n_ctx = 8192
n_gpu_layers = 99

[[providers]]
name = "izwi"
path = "oci://ghcr.io/querymt/izwi:stable-metal"

[providers.config]
model = "/path/to/model"

[[providers]]
name = "mrs"
path = "oci://ghcr.io/querymt/mrs:stable-metal"

[providers.config]
model = "/path/to/model"
```

### Fully local on Linux (CPU only)

```toml
[[providers]]
name = "llama-cpp"
path = "oci://ghcr.io/querymt/llama-cpp:stable"

[providers.config]
model = "/path/to/model.gguf"
n_ctx = 4096
n_gpu_layers = 0

[[providers]]
name = "mrs"
path = "oci://ghcr.io/querymt/mrs:stable"

[providers.config]
model = "/path/to/model"
```

---

## Further reading

- [Plugin Configuration](../plugins/configuration.md) — full `providers.toml` field reference, OCI signature verification, JSON/YAML format
- [OCI Plugins](../plugins/oci_plugins.md) — how OCI image resolution and caching works
- [llama-cpp provider README](https://github.com/querymt/querymt/blob/main/crates/providers/llama-cpp/README.md) — vision models, full config reference, troubleshooting
