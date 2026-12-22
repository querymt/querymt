# llama-cpp-model-loading Specification

## Purpose

Defines how the llama-cpp provider loads a model's weights: how files are read (load and lazy modes), which buffer type a tensor is placed in, which extra GGUF shards are loaded with the model, the GPU cache for CPU-resident MoE experts, and how these options affect reuse of a loaded model.

## Requirements

### Requirement: Load mode option
The llama-cpp provider SHALL accept `load_mode` (string, in `[providers.config]` or `[agent.parameters]`): `auto`, `none`, `mmap`, `mlock`, `mmap+mlock` or `dio`, with llama.cpp's `--load-mode` meaning. Unset SHALL keep llama.cpp's default (`auto`). Any other value SHALL be rejected when the provider configuration is parsed, with an error naming `load_mode` and listing the accepted values.

#### Scenario: Load mode unset keeps the llama.cpp default
- **WHEN** a llama_cpp provider config has no `load_mode` key
- **THEN** the model is loaded with llama.cpp's `auto` load mode

#### Scenario: Load mode mmap is applied
- **WHEN** `load_mode = "mmap"` is configured
- **THEN** the model is loaded memory-mapped

#### Scenario: Load mode with mlock spelling is accepted
- **WHEN** `load_mode = "mmap+mlock"` is configured
- **THEN** the config parses and the model is loaded memory-mapped and locked in RAM

#### Scenario: Unknown load mode rejected
- **WHEN** `load_mode = "fast"` is configured
- **THEN** parsing the provider config fails with an error that names `load_mode` and lists `auto`, `none`, `mmap`, `mlock`, `mmap+mlock` and `dio`

### Requirement: Lazy mode option
The provider SHALL accept `lazy_mode` (string): `on`, `auto` or `off`, with llama.cpp's `--lazy-mode` meaning: tensors the model architecture marks (such as per-layer token embeddings) are read from disk on demand instead of kept resident. Unset SHALL keep llama.cpp's default (`auto`). Any other value SHALL be rejected at parse.

#### Scenario: Lazy mode unset keeps the llama.cpp default
- **WHEN** a llama_cpp provider config has no `lazy_mode` key
- **THEN** the model is loaded with llama.cpp's `auto` lazy mode

#### Scenario: Lazy mode on is applied
- **WHEN** `load_mode = "mmap"` and `lazy_mode = "on"` are configured
- **THEN** the model is loaded with lazy mode `on`

#### Scenario: Unknown lazy mode rejected
- **WHEN** `lazy_mode = "yes"` is configured
- **THEN** parsing the provider config fails with an error that names `lazy_mode` and lists `on`, `auto` and `off`

### Requirement: Lazy mode needs a memory-mapped load
`lazy_mode = "on"` SHALL be rejected, before any model is downloaded or loaded, when `load_mode` is `none`, `mlock` or `dio`. The error SHALL name `lazy_mode` and `load_mode` and state that on-demand reading requires a memory-mapped load mode.

#### Scenario: Lazy mode on without mmap rejected
- **WHEN** `load_mode = "none"` and `lazy_mode = "on"` are configured
- **THEN** provider configuration fails with an error naming `lazy_mode` and `load_mode`, and no model is downloaded or loaded

#### Scenario: Lazy mode on with default load mode accepted
- **WHEN** `lazy_mode = "on"` is configured and `load_mode` is unset
- **THEN** the configuration is accepted

### Requirement: Tensor buffer-type override option
The provider SHALL accept `override_tensor` (array of strings, default empty). Each entry SHALL have the form `<pattern>=<buffer type>`, as in llama.cpp's `-ot`. `<pattern>` is a regular expression searched in tensor names, and `<buffer type>` names a buffer type llama.cpp offers, for example `CPU`. An entry without `=`, or with an empty pattern or buffer type, SHALL be rejected at parse with an error naming `override_tensor[<i>]`.

#### Scenario: Override places matching tensors in the CPU buffer
- **WHEN** `override_tensor = ["per_layer_token_embd=CPU"]` is configured
- **THEN** every tensor whose name contains a match for `per_layer_token_embd` is placed in the CPU buffer type, and other tensors are placed as without the option

#### Scenario: Override entry without separator rejected
- **WHEN** `override_tensor = ["per_layer_token_embd"]` is configured
- **THEN** parsing the provider config fails with an error naming `override_tensor[0]` that asks for `<pattern>=<buffer type>`

#### Scenario: Override omitted changes no placement
- **WHEN** a llama_cpp provider config has no `override_tensor` key
- **THEN** no tensor buffer type is overridden by configuration

### Requirement: Override order and buffer type validation
Overrides SHALL be applied in configured order: a tensor matching several patterns SHALL use the first matching entry. A buffer type that no device offers, or a pattern that is not a valid regular expression, SHALL fail configuration before the model loads, with an error naming `override_tensor[<i>]` and the cause (listing available buffer types).

