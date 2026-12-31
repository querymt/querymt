## MODIFIED Requirements

### Requirement: Recipe provider type
A recipe SHALL have a `[provider]` table with `provider.factory` (string, required): the provider type the recipe is for, written `<base>` or `<base>+<build>`. `<base>` is 1–32 characters from `a-z`, `0-9`, `_`. `<build>` is 1–32 characters from `a-z`, `0-9`, `.`, `_`, `-`. The base SHALL be `llama_cpp` or `vllm_cpp`. A missing key, a malformed type or another base SHALL make the recipe invalid, with an error naming `provider.factory` and the accepted bases. Existing llama.cpp recipes, including named-provider diagnostics, SHALL retain their behavior and error text.

#### Scenario: Unsupported provider refused
- **WHEN** a recipe has `provider.factory = "vllm"`
- **THEN** the recipe is invalid with an error naming `provider.factory` and `llama_cpp`

#### Scenario: Recipe for a patched build accepted
- **WHEN** a recipe has `provider.factory = "llama_cpp+club3090"`
- **THEN** the recipe is valid, for the base `llama_cpp` and the build `club3090`

#### Scenario: Recipe without a provider type refused
- **WHEN** a document has no `[provider]` table
- **THEN** the recipe is invalid with an error naming `provider.factory`

#### Scenario: Malformed provider type refused
- **WHEN** a recipe has `provider.factory = "llama_cpp+"`
- **THEN** the recipe is invalid with an error naming `provider.factory` and the form `<base>+<build>`

### Requirement: Recipe model file
A recipe SHALL have a `[model]` table with `model.ref` (string, required), the model file or, for `vllm_cpp`, a safetensors snapshot. A recipe without it SHALL be invalid, with an error naming `model.ref`.

#### Scenario: Missing model file refused
- **WHEN** a recipe's `[model]` table has no `ref`
- **THEN** the recipe is invalid with an error naming `model.ref`

### Requirement: Recipe companion files
For `llama_cpp`, `[model]` SHALL also accept all the following fields. For `vllm_cpp`, only `model.revision` and `model.size_bytes` from this list SHALL be accepted:
- `model.mmproj` (string, optional): the vision projector.
- `model.shards` (array of strings, default empty): extra shards, in load order.
- `model.draft` (string, optional): the speculative draft model.
- `model.revision` (string, optional): the repository revision all files are fetched at.
- `model.size_bytes` (integer above 0, optional): the total size of all files.

#### Scenario: Recipe with projector and shard
- **WHEN** a recipe sets `model.ref`, `model.mmproj` and one entry in `model.shards`
- **THEN** the recipe names three files to download and load

#### Scenario: Size of zero refused
- **WHEN** a recipe has `model.size_bytes = 0`
- **THEN** the recipe is invalid with an error naming `model.size_bytes`

### Requirement: Recipe files are Hugging Face file references
For `llama_cpp`, `model.ref`, `model.mmproj`, `model.draft` and every `model.shards` entry SHALL have the form `hf:<owner>/<repo>:<path>`, where `<path>` names one file in the repository. `model.ref`, `model.mmproj` and `model.draft` SHALL end in `.gguf`. A local path, a URL, a quantization tag or a reference without a path SHALL make the recipe invalid, with an error naming the key.

For `vllm_cpp`, `model.ref` SHALL be `hf:<owner>/<repo>` (safetensors snapshot) or `hf:<owner>/<repo>:<path>.gguf` (one standalone file). Other forms, including split GGUF parts and individual safetensors files, SHALL fail naming `model.ref`.

#### Scenario: vLLM model references are factory specific
- **WHEN** a format 1 recipe names a snapshot or standalone GGUF under `vllm_cpp` or a named build
- **THEN** both forms are accepted, split GGUF and companion options are refused, and a bare repository still fails under `llama_cpp`

#### Scenario: Local path refused
- **WHEN** a recipe has `model.ref = "/models/qwen.gguf"`
- **THEN** the recipe is invalid with an error naming `model.ref` that asks for `hf:<owner>/<repo>:<path>`

#### Scenario: Quantization tag refused
- **WHEN** a recipe has `model.ref = "hf:unsloth/Qwen4-35B-A3B-GGUF:Q4_K_M"`
- **THEN** the recipe is invalid with an error naming `model.ref` that asks for a file name ending in `.gguf`

#### Scenario: Shard with another extension accepted
- **WHEN** a recipe has `model.shards = ["hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file"]`
- **THEN** the shard reference is valid

### Requirement: Sampling and reasoning options a recipe may set
A recipe SHALL set provider options in `[config]` (table, default empty). For `llama_cpp` it SHALL accept the sampling keys `temperature`, `top_p`, `min_p`, `top_k`, `repeat_penalty`, `presence_penalty`, `frequency_penalty`, `penalty_last_n` and `max_tokens`, and the reasoning keys `enable_thinking`, `preserve_reasoning` and `thinking_budget`, with the provider's types and meanings.

For `vllm_cpp`, the base and variant config tables SHALL accept `temperature`, `top_p`, `top_k`, `min_p`, `repeat_penalty`, `presence_penalty`, `frequency_penalty`, `max_tokens` and `enable_thinking` with the provider's types and meanings. Unset keys leave provider defaults intact.

