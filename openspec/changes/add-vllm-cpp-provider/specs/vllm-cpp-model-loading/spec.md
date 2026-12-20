# Spec Delta

## Purpose

Defines how the `vllm_cpp` provider is registered, configured and loaded: model references and Hugging Face resolution, device selection, load options, engine sharing between providers, the capabilities and context window it reports, and how it is released at shutdown.

## ADDED Requirements

### Requirement: The vllm_cpp provider is a native plugin
QueryMT SHALL offer a provider named `vllm_cpp` as a native plugin for the host's native plugin ABI. It SHALL describe itself with that name, with support for user-managed custom models, and with a JSON schema of its configuration. Listing models SHALL return the configured `model` value.

#### Scenario: Plugin describes itself
- **WHEN** a host loads the built `vllm_cpp` plugin library and asks it to describe itself
- **THEN** the name is `vllm_cpp`, custom models are supported, and the configuration schema lists `model` and allows no additional properties

#### Scenario: Configured model is listed
- **WHEN** models are listed for a configuration with `model = "Qwen/Qwen3-0.6B"`
- **THEN** the list is exactly `["Qwen/Qwen3-0.6B"]`

### Requirement: Unknown configuration keys are rejected
A key in `[providers.config]` of a `vllm_cpp` provider that the configuration schema does not name SHALL be rejected when the provider is opened, with an error naming the key. A value of the wrong type for a known key SHALL be rejected the same way.

#### Scenario: Unknown configuration key is rejected
- **WHEN** a `vllm_cpp` provider is opened with `[providers.config]` containing `gpu = true`
- **THEN** opening fails with an error naming `gpu`, and no model is resolved or loaded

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
For a repository `model`, the provider SHALL accept `hf_file` (string, optional: the GGUF file to take; unset selects the safetensors snapshot), `hf_revision` (string, default `main`: a branch, tag or commit) and `hf_cache_dir` (path, optional: the hub cache; unset uses the default hub cache). Any of these keys together with a `model` that is an existing path SHALL be rejected with an error naming the key.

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

