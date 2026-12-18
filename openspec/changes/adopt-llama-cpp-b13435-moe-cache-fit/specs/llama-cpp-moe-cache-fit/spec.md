# Spec Delta

## Purpose

Defines how the llama-cpp provider picks the MoE cache arguments of a Mixture-of-Experts model from free device memory when the model is loaded: the `moe_cache_fit` option, which configured options it keeps, how it composes with the layer fit, and where its choices take effect.

## ADDED Requirements

### Requirement: MoE cache fit option
The llama-cpp provider SHALL accept `moe_cache_fit` (boolean, in `[providers.config]` or `[agent.parameters]`), with llama.cpp's `--moe-cache-fit` meaning. Unset SHALL mean `false`: no MoE cache fit runs. A value that is not a boolean SHALL be rejected when the provider configuration is parsed, with an error naming `moe_cache_fit`.

#### Scenario: MoE cache fit unset does not run
- **WHEN** a llama_cpp provider config has no `moe_cache_fit` key
- **THEN** no MoE cache fit runs at load, and the model is loaded as it was before this option existed

#### Scenario: MoE cache fit value is not a boolean
- **WHEN** `moe_cache_fit = "auto"` is configured
- **THEN** provider configuration fails with an error naming `moe_cache_fit`

### Requirement: MoE cache fit picks the unset MoE cache arguments
With `moe_cache_fit = true` the provider SHALL run llama.cpp's MoE cache fit before the model is loaded, without allocating the weights. The fit SHALL be able to choose: whether all expert tensors stay in host memory, the MoE cache size, the ubatch size, the load mode and the thread counts. It SHALL NOT choose `moe_cache_cpu_share`. It SHALL change nothing for a model without experts, or one that fits in free device memory unless a cache size is configured (next requirement).

#### Scenario: Model larger than the device gets host experts and a cache
- **WHEN** a Mixture-of-Experts model that does not fit in free device memory is loaded with `moe_cache_fit = true`, `n_ctx` set and no tensor override
- **THEN** its expert tensors are loaded into the CPU buffer type
- **AND** its generation context is created with a MoE expert cache larger than 0

#### Scenario: Model that fits is left unchanged
- **WHEN** a Mixture-of-Experts model that fits in free device memory with the margin is loaded with `moe_cache_fit = true`, `n_ctx` set, and neither `moe_cache_mib` nor a tensor placement configured
- **THEN** no expert tensor is moved to the CPU buffer type and its generation context has no MoE expert cache

#### Scenario: Model without experts is left unchanged
- **WHEN** a model without expert tensors is loaded with `moe_cache_fit = true`
- **THEN** the model is loaded with the same parameters as with `moe_cache_fit` unset

#### Scenario: CPU share is not chosen
- **WHEN** a model is loaded with `moe_cache_fit = true` and no `moe_cache_cpu_share`
- **THEN** its generation context is created with llama.cpp's default CPU share

### Requirement: A configured cache size keeps the experts in host memory
With `moe_cache_fit = true`, `moe_cache_mib` above 0 and no tensor placement configured, the MoE cache fit SHALL keep all expert tensors in host memory, also for a model that fits in free device memory, so that the configured cache has experts to serve.

#### Scenario: Configured cache size moves the experts of a model that fits
- **WHEN** a Mixture-of-Experts model that fits in free device memory is loaded with `moe_cache_fit = true` and `moe_cache_mib = 4096`, and no tensor placement is configured
- **THEN** its expert tensors are loaded into the CPU buffer type and its generation context has a 4,096 MiB MoE expert cache

### Requirement: MoE cache fit keeps configured options
The MoE cache fit SHALL change only options that are not configured. An option counts as configured when its key is present, also when its value equals llama.cpp's default. This applies to `moe_cache_mib`, `n_batch`, `n_ubatch`, `load_mode`, `n_threads` and `n_threads_batch`. With any tensor placement configured (`override_tensor`, `cpu_moe = true` or `n_cpu_moe` above 0) the fit SHALL keep the placement and SHALL NOT move experts.

#### Scenario: Configured ubatch equal to the llama.cpp default is kept
- **WHEN** `moe_cache_fit = true` and `n_ubatch = 512` are configured
- **THEN** every generation context is created with an ubatch size of 512

#### Scenario: Configured cache size is kept
- **WHEN** `moe_cache_fit = true`, `cpu_moe = true` and `moe_cache_mib = 4096` are configured
- **THEN** every generation context on the target model is created with a 4,096 MiB MoE expert cache

#### Scenario: Configured load mode is kept
- **WHEN** `moe_cache_fit = true` and `load_mode = "mmap"` are configured
- **THEN** the model is loaded with load mode `mmap`

