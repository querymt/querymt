# Spec Delta

## Purpose

Defines how the `vllm_cpp` provider is registered, configured and loaded: model references and Hugging Face resolution, device selection, the context size and the KV block pool, other load options, engine sharing between providers, the capabilities and context window it reports, and how it is released at shutdown.

## ADDED Requirements

### Requirement: The vllm_cpp provider is a native plugin
QueryMT SHALL offer a provider named `vllm_cpp` as a native plugin for the host's native plugin ABI. It SHALL describe itself with that name, with support for user-managed custom models, and with a JSON schema of its configuration. Listing models SHALL return the configured `model` value.

#### Scenario: Plugin describes itself
- **WHEN** a host loads the built `vllm_cpp` plugin library and asks it to describe itself
- **THEN** the name is `vllm_cpp`, custom models are supported, and the configuration schema lists `model` and `max_model_len` and allows no additional properties

#### Scenario: Configured model is listed
- **WHEN** models are listed for a configuration with `model = "Qwen/Qwen3-0.6B"`
- **THEN** the list is exactly `["Qwen/Qwen3-0.6B"]`

### Requirement: Unknown configuration keys are rejected for direct callers
A caller that opens the provider directly, without the QueryMT host, SHALL get an error naming the key when the configuration holds a key that the configuration schema does not name, or a value of the wrong type for a known key. The QueryMT host removes keys that the schema does not name before the provider sees them, so this requirement does not promise an error for a mistyped key in `[providers.config]`.

#### Scenario: Unknown configuration key is rejected by a direct open
- **WHEN** the factory is opened directly with a configuration that contains `gpu_memory_utilization = 0.9`
- **THEN** opening fails with an error naming `gpu_memory_utilization`, and no model is resolved or loaded

### Requirement: Host-built configuration is accepted
The provider SHALL accept the configuration JSON that the QueryMT host builds for it: `system` as an array whose entries are strings or objects with `text` and an optional `cache`, and any builder key that the provider's schema does not name already removed by the host.

#### Scenario: Host-built configuration is accepted
- **WHEN** a configuration with `model`, `max_model_len = 2048`, `system = ["Be brief.", {"text": "Use tools.", "cache": {...}}]` and the builder keys `timeout_seconds` and `stream` is pruned with the host's schema pruning and then parsed by the provider
- **THEN** it parses without an error, the system prompts are `Be brief.` and `Use tools.`, and neither `timeout_seconds` nor `stream` reaches the provider

### Requirement: Model reference
The provider SHALL require `model` (string) in `[providers.config]`: a path to a model directory or a `.gguf` file, or a Hugging Face repository `owner/repo`. A value that is an existing path SHALL be loaded from that path without Hugging Face access. An empty or missing value, and a value that is neither an existing path nor of the form `owner/repo`, SHALL be rejected with an error naming `model`.

#### Scenario: Local model path is used as given
- **WHEN** `model` is the path of an existing directory and no `hf_*` key is set
- **THEN** the engine is loaded from that directory and no Hugging Face cache or network is used

#### Scenario: Missing model is rejected
- **WHEN** a `vllm_cpp` provider is opened without a `model` key
- **THEN** opening fails with an error naming `model`

#### Scenario: Model that is neither a path nor a repository is rejected
- **WHEN** `model = "missing-model.gguf"` and no such file exists
- **THEN** opening fails with an error naming `model`, and no network request is made

### Requirement: Hugging Face options
For a repository `model`, the provider SHALL accept `hf_file` (string, optional: the GGUF file to take; unset selects the safetensors snapshot), `revision` (string, default `main`: a branch, tag or commit) and `hf_cache_dir` (path, optional: the hub cache; unset uses the default hub cache). The draft spelling `hf_revision` SHALL also be accepted, but not together with `revision`. Any of these keys together with a `model` that is an existing path SHALL be rejected with an error naming the key.

#### Scenario: Recipe and draft revisions survive host pruning
- **WHEN** a recipe sets `revision` or an existing draft configuration sets `hf_revision`
- **THEN** the host preserves either setting, the same revision selects the same engine, different revisions select different engines, and setting both keys fails

