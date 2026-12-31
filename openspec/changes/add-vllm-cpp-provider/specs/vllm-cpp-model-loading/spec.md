## ADDED Requirements

### Requirement: Plugin identity and configuration
The native ABI plugin SHALL identify as `vllm_cpp`, advertise custom models and a closed JSON schema, and list the configured `model`. Direct opens SHALL reject unknown keys and mistyped values by key. Accept host-pruned JSON, including `system` arrays of strings or objects with `text` and optional `cache`. The host strips undeclared top-level keys, so a typo need not reach the provider.

#### Scenario: Plugin describes itself
- **WHEN** a host loads the built `vllm_cpp` plugin library and asks it to describe itself
- **THEN** the name is `vllm_cpp`, custom models are supported, and the configuration schema lists `model` and `max_model_len` and allows no additional properties

#### Scenario: Configured model is listed
- **WHEN** models are listed for a configuration with `model = "Qwen/Qwen3-0.6B"`
- **THEN** the list is exactly `["Qwen/Qwen3-0.6B"]`

#### Scenario: Unknown configuration key is rejected by a direct open
- **WHEN** the factory is opened directly with a configuration that contains `gpu_memory_utilization = 0.9`
- **THEN** opening fails with an error naming `gpu_memory_utilization`, and no model is resolved or loaded

#### Scenario: Host-built configuration is accepted
- **WHEN** a configuration with `model`, `max_model_len = 2048`, `system = ["Be brief.", {"text": "Use tools.", "cache": {...}}]` and the builder keys `timeout_seconds` and `stream` is pruned with the host's schema pruning and then parsed by the provider
- **THEN** it parses without an error, the system prompts are `Be brief.` and `Use tools.`, and neither `timeout_seconds` nor `stream` reaches the provider

### Requirement: Model and Hub references
Require `providers.config.model` (string): existing directory or GGUF, `owner/repo`, `hf:owner/repo` or `hf:owner/repo:file.gguf`. Existing paths SHALL win without Hub access. Name `model` for missing or invalid references. Hub-only options: `hf_file` (GGUF filename instead of snapshot), `revision` or `hf_revision` (never both; branch, tag or commit, default `main`), `hf_cache_dir` (default Hub cache path). Reject these on local paths naming the key.

#### Scenario: Local model path is used as given
- **WHEN** `model` is the path of an existing directory and no `hf_*` key is set
- **THEN** the engine is loaded from that directory and no Hugging Face cache or network is used

#### Scenario: Prefixed Hub references select the same model
- **WHEN** `model` uses `hf:owner/repo` or `hf:owner/repo:file.gguf`
- **THEN** it resolves and shares an engine key like `owner/repo` with the equivalent `hf_file`, if any
- **AND** a conflicting `hf_file` is rejected with an error naming `model` and `hf_file`

#### Scenario: Missing model is rejected
- **WHEN** a `vllm_cpp` provider is opened without a `model` key
- **THEN** opening fails with an error naming `model`

#### Scenario: Model that is neither a path nor a repository is rejected
- **WHEN** `model = "missing-model.gguf"` and no such file exists
- **THEN** opening fails with an error naming `model`, and no network request is made

#### Scenario: Recipe and draft revisions survive host pruning
- **WHEN** a recipe sets `revision` or an existing draft configuration sets `hf_revision`
- **THEN** the host preserves either setting, the same revision selects the same engine, different revisions select different engines, and setting both keys fails

#### Scenario: Hub options with a local path are rejected
- **WHEN** `model` is the path of an existing directory and `hf_revision = "main"` is set
- **THEN** opening fails with an error naming `hf_revision`

### Requirement: Offline resolution
The provider SHALL accept `offline` (boolean, default `false`). With `offline = true` a repository `model` SHALL be resolved from the Hugging Face cache only, without any network request. When the cache does not hold it, opening SHALL fail with an error naming `offline`.