#### Scenario: Configured tensor override keeps the placement
- **WHEN** `moe_cache_fit = true` and `override_tensor = ["per_layer_token_embd=CPU"]` are configured
- **THEN** the model is loaded with exactly that tensor override, and the fit adds none

#### Scenario: Batch size is never changed
- **WHEN** `moe_cache_fit = true` is configured and `n_batch` is not
- **THEN** every generation context is created with the batch size it has with `moe_cache_fit` unset

### Requirement: MoE cache fit keeps a memory-mapped load for lazy mode on
With `lazy_mode = "on"` the MoE cache fit SHALL NOT change the load mode, also when `load_mode` is not configured, because on-demand reading needs a memory-mapped load.

#### Scenario: Lazy mode on keeps the default load mode
- **WHEN** `moe_cache_fit = true` and `lazy_mode = "on"` are configured and `load_mode` is not
- **THEN** the model is loaded with llama.cpp's default load mode

### Requirement: MoE cache fit and a zero cache size exclude each other
`moe_cache_fit = true` together with `moe_cache_mib = 0` SHALL be rejected when the provider is built, before any file is downloaded, with an error naming both options. `moe_cache_mib = 0` turns the cache off, and llama.cpp reads a size of 0 as "not given".

#### Scenario: Cache size zero with the fit rejected
- **WHEN** `moe_cache_fit = true` and `moe_cache_mib = 0` are configured
- **THEN** provider configuration fails with an error naming `moe_cache_fit` and `moe_cache_mib`

### Requirement: MoE cache fit choices apply to generation contexts
The cache size, the ubatch size and the thread counts the MoE cache fit chose SHALL be used by every context the provider creates for generation on the target model, for as long as the model stays loaded, including providers that reuse the loaded model. The cache size SHALL be applied in whole MiB, rounded down. They SHALL NOT apply to speculative draft contexts. A request with images or audio SHALL keep an ubatch size equal to its batch size when `n_ubatch` is not configured.

#### Scenario: Fitted cache size reaches the generation context
- **WHEN** the MoE cache fit chose a cache of 9,437,184,000 bytes for a model
- **THEN** every generation context on that model is created with a 9,000 MiB MoE expert cache

#### Scenario: Fitted ubatch reaches the generation context
- **WHEN** the MoE cache fit chose an ubatch size of 2048 for a model
- **THEN** every text generation context on that model is created with an ubatch size of 2048

#### Scenario: Second provider on the same model uses the fitted values
- **WHEN** a second provider is built with the same configuration as one whose model was fitted
- **THEN** it reuses the loaded model without running the fit again, and its generation contexts use the same cache size and ubatch size

#### Scenario: Draft context has no fitted cache
- **WHEN** `moe_cache_fit = true` and `speculative = { type = "mtp" }` are configured and the fit chose a cache
- **THEN** the MTP draft context is created with no MoE expert cache

#### Scenario: Image request keeps its ubatch rule
- **WHEN** the MoE cache fit chose an ubatch size of 2048, `n_ubatch` is not configured, the batch size is 4096 and a request has an image
- **THEN** the context of that request is created with an ubatch size of 4096

### Requirement: MoE cache fit is independent of the layer fit
The MoE cache fit SHALL run before the layer fit (`fit`) and SHALL also run when no layer fit runs: with `fit = false`, with `n_gpu_layers` configured and with a device placement configured. It SHALL leave `fit_margin_mib` (default 1024) free on each device. With `n_ctx` not configured it SHALL measure the model's trained context size.

#### Scenario: MoE cache fit runs with the layer fit off
- **WHEN** `moe_cache_fit = true` and `fit = false` are configured
- **THEN** the MoE cache fit runs at load and no layer fit runs

#### Scenario: MoE cache fit runs with n_gpu_layers set
- **WHEN** `moe_cache_fit = true` and `n_gpu_layers = 99` are configured
- **THEN** the MoE cache fit runs at load, measuring the model with 99 layers offloaded

#### Scenario: MoE cache fit runs with a device placement
- **WHEN** `moe_cache_fit = true` and `devices = ["CUDA0", "CUDA1"]` are configured
- **THEN** the MoE cache fit runs at load on those two devices

#### Scenario: Margin is shared with the layer fit
- **WHEN** `moe_cache_fit = true` and `fit_margin_mib = 2816` are configured
- **THEN** the MoE cache fit leaves 2,816 MiB free on each device

#### Scenario: Both fits run in order
- **WHEN** a Mixture-of-Experts model larger than the device is loaded with `moe_cache_fit = true`, `n_ctx = 65536` and `fit` unset
- **THEN** the MoE cache fit runs first, the layer fit runs after it and keeps the expert placement and the cache size, and the model loads with a context size of 65,536

