# Spec Delta

## MODIFIED Requirements

### Requirement: llama.cpp fits the model by default
Unless `fit` is set to `false`, the llama.cpp provider SHALL fit the model to free device memory at load. The fit SHALL pick the context size only when `n_ctx` is not configured; a configured `n_ctx` SHALL be kept. A fit SHALL be skipped when `n_gpu_layers`, a device placement or a speculative sidecar model (`speculative.model`) is configured. Speculative decoding with bundled MTP tensors SHALL NOT skip the fit.

#### Scenario: Unconfigured model is fitted
- **WHEN** a llama.cpp model has neither `n_ctx` nor `fit` configured
- **THEN** the model is fitted to free device memory at load
- **AND** the fit picks the context size

#### Scenario: Configured n_ctx is kept by the fit
- **WHEN** a llama.cpp model is configured with `n_ctx = 65536` and no `fit`
- **THEN** the model is fitted to free device memory at load
- **AND** its context size stays 65,536

#### Scenario: Fit can be turned off
- **WHEN** a llama.cpp model is configured with `fit = false`
- **THEN** no fit runs at load

#### Scenario: Bundled MTP model is fitted
- **WHEN** a llama.cpp model is configured with `speculative = { type = "mtp" }`, no `speculative.model`, and neither `n_ctx` nor `fit`
- **THEN** the model is fitted to free device memory at load
- **AND** the fit picks the context size
- **AND** the provider reports that size as its context window

#### Scenario: Sidecar MTP model skips the fit
- **WHEN** a llama.cpp model is configured with `speculative = { type = "mtp", model = "/models/draft.gguf" }` and no `n_ctx`
- **THEN** no fit runs at load
- **AND** the warning for a missing context size names the configured speculative sidecar as the reason

## ADDED Requirements

### Requirement: llama.cpp fit accounts for the MTP draft context
When a model with bundled MTP speculative decoding is fitted, the fit SHALL count the memory of the MTP draft context next to the target context, so that both fit in free device memory together. The MTP draft context runs on the target model's weights, so the fit SHALL NOT count those weights twice.

#### Scenario: Fitted context leaves room for the MTP context
- **WHEN** a model with bundled MTP tensors is configured with `speculative = { type = "mtp" }` and no `n_ctx`
- **THEN** the fitted context size is no larger than the size fitted for the same model without `speculative`

### Requirement: llama.cpp fit keeps configured load options
A fit SHALL measure the model as configured: with its `shards`, `load_mode`, `lazy_mode`, configured `override_tensor` entries and MoE cache options. The fit SHALL keep every configured `override_tensor` entry and SHALL still choose the context size when `n_ctx` is not configured. When the model fits only if layers move, the fit SHALL fail, log a warning, and load the model with the configured overrides and llama.cpp's default offload.

#### Scenario: Fit with an override picks a context size
- **WHEN** a model is configured with `override_tensor = ["per_layer_token_embd=CPU"]`, no `n_ctx`, and fits in free device memory once its context is reduced
- **THEN** the fit picks the context size
- **AND** tensors matching `per_layer_token_embd` stay in the CPU buffer type

#### Scenario: Fit that would move layers keeps the overrides
- **WHEN** a model is configured with `override_tensor = ["per_layer_token_embd=CPU"]` and does not fit in free device memory even at `fit_min_ctx`
- **THEN** a warning is logged that the fit failed because tensor overrides are configured
- **AND** the model is loaded with the configured overrides and llama.cpp's default offload

#### Scenario: Fit measures configured shards
- **WHEN** a split model is configured with `shards` naming an engram file and no `n_ctx`
- **THEN** the fit measures the first part together with the engram file, not the split parts the shards replace