#### Scenario: Hub options with a local path are rejected
- **WHEN** `model` is the path of an existing directory and `hf_revision = "main"` is set
- **THEN** opening fails with an error naming `hf_revision`

### Requirement: Offline resolution
The provider SHALL accept `offline` (boolean, default `false`). With `offline = true` a repository `model` SHALL be resolved from the Hugging Face cache only, without any network request. When the cache does not hold it, opening SHALL fail with an error naming `offline`.

#### Scenario: Offline cache miss names the offline key
- **WHEN** `model = "owner/not-cached"`, `offline = true` and `hf_cache_dir` is an empty directory
- **THEN** opening fails with an error naming `offline`, and no network request is made

### Requirement: Device selection
The provider SHALL accept `device` (string, default `"auto"`) with the values `"auto"`, `"cpu"` and `"cuda"`. `"auto"` SHALL let the native engine choose among the backends the plugin was built with. `"cpu"` SHALL require the CPU. `"cuda"` SHALL require CUDA without fallback. Any other value SHALL be rejected with an error naming `device`.

#### Scenario: Device defaults to auto
- **WHEN** a configuration has no `device` key
- **THEN** the engine is loaded with the native automatic device selection

#### Scenario: Unknown device is rejected
- **WHEN** `device = "vulkan"` is configured
- **THEN** opening fails with an error naming `device`

### Requirement: CUDA needs a CUDA build
A plugin built without the `cuda` feature SHALL reject `device = "cuda"` when the provider is opened, before the model is resolved or downloaded, with an error naming `device` and the `cuda` feature.

#### Scenario: CUDA device without the CUDA build is rejected
- **WHEN** a plugin built without the `cuda` feature is opened with `device = "cuda"` and a `model` that is not in any cache
- **THEN** opening fails with an error naming `device` and the `cuda` feature, and the model is not resolved or downloaded

### Requirement: Context size is required
The provider SHALL require `max_model_len` (integer, 1 to 2,147,483,647, tokens): the context limit the engine is loaded with. A missing value SHALL be rejected with an error naming `max_model_len`, before the model is resolved.

#### Scenario: Missing context size is rejected
- **WHEN** a `vllm_cpp` provider is opened with `model` and without `max_model_len`
- **THEN** opening fails with an error naming `max_model_len`, and no model is resolved or loaded

### Requirement: Concurrency load option
The provider SHALL accept `max_num_seqs` (integer, 1 to 64, default 1): how many generations may run on the engine at the same time. The engine SHALL be loaded with that value.

#### Scenario: Concurrency defaults to one
- **WHEN** a configuration sets only `model` and `max_model_len`
- **THEN** the engine is loaded with 1 concurrent sequence

### Requirement: The KV block pool is derived from the context size
When neither pool key is set, the provider SHALL load the engine with `num_blocks = max_num_seqs x ceil(max_model_len / block size) + 1`, where the block size is the native default (32 tokens). A derived value above 2,147,483,647 SHALL be rejected with an error naming `max_model_len`.

#### Scenario: Pool is derived from context size and concurrency
- **WHEN** a configuration sets `max_model_len = 8192` and no pool key, and a second one sets `max_model_len = 2048` and `max_num_seqs = 2`
- **THEN** the first engine is loaded with 257 blocks and the second with 129 blocks

### Requirement: Pool keys override the derived pool
The provider SHALL accept `num_blocks` (integer, at least 2, optional): the size of the native KV block pool in blocks; and `kv_cache_memory_bytes` (integer, at least 1, bytes, optional): a memory budget from which the native engine sizes the pool. A configured value SHALL be passed to the native engine unchanged. Setting both SHALL be rejected with an error naming both keys. `gpu_memory_utilization` SHALL NOT be a configuration key: the native engine does not size the pool from it.

#### Scenario: Explicit pool size is passed unchanged
- **WHEN** a configuration sets `max_model_len = 8192` and `num_blocks = 1024`, and a second one sets `max_model_len = 8192` and `kv_cache_memory_bytes = 1073741824`
- **THEN** the first engine is loaded with 1,024 blocks, and the second with a memory budget of 1,073,741,824 bytes and no block count of the provider's own