#### Scenario: Unreachable Hub uses only a complete requested revision
- **WHEN** online resolution fails with a connection, DNS, or timeout error
- **THEN** a complete cached snapshot or GGUF for the requested revision is used with one warning; an incomplete cache preserves the network error
- **AND** Hub HTTP errors and responses naming the wrong commit do not fall back

#### Scenario: Revision lookup allows a slow first download
- **WHEN** online resolution checks the requested revision
- **THEN** the lookup has a two-second deadline only if that revision is fully cached, and a 60-second deadline otherwise

#### Scenario: Offline cache miss names the offline key
- **WHEN** `model = "owner/not-cached"`, `offline = true` and `hf_cache_dir` is an empty directory
- **THEN** opening fails with an error naming `offline`, and no network request is made

### Requirement: Device selection
The provider SHALL accept `providers.config.device` (string): `auto` by default selects among compiled backends, `cpu` requires CPU, `cuda` requires CUDA without fallback. Reject other values naming `device`. Reject explicit CUDA in a non-CUDA build before resolution or download, naming the setting and missing feature.

#### Scenario: Device defaults to auto
- **WHEN** a configuration has no `device` key
- **THEN** the engine is loaded with the native automatic device selection

#### Scenario: Unknown device is rejected
- **WHEN** `device = "vulkan"` is configured
- **THEN** opening fails with an error naming `device`

#### Scenario: CUDA device without the CUDA build is rejected
- **WHEN** a plugin built without the `cuda` feature is opened with `device = "cuda"` and a `model` that is not in any cache
- **THEN** opening fails with an error naming `device` and the `cuda` feature, and the model is not resolved or downloaded

### Requirement: Context size follows the checkpoint unless pinned
`providers.config.max_model_len` SHALL be optional (integer, 1 to 2,147,483,647 tokens). The provider SHALL pin an explicit value unchanged without automatic fitting. An omitted value SHALL use the memory fit below only when the checkpoint can be estimated. The pinned value determines the pool calculation and reported window. Invalid explicit sizes and `providers.config.n_ctx` SHALL fail before resolution, naming `max_model_len`.

#### Scenario: Context follows both checkpoint formats
- **WHEN** both checkpoints have estimable weights and KV geometry, memory suffices, and only `model` is set for a safetensors snapshot trained for 40960 tokens and a GGUF trained for 8192
- **THEN** the respective loads and reported windows are 32768 and 8192, with derived pools of 1025 and 257 blocks at one sequence and block size 32
- **AND** opening either again reuses its loaded engine without another metadata lookup

#### Scenario: Unknown training length needs an explicit size
- **WHEN** the trained length is missing, invalid or ambiguous and no size is set
- **THEN** opening fails before engine load with an example setting `max_model_len`; a valid explicit size bypasses the inference and the 32768 ceiling

#### Scenario: Wrong context spelling is refused through the host
- **WHEN** `n_ctx = 8192` is present, even alongside `max_model_len`
- **THEN** both direct and host-built opens reject `n_ctx` and direct the user to `max_model_len` before any download

### Requirement: Automatic context fits before allocation
For an omitted size, estimable weights and KV geometry, and a readable device budget, the provider SHALL choose the largest candidate fitting estimated weights, pool and a 1024 MiB reserve. Candidates are the trained limit capped at 32768, then 16384 and 8192 if smaller. If no candidate fits or a safe estimate is unavailable it SHALL refuse before loading and name `max_model_len`. It SHALL NOT retry a failed load.

#### Scenario: Resident storage sets the estimate
- **WHEN** a checkpoint has ordinary full or sliding attention and known weight storage
- **THEN** the estimate accounts for resident weight expansion and native KV storage width, pricing sliding layers as full attention

#### Scenario: Memory reduces the reported window
- **WHEN** a 40960-token checkpoint fits only 16384 or only 8192, taking concurrency and any fixed pool into account
- **THEN** exactly one load uses that size, the agent receives that window and the load line identifies memory as the limit
- **AND** a shorter trained length is never rounded up

#### Scenario: Unknown free device memory uses a small window
- **WHEN** free device memory cannot be read, model shape is known, and weights plus reserve fit available system RAM
- **THEN** the provider chooses `min(trained, 8192)` subject to KV pool capacity, and warns and records that free device memory is unknown and `max_model_len` can be raised