### Requirement: MoE cache fit inputs are part of a loaded model's identity
`moe_cache_fit` SHALL be part of a loaded model's identity. With `moe_cache_fit = true`, every option the fit measures or keeps SHALL be part of it too: the context options, the MoE cache options, `fit_margin_mib`, `n_threads` and `n_threads_batch`. A provider configured with a different value for any of them SHALL load the model again.

#### Scenario: MoE cache fit reloads the model
- **WHEN** two providers use the same `model` and one sets `moe_cache_fit = true` while the other does not
- **THEN** each provider uses its own loaded copy of the model

#### Scenario: Different MoE cache fit inputs reload the model
- **WHEN** two providers use the same `model` with `moe_cache_fit = true`, and differ in `n_ubatch`, `moe_cache_mib`, `fit_margin_mib` or `n_threads`
- **THEN** each provider uses its own loaded copy of the model

### Requirement: MoE cache fit measures a bundled MTP draft
When bundled MTP speculative decoding is configured, the MoE cache fit SHALL measure the MTP draft context together with the target context, as a draft that is linked to its target, so that the cache leaves room for both.

#### Scenario: Bundled MTP draft is measured with the target
- **WHEN** `moe_cache_fit = true` and `speculative = { type = "mtp" }` are configured for a model with bundled MTP tensors
- **THEN** the cache size the fit chooses is not larger than the one it chooses for the same model without `speculative`

### Requirement: Cases where the MoE cache fit does not run
The MoE cache fit SHALL NOT run, and the model SHALL be loaded as configured, when a speculative sidecar model (`speculative.model`) is configured, when `split_mode = "tensor"` is configured, or when the provider build has no `common` feature. Each case SHALL be logged with the reason: at info level for the first two, as a warning for the third.

#### Scenario: Sidecar model skips the MoE cache fit
- **WHEN** `moe_cache_fit = true` and `speculative = { type = "mtp", model = "/models/draft.gguf" }` are configured
- **THEN** no MoE cache fit runs, and a log message says that a speculative sidecar model is configured

#### Scenario: Tensor split mode skips the MoE cache fit
- **WHEN** `moe_cache_fit = true` and `split_mode = "tensor"` are configured
- **THEN** no MoE cache fit runs, and a log message names `split_mode`

#### Scenario: Build without the common feature ignores the option
- **WHEN** `moe_cache_fit = true` is configured in a provider build without the `common` feature
- **THEN** a warning says that `moe_cache_fit` needs the `common` feature, and the model is loaded as configured

### Requirement: A MoE cache fit that fails or changes nothing loads the model as configured
When llama.cpp reports an error from the MoE cache fit, the provider SHALL log a warning and load the model with the configured parameters. When the fit changes nothing, the provider SHALL load the model with the configured parameters and say so in its log. Neither case SHALL fail the load by itself.

#### Scenario: Failed MoE cache fit loads the configured parameters
- **WHEN** llama.cpp reports an error from the MoE cache fit
- **THEN** a warning is logged and the model is loaded with the parameters it has with `moe_cache_fit` unset

#### Scenario: Unchanged MoE cache fit is reported
- **WHEN** the MoE cache fit changes nothing
- **THEN** an info message says that the MoE cache fit changed nothing, and names the three causes: the model fits, it has no experts, or the devices have no room for a cache

### Requirement: MoE cache fit choices are logged
When the MoE cache fit changes a parameter, the provider SHALL log one info message with: whether the experts were moved to host memory, the cache size in MiB, the batch and ubatch sizes, the load mode and the thread counts.

#### Scenario: Choices are logged
- **WHEN** the MoE cache fit moves the experts to host memory and chooses a 9,000 MiB cache, an ubatch size of 2048 and load mode `none`
- **THEN** one info message contains `experts in RAM`, `9000 MiB`, `n_ubatch=2048` and `load_mode=none`

### Requirement: A model with a MoE cache fit runs one generation at a time
A model whose MoE cache fit changed a parameter SHALL run one generation at a time, like a model fitted by the layer fit: the cache is sized for one context, so concurrent requests on the model SHALL wait for their turn. A MoE cache fit that did not run (see "Cases where the MoE cache fit does not run"), failed or changed nothing SHALL NOT by itself make generations wait; a configured layer fit still does.

#### Scenario: Concurrent requests wait
- **WHEN** two requests arrive at the same time for a model loaded with `moe_cache_fit = true` and `fit = false`, and the MoE cache fit changed a parameter
- **THEN** the second request starts generating only after the first one has finished

#### Scenario: Unchanged MoE cache fit does not serialize generations
- **WHEN** two requests arrive at the same time for a model loaded with `moe_cache_fit = true` and `fit = false`, and the MoE cache fit changed nothing, failed or was skipped
- **THEN** the two requests are not made to wait for each other
