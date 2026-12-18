# Spec Delta

## ADDED Requirements

### Requirement: Tensor validation option
The llama-cpp provider SHALL accept `check_tensors` (boolean, in `[providers.config]` or `[agent.parameters]`), with llama.cpp's `--check-tensors` meaning: the model's tensor data is validated while it loads, and a model with invalid tensor data fails to load. Unset SHALL keep llama.cpp's default (off). It SHALL apply to the target model and to an MTP sidecar model. A value that is not a boolean SHALL be rejected when the provider configuration is parsed, with an error naming `check_tensors`.

#### Scenario: Tensor validation unset keeps the llama.cpp default
- **WHEN** a llama_cpp provider config has no `check_tensors` key
- **THEN** the model is loaded with llama.cpp's default tensor validation setting, which is off

#### Scenario: Tensor validation is applied
- **WHEN** `check_tensors = true` is configured
- **THEN** the target model and an MTP sidecar model are loaded with tensor validation on

#### Scenario: Tensor validation value is not a boolean
- **WHEN** `check_tensors = "yes"` is configured
- **THEN** provider configuration fails with an error naming `check_tensors`

### Requirement: Weight repacking option
The llama-cpp provider SHALL accept `repack` (boolean, in `[providers.config]` or `[agent.parameters]`), with llama.cpp's `--repack` / `--no-repack` meaning: whether weights kept on the CPU may be repacked into the CPU backend's extra buffer types. Unset SHALL keep llama.cpp's default (on). It SHALL apply to the target model and to an MTP sidecar model. A value that is not a boolean SHALL be rejected when the provider configuration is parsed, with an error naming `repack`.

#### Scenario: Repacking unset keeps the llama.cpp default
- **WHEN** a llama_cpp provider config has no `repack` key
- **THEN** the model is loaded with llama.cpp's default repacking setting, which is on

#### Scenario: Repacking off is applied
- **WHEN** `repack = false` is configured
- **THEN** the target model and an MTP sidecar model are loaded without the CPU backend's extra buffer types

#### Scenario: Repacking value is not a boolean
- **WHEN** `repack = "off"` is configured
- **THEN** provider configuration fails with an error naming `repack`

## MODIFIED Requirements

### Requirement: MoE expert cache options
The provider SHALL accept `moe_cache_mib` (unsigned integer, MiB, default unset = `0` = disabled), as in llama.cpp's `--moe-cache-mib`. It is a GPU cache for MoE expert weights kept in host memory, split among devices like the layers. It SHALL also accept `moe_cache_cpu_share` (float in 0.0–1.0, default llama.cpp's). A negative or non-integer `moe_cache_mib`, or a share outside 0.0–1.0, SHALL be rejected. With `moe_cache_fit = true` the fit SHALL choose an unset size.

#### Scenario: MoE cache unset is disabled
- **WHEN** a llama_cpp provider config has no `moe_cache_mib` key and no `moe_cache_fit` key
- **THEN** generation contexts are created with no MoE expert cache

#### Scenario: MoE cache size is applied in bytes
- **WHEN** `moe_cache_mib = 4096` is configured
- **THEN** every generation context on the target model is created with a 4,294,967,296-byte MoE expert cache

#### Scenario: MoE cache CPU share out of range rejected
- **WHEN** `moe_cache_cpu_share = 1.5` is configured
- **THEN** provider configuration fails with an error naming `moe_cache_cpu_share` and the range 0.0–1.0

### Requirement: Load options are part of a loaded model's identity
`load_mode`, `lazy_mode`, `check_tensors`, `repack`, the ordered `override_tensor` entries and the ordered resolved `shards` paths SHALL be part of a loaded model's identity. A provider configured with a different value for any of them SHALL load the model again. When the model was fitted to device memory, the MoE cache options SHALL also be part of that identity.

#### Scenario: Different override list reloads the model
- **WHEN** two providers use the same `model` and one sets `override_tensor = ["per_layer_token_embd=CPU"]` while the other sets none
- **THEN** each provider uses its own loaded copy of the model

#### Scenario: Same load options reuse the loaded model
- **WHEN** two providers use the same `model`, `load_mode`, `lazy_mode`, `override_tensor` and `shards`
- **THEN** the second provider reuses the model the first one loaded

#### Scenario: Different shard reloads the model
- **WHEN** two providers use the same `model` with different engram files in `shards`
- **THEN** each provider uses its own loaded copy of the model

#### Scenario: Tensor validation and repacking reload the model
- **WHEN** two providers use the same `model` and one sets `check_tensors = true` or `repack = false` while the other sets neither
- **THEN** each provider uses its own loaded copy of the model