#### Scenario: Default context exceeds memory
- **WHEN** the smallest candidate fails the estimate, the host budget is unknown, or the model shape is unknown
- **THEN** no load starts and the error explains the reason and names `max_model_len`; for an unknown model shape or cache layout it also names `kv_cache_memory_bytes`
- **AND** if the selected load itself runs out of memory the error retains the native reason and suggests a smaller size where possible

#### Scenario: Multiple cache groups need more blocks
- **WHEN** native rejects the block pool because the cache groups together need more blocks
- **THEN** the error preserves the diagnostic and names `num_blocks` as the remedy rather than suggesting only a shorter context

### Requirement: Concurrency and KV capacity
Load `max_num_seqs` (integer 1 to 64, default 1) concurrent sequences. Default blocks: `max_num_seqs x ceil(max_model_len / native block size) + 1` (32 tokens/block). Reject overflow above 2147483647 naming `max_model_len`. Pass either integer `num_blocks` (at least 2) or `kv_cache_memory_bytes` (at least 1 byte; native sizes the pool) unchanged. Setting both SHALL fail naming both. Exclude `gpu_memory_utilization`: it does not size the pool.

#### Scenario: Concurrency defaults to one
- **WHEN** a configuration sets only `model` and `max_model_len`
- **THEN** the engine is loaded with 1 concurrent sequence

#### Scenario: Pool is derived from context size and concurrency
- **WHEN** a configuration sets `max_model_len = 8192` and no pool key, and a second one sets `max_model_len = 2048` and `max_num_seqs = 2`
- **THEN** the first engine is loaded with 257 blocks and the second with 129 blocks

#### Scenario: Explicit pool size is passed unchanged
- **WHEN** a configuration sets `max_model_len = 8192` and `num_blocks = 1024`, and a second one sets `max_model_len = 8192` and `kv_cache_memory_bytes = 1073741824`
- **THEN** the first engine is loaded with 1,024 blocks, and the second with a memory budget of 1,073,741,824 bytes and no block count of the provider's own

#### Scenario: Both pool keys are rejected
- **WHEN** a configuration sets both `num_blocks = 1024` and `kv_cache_memory_bytes = 1073741824`
- **THEN** opening fails with an error naming `num_blocks` and `kv_cache_memory_bytes`, and the model is not loaded

### Requirement: Caching and parser selection
The provider SHALL pass optional `prefix_caching` (boolean), `tool_parser` and `reasoning_parser` (non-empty strings) unchanged at load. Native validates names at first chat. Use native defaults for omitted values except where specified.

Only when `tool_parser` is absent, native detection selects `hermes` and the raw template contains literal `<tool_call>`, the provider SHALL select `kolibri1`. Leave all other automatic choices to native. Do not generate a probe or retry.

#### Scenario: Load options reach the native engine
- **WHEN** `max_model_len = 2048`, `max_num_seqs = 2`, `prefix_caching = true` and `tool_parser = "hermes"` are configured
- **THEN** the engine is loaded with a context limit of 2,048 tokens, 2 concurrent sequences, prefix caching on and the `hermes` tool parser

#### Scenario: Unset load options keep the native defaults
- **WHEN** a configuration sets only `model` and `max_model_len = 2048` for a checkpoint without a matching Hermes marker
- **THEN** the engine is loaded with the native defaults for every load option except the context limit of 2,048 tokens, 1 concurrent sequence and the derived pool of 65 blocks

#### Scenario: Hermes marker selects the working parser
- **WHEN** a safetensors or GGUF template matches the native Hermes row and no parser is configured
- **THEN** the engine loads with `kolibri1` without sending a chat request

#### Scenario: No match or higher priority marker preserves detection
- **WHEN** no template is available, no marker matches, or a more specific marker such as `<function=` also occurs with `<tool_call>`
- **THEN** no parser override is supplied