#### Scenario: Both pool keys are rejected
- **WHEN** a configuration sets both `num_blocks = 1024` and `kv_cache_memory_bytes = 1073741824`
- **THEN** opening fails with an error naming `num_blocks` and `kv_cache_memory_bytes`, and the model is not loaded

### Requirement: Caching and parser load options
The provider SHALL accept `prefix_caching` (boolean, optional), and `tool_parser` and `reasoning_parser` (non-empty strings, optional: native parser names; unset leaves detection to the native engine). A configured value SHALL be passed to the native engine when the model is loaded. A load option that is unset and has no rule in this specification SHALL keep its native default. The provider SHALL NOT check parser names itself: the native engine checks them at the first chat request.

#### Scenario: Load options reach the native engine
- **WHEN** `max_model_len = 2048`, `max_num_seqs = 2`, `prefix_caching = true` and `tool_parser = "hermes"` are configured
- **THEN** the engine is loaded with a context limit of 2,048 tokens, 2 concurrent sequences, prefix caching on and the `hermes` tool parser

#### Scenario: Unset load options keep the native defaults
- **WHEN** a configuration sets only `model` and `max_model_len = 2048`
- **THEN** the engine is loaded with the native defaults for every load option except the context limit of 2,048 tokens, 1 concurrent sequence and the derived pool of 65 blocks

### Requirement: Invalid load options are rejected
A load option outside its range SHALL be rejected when the provider is opened, with an error naming the key, before the model is loaded.

#### Scenario: Out-of-range load option is rejected
- **WHEN** a configuration sets `max_num_seqs = 0`, or `max_num_seqs = 65`, or `max_model_len = 0`, or `num_blocks = 1`, or `kv_cache_memory_bytes = 0`, or `tool_parser = ""`, or `max_model_len = 2147483647` with `max_num_seqs = 64` and no pool key
- **THEN** opening fails with an error naming the offending key, and the model is not loaded

### Requirement: Providers on the same model share one engine
Providers opened from one factory with the same engine identity SHALL share one loaded engine. Opening a provider with a different identity SHALL load a new engine, which replaces the shared one for later providers.

#### Scenario: Second provider reuses the loaded engine
- **WHEN** two providers are opened with identical configuration on a real model
- **THEN** the model is loaded once, and both providers answer a chat request
- **AND** this is verified by a live test that counts the loads of the factory

### Requirement: Engine identity
The engine identity SHALL consist of the model reference, `device`, and the load options `max_model_len`, `max_num_seqs`, `num_blocks`, `kv_cache_memory_bytes`, `prefix_caching`, `tool_parser` and `reasoning_parser`. The model reference SHALL be the canonical path of a local `model`, and for a repository the `model`, `hf_file`, effective `revision` and `hf_cache_dir` values as written. No other key SHALL be part of the identity.

#### Scenario: Sampling defaults do not reload the model
- **WHEN** two providers are opened with the same `model` and load options but different `offline`, `system`, `max_tokens`, `temperature`, `top_p` and `chat_template_kwargs`
- **THEN** both have the same engine identity

#### Scenario: Different load option reloads the model
- **WHEN** two providers are opened with the same `model` but `max_model_len = 2048` and `max_model_len = 4096`
- **THEN** they have different engine identities

#### Scenario: Local path spellings share one engine
- **WHEN** two providers are opened with `model` set to a file and to a symbolic link to that file
- **THEN** both have the same engine identity, and each load is asked for the path as it was written

### Requirement: A loaded engine is reused without resolving the model
When the factory already holds an engine with the identity of a new configuration, opening a provider SHALL NOT resolve the model again: it SHALL make no Hugging Face request and SHALL NOT load anything. A repository `model` SHALL be resolved only when an engine has to be loaded.

#### Scenario: Loaded engine is reused without resolving the model
- **WHEN** a provider is opened on `model = "owner/repo"` with `offline = false`, and then a second provider with the same model reference and load options
- **THEN** the model is resolved once and loaded once, and the second open neither resolves nor loads

### Requirement: A replaced engine stays usable
An engine that was replaced as the shared one SHALL stay usable by the providers and generations that hold it, and SHALL be freed when the last of them is gone. The provider SHALL log a warning when it replaces an engine that is still held.