#### Scenario: Invalid override pattern rejected before loading
- **WHEN** `override_tensor = ["blk.(0=CPU"]` is configured
- **THEN** provider configuration fails with an error naming `override_tensor[0]` that states the pattern is not a valid regular expression, and no model is loaded

#### Scenario: First matching override wins
- **WHEN** `override_tensor = ["ffn_.*_exps=CPU", "blk\\.0\\..*=CUDA0"]` is configured on a host with device `CUDA0`
- **THEN** the expert tensors of block 0 are placed in the CPU buffer type

#### Scenario: Unknown buffer type rejected with available names
- **WHEN** `override_tensor = ["token_embd=GPU7"]` is configured and no device offers a buffer type named `GPU7`
- **THEN** provider configuration fails with an error naming `override_tensor[0]` and `GPU7` that lists the available buffer type names, and no model is loaded

### Requirement: Extra shard option
The provider SHALL accept `shards` (array of strings, default empty), also spelled `ple`, as in llama.cpp's `--shard` / `--ple`. Each entry SHALL be a local path or a Hugging Face file ref `hf:<owner>/<repo>:<path>` or `<owner>/<repo>:<path>`. `<path>` names a file of any extension and SHALL NOT be resolved as a quantization tag. Setting both `shards` and `ple` SHALL be rejected at parse.

#### Scenario: Engram shard from Hugging Face is accepted
- **WHEN** `shards = ["hf:unsloth/Qwen4-35B-A3B-GGUF:engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file"]` is configured
- **THEN** the file `engram/Qwen4-35B-A3B-engram-Q8_0.gguf_file` is fetched from `unsloth/Qwen4-35B-A3B-GGUF` and no quantization tag request is sent to Hugging Face

#### Scenario: Ple alias is accepted
- **WHEN** `ple = ["/models/engram-Q8_0.gguf_file"]` is configured
- **THEN** the configuration is read as `shards = ["/models/engram-Q8_0.gguf_file"]`

#### Scenario: Shards and ple together rejected
- **WHEN** both `shards` and `ple` are configured
- **THEN** parsing the provider config fails with an error naming `shards` and `ple`

### Requirement: Shard validation before loading
Every `shards` entry SHALL be validated before the model is loaded and before the model file is downloaded. A local path that does not exist SHALL fail provider configuration with an error naming `shards[<i>]` and the path. A Hugging Face ref without a `:<path>` SHALL fail with an error naming `shards[<i>]`. A shard that cannot be fetched SHALL fail with an error naming `shards[<i>]`.

#### Scenario: Missing local shard rejected before download
- **WHEN** `model` is a Hugging Face ref that is not cached and `shards = ["/missing/engram.gguf_file"]` is configured
- **THEN** provider configuration fails with an error naming `shards[0]` and `/missing/engram.gguf_file`, and the model is not downloaded

#### Scenario: Shard repo without path rejected
- **WHEN** `shards = ["unsloth/Qwen4-35B-A3B-GGUF"]` is configured
- **THEN** provider configuration fails with an error naming `shards[0]` that asks for `:<path>`

### Requirement: Model is loaded from the model file and its shards
With a non-empty `shards`, the provider SHALL load the model from the first part of `model` followed by exactly the configured shards, in order. Other split parts of `model` SHALL NOT be loaded unless listed. When llama.cpp rejects that set of files, configuration SHALL fail with an error naming `model` and `shards`. An empty `shards` SHALL load the model as without the option.

#### Scenario: Engram shard replaces the last split part
- **WHEN** `model` names `UD-Q4_K_XL/Qwen4-35B-A3B-UD-Q4_K_XL-00001-of-00002.gguf` and `shards` names a Q8_0 engram file
- **THEN** the model is loaded from the first part followed by the engram file, and `…-00002-of-00002.gguf` is not loaded

#### Scenario: Mismatched shards fail the load
- **WHEN** the configured shards do not complete the model's split set, so llama.cpp rejects the files
- **THEN** provider configuration fails with an error naming `model` and `shards`, and the process keeps running

#### Scenario: Empty shards load as before
- **WHEN** `shards = []` is configured for a split model
- **THEN** all split parts of the model are fetched and loaded, as without the option

### Requirement: MoE expert cache options
The provider SHALL accept `moe_cache_mib` (unsigned integer, MiB, default unset = `0` = disabled), as in llama.cpp's `--moe-cache-mib`. It is a GPU cache for MoE expert weights kept in host memory, split among devices like the layers. It SHALL also accept `moe_cache_cpu_share` (float in 0.0–1.0, default llama.cpp's). A negative or non-integer `moe_cache_mib`, or a share outside 0.0–1.0, SHALL be rejected.