#### Scenario: Explicit tool parser wins
- **WHEN** a matching model is opened with `hermes`, `qwen3` or another explicit name
- **THEN** the exact supplied name is passed through even if a different parser would avoid repeated calls

### Requirement: Invalid load options are rejected
A load option outside its range SHALL be rejected when the provider is opened, with an error naming the key, before the model is loaded.

#### Scenario: Out-of-range load option is rejected
- **WHEN** a configuration sets `max_num_seqs = 0`, or `max_num_seqs = 65`, or `max_model_len = 0`, or `num_blocks = 1`, or `kv_cache_memory_bytes = 0`, or `tool_parser = ""`, or `max_model_len = 2147483647` with `max_num_seqs = 64` and no pool key
- **THEN** opening fails with an error naming the offending key, and the model is not loaded

### Requirement: Engine identity and reuse
One factory SHALL share one loaded engine for identical keys. A hit makes no resolution, download or load. Resolve repositories only on a miss. Different keys replace the cached engine for subsequent opens.

Key only on the canonical local path or repository with `hf_file`, effective `revision` and `hf_cache_dir` as supplied, plus `device`, `max_model_len`, `max_num_seqs`, `num_blocks`, `kv_cache_memory_bytes`, `prefix_caching`, `tool_parser` and `reasoning_parser`.

#### Scenario: Second provider reuses the loaded engine
- **WHEN** two providers are opened with identical configuration on a real model
- **THEN** the model is loaded once, and both providers answer a chat request
- **AND** this is verified by a live test that counts the loads of the factory

#### Scenario: Sampling defaults do not reload the model
- **WHEN** two providers are opened with the same `model` and load options but different `offline`, `system`, `max_tokens`, `temperature`, `top_p` and `chat_template_kwargs`
- **THEN** both have the same engine identity

#### Scenario: Different load option reloads the model
- **WHEN** two providers are opened with the same `model` but `max_model_len = 2048` and `max_model_len = 4096`
- **THEN** they have different engine identities

#### Scenario: Local path spellings share one engine
- **WHEN** two providers are opened with `model` set to a file and to a symbolic link to that file
- **THEN** both have the same engine identity, and each load is asked for the path as it was written

#### Scenario: Loaded engine is reused without resolving the model
- **WHEN** a provider is opened on `model = "owner/repo"` with `offline = false`, and then a second provider with the same model reference and load options
- **THEN** the model is resolved once and loaded once, and the second open neither resolves nor loads

### Requirement: Engine replacement
On a miss the provider SHALL release an idle cached engine before measuring free memory and loading the replacement. Warn on replacing a still-held engine; keep it usable for existing providers and generations until the last owner releases it, then free it.

#### Scenario: Idle engine drops before preflight
- **WHEN** the last provider on a repository model closes and the next open uses the cached local recipe path for the same model
- **THEN** the idle engine is freed before the new memory measurement and load, even if the new load fails

#### Scenario: Replaced engine serves its providers
- **WHEN** a provider is opened on model A, then a provider on model B, and the first provider receives a chat request
- **THEN** the first provider answers from model A, and a warning that model A is still in use was logged when model B was loaded

### Requirement: Capabilities and load diagnostics
Report streaming, per-request `max_tokens` and the pinned window, not reasoning effort, tool updates or prompt caching. Log at info on load: resolved path, requested device, compiled backends, native ABI version, `max_model_len` and origin, `max_num_seqs`, pool size and whether derived. For `auto` predicting CPU in a GPU build, warn with the architecture. The provider SHALL NOT log message content, tool arguments or Hub tokens at any level.

#### Scenario: Configured context size is reported
- **WHEN** a provider is opened with `max_model_len = 8192`
- **THEN** its capabilities report a context window of 8,192 tokens, streaming, and the `max_tokens` option

#### Scenario: Load summary names model, device and limits
- **WHEN** an engine is loaded with `device = "cpu"`, `max_model_len = 2048`, `max_num_seqs = 2` and no pool key
- **THEN** the load log line contains the model path, `cpu`, `2048`, `2`, the derived pool size `129` and the native ABI version