### Requirement: Context and concurrency load options
The provider SHALL accept `max_model_len` (integer, 1 to 2,147,483,647, tokens, optional): the context limit; unset SHALL leave it to the native engine (the model's own maximum). It SHALL accept `max_num_seqs` (integer, 1 to 64, default 1): how many generations may run on the engine at the same time. Every other load option that is unset SHALL keep its native default.

#### Scenario: Unset load options keep the native defaults
- **WHEN** a configuration sets only `model`
- **THEN** the engine is loaded with the native defaults for every load option except `max_num_seqs`, which is 1

### Requirement: Memory, caching and parser load options
The provider SHALL accept `kv_cache_memory_bytes` (integer, at least 1, bytes, optional), `gpu_memory_utilization` (number, greater than 0 and at most 1, optional), `prefix_caching` (boolean, optional), and `tool_parser` and `reasoning_parser` (non-empty strings, optional: native parser names; unset leaves detection to the native engine). A configured value SHALL be passed to the native engine when the model is loaded.

#### Scenario: Load options reach the native engine
- **WHEN** `max_model_len = 2048`, `max_num_seqs = 2`, `prefix_caching = true` and `tool_parser = "hermes"` are configured
- **THEN** the engine is loaded with a context limit of 2,048 tokens, 2 concurrent sequences, prefix caching on and the `hermes` tool parser

### Requirement: Invalid load options are rejected
A load option outside its range SHALL be rejected when the provider is opened, with an error naming the key, before the model is loaded.

#### Scenario: Out-of-range load option is rejected
- **WHEN** a configuration sets `max_num_seqs = 0`, or `max_num_seqs = 65`, or `max_model_len = 0`, or `gpu_memory_utilization = 1.5`, or `tool_parser = ""`
- **THEN** opening fails with an error naming the offending key, and the model is not loaded

### Requirement: Providers on the same model share one engine
Providers opened from one factory with the same resolved model, `device` and load options SHALL share one loaded engine. `system`, `max_tokens`, `temperature` and `top_p` SHALL NOT be part of that identity. Opening a provider with a different identity SHALL load a new engine, which replaces the shared one for later providers.

#### Scenario: Sampling defaults do not reload the model
- **WHEN** two providers are opened with the same `model` and load options but different `temperature` and `max_tokens`
- **THEN** both have the same engine identity

#### Scenario: Different load option reloads the model
- **WHEN** two providers are opened with the same `model` but `max_model_len = 2048` and `max_model_len = 4096`
- **THEN** they have different engine identities

#### Scenario: Second provider reuses the loaded engine
- **WHEN** two providers are opened with identical configuration on a real model
- **THEN** the model is loaded once, and both providers answer a chat request
- **AND** this is verified by a live test that counts the loads of the factory

### Requirement: A replaced engine stays usable
An engine that was replaced as the shared one SHALL stay usable by the providers and generations that hold it, and SHALL be freed when the last of them is gone. The provider SHALL log a warning when it replaces an engine that is still held.

#### Scenario: Replaced engine serves its providers
- **WHEN** a provider is opened on model A, then a provider on model B, and the first provider receives a chat request
- **THEN** the first provider answers from model A, and a warning that model A is still in use was logged when model B was loaded

### Requirement: Reported capabilities and context window
The provider SHALL report: streaming supported; a per-request `max_tokens` override honoured; no `reasoning_effort` control; no tool changes inside a conversation; no prompt-cache declaration. It SHALL report a context window equal to `max_model_len` when that key is configured, and no context window otherwise.

#### Scenario: Configured context size is reported
- **WHEN** a provider is opened with `max_model_len = 8192`
- **THEN** its capabilities report a context window of 8,192 tokens, streaming, and the `max_tokens` option

#### Scenario: Unset context size reports no window
- **WHEN** a provider is opened without `max_model_len`
- **THEN** its capabilities report no context window
- **AND** a warning naming `max_model_len` is logged once

### Requirement: Loading is logged without prompt content
When an engine is loaded the provider SHALL log, at info level, the resolved model path, the requested device, the backends the plugin was built with, the native ABI version, `max_model_len` and `max_num_seqs`. It SHALL NOT log message content, tool arguments or a Hugging Face token at any level.

#### Scenario: Load summary names model, device and limits
- **WHEN** an engine is loaded with `device = "cpu"`, `max_model_len = 2048` and `max_num_seqs = 2`
- **THEN** the load log line contains the model path, `cpu`, `2048`, `2` and the native ABI version

### Requirement: Release stops running generations
When the host releases the factory, the provider SHALL tell every running generation to stop at its next output event and SHALL wait for them to end, for at most 10 seconds, before the release returns. If generations are still running after that time it SHALL log a warning and return. The wait SHALL NOT run on a worker of the plugin's async runtime.

#### Scenario: Factory release stops running generations
- **WHEN** the factory is released while a generation is running
- **THEN** the generation is told to stop at its next output event, and the release returns after it has ended

#### Scenario: Factory release does not wait forever
- **WHEN** the factory is released while a generation produces no output event and does not end
- **THEN** the release returns when the wait limit has passed, and a warning is logged

### Requirement: A small public model answers
The provider SHALL load the public checkpoint `Qwen/Qwen3-0.6B` (safetensors) with an unpatched native library and answer a chat request on the CPU. This is verified by a live test that is ignored unless `QMT_RUN_LIVE_VLLM_CPP=1` is set.

#### Scenario: Small model answers on CPU
- **WHEN** a provider is opened with `model = "Qwen/Qwen3-0.6B"`, `device = "cpu"` and `max_model_len = 2048`, and is asked for the sum of 17 and 25 with `max_tokens = 64`
- **THEN** the reply text contains `42`, the finish reason is `stop`, and usage reports more than 0 input tokens and more than 0 output tokens