#### Scenario: MoE cache unset is disabled
- **WHEN** a llama_cpp provider config has no `moe_cache_mib` key
- **THEN** generation contexts are created with no MoE expert cache

#### Scenario: MoE cache size is applied in bytes
- **WHEN** `moe_cache_mib = 4096` is configured
- **THEN** every generation context on the target model is created with a 4,294,967,296-byte MoE expert cache

#### Scenario: MoE cache CPU share out of range rejected
- **WHEN** `moe_cache_cpu_share = 1.5` is configured
- **THEN** provider configuration fails with an error naming `moe_cache_cpu_share` and the range 0.0–1.0

### Requirement: MoE cache applies to the target model only
The MoE cache options SHALL apply to every context the provider creates for generation on the target model. They SHALL NOT apply to speculative draft contexts (bundled MTP or sidecar) or to the multimodal projector.

#### Scenario: MTP draft context has no MoE cache
- **WHEN** `moe_cache_mib = 2048` and `speculative = { type = "mtp" }` are configured
- **THEN** the target generation context has a 2,048 MiB MoE expert cache and the MTP draft context has none

### Requirement: Load options are part of a loaded model's identity
`load_mode`, `lazy_mode`, the ordered `override_tensor` entries and the ordered resolved `shards` paths SHALL be part of a loaded model's identity. A provider configured with a different value for any of them SHALL load the model again. When the model was fitted to device memory, the MoE cache options SHALL also be part of that identity.

#### Scenario: Different override list reloads the model
- **WHEN** two providers use the same `model` and one sets `override_tensor = ["per_layer_token_embd=CPU"]` while the other sets none
- **THEN** each provider uses its own loaded copy of the model

#### Scenario: Same load options reuse the loaded model
- **WHEN** two providers use the same `model`, `load_mode`, `lazy_mode`, `override_tensor` and `shards`
- **THEN** the second provider reuses the model the first one loaded

#### Scenario: Different shard reloads the model
- **WHEN** two providers use the same `model` with different engram files in `shards`
- **THEN** each provider uses its own loaded copy of the model

### Requirement: A replaced model leaves memory before the next one is fitted
When a provider is built for a different loaded model than the one kept, the provider SHALL give the kept model up before it fits and loads the new one, so that the fit sees its memory as free. While a request still holds a replaced model, this one or an earlier one, the load SHALL wait for a bounded time and then proceed beside it. A model that was fitted beside replaced ones SHALL be loaded and fitted again when it is next asked for, once the replaced models are gone and nothing uses the fitted one. A replaced model that a provider still uses SHALL be shared when it is asked for again, and is then the one kept. A request for a model file that does not exist SHALL leave the kept model as it is; a load that fails later leaves no model kept.

#### Scenario: Swap gets the context of a fresh load
- **GIVEN** a fitted model B that gets context size N when it is loaded alone
- **WHEN** model A is loaded, its providers are dropped, and B is then selected
- **THEN** B is fitted with context size N

#### Scenario: Fitted again once the memory is free
- **GIVEN** B was fitted while a provider still held A
- **WHEN** A's providers and B's are gone and B is selected again
- **THEN** B is loaded again and gets context size N

#### Scenario: A model in use is not loaded twice
- **GIVEN** B was fitted beside A, A is gone, and a provider of B is in use
- **WHEN** another provider is built for B
- **THEN** it shares the loaded B

#### Scenario: Second swap beside a held model
- **GIVEN** a provider holds A, B replaced A, and a fitted model C replaced B
- **WHEN** A's and C's providers are gone and C is selected again
- **THEN** C is loaded again and gets the context size of a fresh load

#### Scenario: Replaced model still in use is asked for again
- **GIVEN** B replaced A while a provider of A is in use
- **WHEN** another provider is built for A
- **THEN** it shares the loaded A

#### Scenario: Missing model file
- **WHEN** a provider is asked for a model path that does not exist
- **THEN** building it fails and the kept model stays loaded

### Requirement: llama.cpp speculative type spelling
`speculative.type` SHALL accept llama.cpp's `--spec-type` spellings with the same meaning as the provider's own names: `draft-mtp` for `mtp`, `draft-dflash` for `dflash` and `draft-dflash2` for `dflash2`. The draft depth (llama.cpp `--spec-draft-n-max`) SHALL remain `speculative.n_max`.

#### Scenario: draft-mtp spelling selects MTP
- **WHEN** `speculative = { type = "draft-mtp", n_max = 2 }` is configured
- **THEN** the configuration is read as `speculative = { type = "mtp", n_max = 2 }`

#### Scenario: draft-dflash2 spelling selects DFlash2
- **WHEN** `speculative = { type = "draft-dflash2", model = "/models/draft.gguf", n_max = 8 }` is configured
- **THEN** the configuration is read as `speculative = { type = "dflash2", model = "/models/draft.gguf", n_max = 8 }`