#### Scenario: Load reports context origin and device evidence
- **WHEN** `device = "auto"` is used with a compiled GPU backend and a derived context
- **THEN** the log identifies the context origin (explicit, trained, capped or memory-limited) and predicted device, warns with the architecture for a CPU prediction and never equates prediction with observed execution

### Requirement: Embedded runtime defaults
Default to no additional output cap, one-second prefill pings and native threads. Honor `VT_SERVER_MAX_NEW_TOKENS`, `VT_SERVER_SSE_PING_S` and `VLLM_CPP_CPU_THREADS`; the first explicit `providers.config.n_threads` (integer 1 to 512) before pool use overrides CPU sizing. Conflicts SHALL warn and keep the first count even on reuse. Never change the environment or unrelated providers. Warn at load naming the cap and its variable only when active.

#### Scenario: Embedded settings need no environment
- **WHEN** two providers open without these variables or explicit thread settings
- **THEN** they share the embedded defaults, native CPU defaults remain in effect and the process environment is unchanged

#### Scenario: Operator settings and shared threads
- **WHEN** the operator sets a positive token cap, disables pings and sets 8 threads, and the first provider explicitly requests 4 threads
- **THEN** the cap and disabled pings remain effective, the requested shared count is 4, and later providers omitting the count or requesting 4 succeed
- **AND** without an explicit initial count the operator's 8 would apply

#### Scenario: First explicit thread count before pool use wins
- **WHEN** an earlier provider omitted `n_threads` and a later one requests 4 before either CPU pool reads its setting
- **THEN** 4 becomes the shared request, including when a thread variable was supplied

#### Scenario: Thread count conflicts are explicit
- **WHEN** a provider requests 8 after an explicit 4 or after a pool has already read 4
- **THEN** opening succeeds with 4 retained and a warning naming `n_threads`, 8 and 4
- **AND** invalid values such as 0, 513 or a non-integer still fail opening with the key named

#### Scenario: Active native output cap is warned about at load
- **WHEN** separate processes load with `VT_SERVER_MAX_NEW_TOKENS` unset, set to `128`, and set to `0`
- **THEN** only the second warns and names `128` and `VT_SERVER_MAX_NEW_TOKENS`

### Requirement: Factory release and surviving providers
Release SHALL stop all currently running generations at their next native event and wait for them to end and release their engine references, at most ten seconds. Warn and return on timeout. A reader still listening gets a release error without a done event. Existing providers SHALL remain usable; later generations are not stopped by that release.

#### Scenario: Factory release stops running generations
- **WHEN** the factory is released while a generation is running and its reply stream is still open
- **THEN** the generation is told to stop at its next native event, the release returns after it has ended, and the reply stream ends with an error that names the release and delivers no done event

#### Scenario: Factory release does not wait forever
- **WHEN** the factory is released while a generation produces no native event and does not end
- **THEN** the release returns when the wait limit has passed, and a warning is logged

#### Scenario: Release waits for the engine to be freed
- **WHEN** the factory is released while a running generation is the last holder of its engine
- **THEN** the release returns only after that engine was freed

#### Scenario: Provider chats after its factory was released
- **WHEN** a provider is opened, its factory is released, and the provider then receives a chat request
- **THEN** the reply completes with its done event and is not stopped

### Requirement: A small public model answers
The provider SHALL load the public checkpoint `Qwen/Qwen3-0.6B` (safetensors) with an unpatched native library and answer a chat request on the CPU. This is verified by a live test that is ignored unless `QMT_RUN_LIVE_VLLM_CPP=1` is set.

#### Scenario: Small model answers on CPU
- **WHEN** a provider is opened with `model = "Qwen/Qwen3-0.6B"`, `device = "cpu"`, `max_model_len = 2048` and `chat_template_kwargs = { enable_thinking = false }`, and is asked for the sum of 17 and 25 with `max_tokens = 64`
- **THEN** the reply text contains `42`, the finish reason is `stop`, and usage reports more than 0 input tokens and more than 0 output tokens