#### Scenario: Replaced engine serves its providers
- **WHEN** a provider is opened on model A, then a provider on model B, and the first provider receives a chat request
- **THEN** the first provider answers from model A, and a warning that model A is still in use was logged when model B was loaded

### Requirement: Reported capabilities and context window
The provider SHALL report: streaming supported; a per-request `max_tokens` override honoured; no `reasoning_effort` control; no tool changes inside a conversation; no prompt-cache declaration. It SHALL report a context window equal to the configured `max_model_len`.

#### Scenario: Configured context size is reported
- **WHEN** a provider is opened with `max_model_len = 8192`
- **THEN** its capabilities report a context window of 8,192 tokens, streaming, and the `max_tokens` option

### Requirement: Loading is logged without prompt content
When an engine is loaded the provider SHALL log, at info level, the resolved model path, the requested device, the backends the plugin was built with, the native ABI version, `max_model_len`, `max_num_seqs`, and the pool size together with whether it was derived. It SHALL NOT log message content, tool arguments or a Hugging Face token at any level.

#### Scenario: Load summary names model, device and limits
- **WHEN** an engine is loaded with `device = "cpu"`, `max_model_len = 2048`, `max_num_seqs = 2` and no pool key
- **THEN** the load log line contains the model path, `cpu`, `2048`, `2`, the derived pool size `129` and the native ABI version

### Requirement: An active native output cap is announced at load
The native engine caps the new tokens of every reply at 4,096, or at the value of the environment variable `VT_SERVER_MAX_NEW_TOKENS` when it holds a positive number; zero, a negative number or a value that is not a number removes the cap. When an engine is loaded while that cap is in force, the provider SHALL log a warning that names the cap and the variable. It SHALL NOT log that warning when the cap is removed. The provider SHALL NOT change the environment.

#### Scenario: Active native output cap is warned about at load
- **WHEN** an engine is loaded with `VT_SERVER_MAX_NEW_TOKENS` unset, then with the value `128`, then with the value `0`
- **THEN** the first load logs a warning naming `4096` and `VT_SERVER_MAX_NEW_TOKENS`, the second a warning naming `128`, and the third logs no such warning

### Requirement: Release stops the generations that are running
When the host releases the factory, the provider SHALL tell every generation that is running at that moment to stop at its next native event, and SHALL wait for them to end and for their hold on the engine to be given up, for at most 10 seconds, before the release returns. If generations are still running after that time it SHALL log a warning and return. A generation stopped this way whose reply is still being read SHALL end its reply with an error and without a done event.

#### Scenario: Factory release stops running generations
- **WHEN** the factory is released while a generation is running and its reply stream is still open
- **THEN** the generation is told to stop at its next native event, the release returns after it has ended, and the reply stream ends with an error that names the release and delivers no done event

#### Scenario: Factory release does not wait forever
- **WHEN** the factory is released while a generation produces no native event and does not end
- **THEN** the release returns when the wait limit has passed, and a warning is logged

#### Scenario: Release waits for the engine to be freed
- **WHEN** the factory is released while a running generation is the last holder of its engine
- **THEN** the release returns only after that engine was freed

### Requirement: Providers outlive a released factory
A provider SHALL stay usable after the factory it was opened from was released. A generation that such a provider starts after the release SHALL NOT be stopped by that release.

#### Scenario: Provider chats after its factory was released
- **WHEN** a provider is opened, its factory is released, and the provider then receives a chat request
- **THEN** the reply completes with its done event and is not stopped

### Requirement: A small public model answers
The provider SHALL load the public checkpoint `Qwen/Qwen3-0.6B` (safetensors) with an unpatched native library and answer a chat request on the CPU. This is verified by a live test that is ignored unless `QMT_RUN_LIVE_VLLM_CPP=1` is set.

#### Scenario: Small model answers on CPU
- **WHEN** a provider is opened with `model = "Qwen/Qwen3-0.6B"`, `device = "cpu"`, `max_model_len = 2048` and `chat_template_kwargs = { enable_thinking = false }`, and is asked for the sum of 17 and 25 with `max_tokens = 64`
- **THEN** the reply text contains `42`, the finish reason is `stop`, and usage reports more than 0 input tokens and more than 0 output tokens