#### Scenario: vLLM options stay separate
- **WHEN** a vLLM recipe supplies sampling, thinking, context, `num_blocks` and parser options and a variant overrides temperature
- **THEN** the variant overrides only temperature, the base rejects `n_ctx`, and neither base nor build recipes can override threads, device, seed, file selection or cache location
- **AND** a llama.cpp recipe with the same id in a separate catalog still uses its own option rules

#### Scenario: Sampling options accepted
- **WHEN** `[config]` sets `temperature = 1.0`, `top_p = 0.95`, `top_k = 20` and `presence_penalty = 1.5`
- **THEN** the recipe is valid and carries those four options

#### Scenario: Reasoning options accepted
- **WHEN** `[config]` sets `enable_thinking = false` and `thinking_budget = 32768`
- **THEN** the recipe is valid and carries those two options

#### Scenario: Empty config accepted
- **WHEN** a recipe has no `[config]` table
- **THEN** the recipe is valid and sets no options

### Requirement: Context and cache options a recipe may set
For `llama_cpp`, `[config]` SHALL also accept the context and cache keys `n_ctx`, `n_batch`, `n_ubatch`, `flash_attention`, `kv_cache_type_k`, `kv_cache_type_v` and `swa_full`, with the provider's types and meanings. For `vllm_cpp` the corresponding optional keys SHALL be `max_model_len` and `prefix_caching` with the provider's types and meanings.

#### Scenario: Context and cache options accepted
- **WHEN** `[config]` sets `n_ctx = 131072`, `flash_attention = "enabled"` and `kv_cache_type_k = "q8_0"`
- **THEN** the recipe is valid and carries those three options

### Requirement: Load and speculative options a recipe may set
For `vllm_cpp`, `[config]` and variants SHALL also accept `num_blocks` (optional integer, 2 to 2147483647 blocks; otherwise use provider sizing), `tool_parser` and `reasoning_parser` (optional non-empty strings). Reject invalid values by key and refuse device, `kv_cache_memory_bytes`, concurrency, cache path, offline, file and revision overrides even for builds. For `llama_cpp`, `[config]` SHALL also accept:
- load: `n_gpu_layers`, `fit`, `fit_min_ctx`, `fit_margin_mib`, `load_mode`, `lazy_mode`, `override_tensor`, `moe_cache_mib`, `moe_cache_cpu_share`, `mmproj_use_gpu`;
- `speculative` (table) with `type`, `n_max`, `n_min` and `p_min`.

`model.draft` SHALL require `speculative` in the effective options, and SHALL be loaded as the speculative draft model.

#### Scenario: Load options accepted
- **WHEN** `[config]` sets `load_mode = "mmap"`, `lazy_mode = "on"` and `override_tensor = ["per_layer_token_embd=CPU"]`
- **THEN** the recipe is valid and carries those options

#### Scenario: Draft model without speculative refused
- **WHEN** a recipe sets `model.draft` and `[config]` has no `speculative`
- **THEN** the recipe is invalid with an error naming `model.draft` and `config.speculative`

### Requirement: Whether a recipe's files are present
A recipe SHALL be `ready` when all its files are in the Hugging Face cache and, on a host-added provider, the pinned artifact has been fetched; it SHALL be `missing` otherwise. For `llama_cpp` its files are the model file, the projector, the shards and the draft model. For a split model file (`…-00001-of-0000N.gguf`) all parts count, unless the recipe has shards, in which case only the first part counts.

For `vllm_cpp`, a standalone GGUF SHALL require that file. A snapshot SHALL require `config.json`, `tokenizer.json` and either `model.safetensors` or `model.safetensors.index.json` with every shard named by its weight map, together at the requested revision (default `main`). A pull SHALL resolve one commit and include the available tokenizer, generation and template companions used by the provider. Listing and readiness SHALL use the local cache only.

#### Scenario: Completed pull makes the requested revision ready
- **WHEN** a snapshot pull for implicit `main` or a named branch resolves an index and downloads all required shards
- **THEN** the next offline readiness check finds the complete revision, including after a restart
- **AND** cancellation or failure before completion does not publish an incomplete revision or replace a working one

#### Scenario: Snapshot requires a single complete revision
- **WHEN** an indexed snapshot is missing a shard that exists only at another revision, or the index is invalid
- **THEN** the recipe remains missing, and becomes ready only with a valid complete set at the chosen revision

#### Scenario: All files cached
- **GIVEN** the model file and the projector of a recipe are in the cache
- **WHEN** the recipe's state is read
- **THEN** it is `ready`

#### Scenario: Projector not cached
- **GIVEN** the model file is cached and the projector is not
- **WHEN** the recipe's state is read
- **THEN** it is `missing`

#### Scenario: Later split part not cached
- **GIVEN** a recipe names `…-00001-of-00002.gguf`, has no shards, and only the first part is cached
- **WHEN** the recipe's state is read
- **THEN** it is `missing`

#### Scenario: Pinned artifact not fetched
- **GIVEN** a recipe on a host-added provider whose files are all cached and whose pinned artifact has not been fetched
- **WHEN** the recipe's state is read
- **THEN** it is `missing`
