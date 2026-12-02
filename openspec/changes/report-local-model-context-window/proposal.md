# Proposal: report-local-model-context-window

## Why

The agent learns a model's context window only from the models.dev catalog. Local llama.cpp models (`hf:…/x.gguf`, `file:…`) have no catalog entry, so the size they run with never reaches the agent:

- The UI shows no context meter.
- The context middleware plans for its 32,000-token fallback.
- Request preparation treats the window as unlimited. It does not stop an oversized request, so llama.cpp rejects the request instead.

The llama.cpp provider already knows the size it was configured or fitted with; nothing asks it. And when the user configures neither `n_ctx` nor `fit`, there is no size to report: generation runs at llama.cpp's 512-token library default, which llama.cpp's own tools never use and which is too small for any agent request.

## What Changes

- **A provider can report its model's context window.** Chat capabilities gain an optional, non-zero context window in tokens.
- **llama.cpp reports the size it was configured or fitted with.** That is the configured `n_ctx`, else the size the fit picked. With neither, it reports no window, as today. How the provider sizes its contexts does not change.
- **llama.cpp fits by default, as `llama-server` does. BREAKING (llama.cpp provider behaviour).** Unless `fit` is set to `false`, the model is fitted to free device memory at load. `n_ctx` and `fit` stay independent:
  - the fit always chooses the placement (`n_gpu_layers`, tensor split, MoE experts kept on the CPU);
  - it chooses the context size only when `n_ctx` is not set. It keeps the model's trained size when that fits, and otherwise picks the largest size that fits (at least `fit_min_ctx`);
  - with `n_ctx` set, it keeps that size and places the model so the weights plus that KV cache fit.

  So a model with neither setting gets a usable size, and that size is reported. `fit = false` restores the old behaviour.
- **llama.cpp warns when no context size is set.** When `n_ctx` is not set and the fit is off, skipped or finds no allocation, the load logs a warning that names the reason and says to set `n_ctx`. The provider then reports no window and sizes contexts as it does today.
- **One definition of a model's window.** The effective window is the first known of:
  1. the size the provider reports;
  2. the models.dev entry.

  Every in-run reader uses it, where each used to ask models.dev on its own:
  - the context middleware's warning and auto-compaction threshold;
  - request preparation's size check, its existing clamp of an output-cap override, and the `context_window` given to context hooks;
  - output-limit recovery's room calculation.
- **The window reaches clients.** After a run resolves its model, when the provider reports a window, the agent emits `provider_changed` with it as `context_limit`, before the run's first model request. It does so on every such run. Session start and model switch keep announcing the catalog limit.
- **Mesh peers see a hosted model's window.** It travels in the capabilities already sent with the provider contract. Host-side quota estimates read it from the built provider instead of matching the provider name and reading `n_ctx` from configuration or request parameters.
- **Removed:** the quota-only `n_ctx` side channels. These are the provider-name match on `llama_cpp`/`llama.cpp`/`llama-cpp` in two places, and the snapshot field carrying it.

## Non-goals

- Changing how llama.cpp sizes its contexts. Without a configured or fitted size, generation still uses 512 tokens, and prefill and MTP still size each request up to the model's trained size.
- Changing what an unknown window means:
  - request preparation still applies no size check;
  - the context middleware still uses `fallback_max_tokens`.
- Showing a local model's window before its first prompt. Session start, model switch and `_querymt/modelInfo` keep reporting the catalog limit, so the meter of a local model appears when its first run resolves the model.
- Reporting windows from other local providers (mistral.rs). The capability field allows it later.
- Deduplicating the per-run announcement across runs.
- The compaction model's window, when compaction runs on another provider.
- Exact token counts in request preparation. The size check uses the existing estimate, so llama.cpp can still reject a request that the estimate undercounts.

## Deferred to follow-up changes

These were part of an earlier draft of this change. Each changes behaviour beyond reporting, so each gets its own change:

- **One sizing rule for llama.cpp contexts:** the same size for generation, prefill and MTP, no 512-token case, `n_ctx = 0` rejected when the provider is built, and one context error on every path.
- **An upper bound for the fitted size:** the fit can pick the model's full trained size. Whether querymt caps that by default is undecided.
- **Clamping the model's initial output cap** to the room left in the window. This changes requests to every provider with a known window, not only llama.cpp.
- **A declared window before the model is loaded:** announcing a configured `n_ctx` at session start and model switch, and returning it from `_querymt/modelInfo`.

## Capabilities

### New Capabilities
- `model-context-window`: how the agent determines a model's effective context window (the provider-reported size, then the catalog), what the llama.cpp provider reports and how it gets a size by default, how every in-run reader uses the window, and how it is reported to clients and mesh peers.

### Modified Capabilities
- None. `acp-session-updates`, `agent-middleware` and `output-limit-recovery` already speak of "the active model's effective context limit". This change defines that value without changing their requirements.

## Impact

**Packages**
- `querymt`: chat capabilities gain an optional context window and become `#[non_exhaustive]`.
- `qmt-llama-cpp` (feature `native` and the GPU features): default fit, window reported, load warning.
- `querymt-agent-runtime` (features `remote`, `oauth`, `plugin-loaders`, `api`): the window helper, the three readers, the per-run announcement, quota inputs.
- `querymt-remote`: host quota estimate.
- `querymt-agent-services`: the `fallback_max_tokens` path stays.
- `querymt-agent` (facade) and `querymt-gpui`: downstream builds only; no code change expected.

**Public Rust API**
- `querymt::chat::ChatCapabilities`:
  - becomes `#[non_exhaustive]`;
  - gains `context_window: Option<NonZeroU64>` and a `#[must_use] const fn with_context_window(NonZeroU64)` builder;
  - all of its builders become `#[must_use]`.

  Code outside `querymt` that builds it with a struct literal must switch to `ChatCapabilities::NONE` or `Default` plus builders. Inside the workspace that is one test provider. Assigning fields on a `Default` value still compiles.
- `querymt_agent_runtime::middleware::ModelProfile` gains a method, `context_window(provider, model) -> Option<NonZeroU64>`. It gains no field, so this is additive.
- `querymt_remote::peer_access::quota::QuotaEstimate::for_chat`: the `n_ctx: Option<u64>` parameter becomes `context_window: Option<NonZeroU64>`.
- `qmt-llama-cpp` `LlamaCppConfig::fit`: same type, new default meaning (on unless set to `false`).

**Wire shapes**
- Extism plugin contract: `capabilities` gains an optional `context_window`. A plugin that omits it, or sends `0`, reports none. It is omitted when there is none. Additive, so no contract version bump.
- Mesh `ProviderContractInfo.capabilities`: carries the same optional field. Additive.
- `provider_changed`: no shape change. A session whose provider reports a window gets one more `provider_changed` per run.
- Context hook input: no schema change. `context_window` now carries the provider-reported window for local models.

**Behaviour changes**
- **BREAKING:** llama.cpp fits by default, with or without `n_ctx`. The fit still skips itself when `n_gpu_layers`, a device placement or `speculative` is configured.
  - Without `n_ctx`, memory use rises: the fit can pick up to the model's trained size, leaving `fit_margin_mib` (1 GiB by default) free per device.
  - With `n_ctx`, a model that already fits stays fully on the GPU. A model that did not fit, and used to fail at load or decode, now loads with some layers or experts on the CPU.
  - Every fitted load takes longer while the fit measures memory.
  - With a fitted size, prefill and MTP contexts use that size too, as they already do with `fit = true`.

  Set `fit = false` to keep the previous behaviour, or set `n_ctx` to choose the size.
- For local models whose provider reports a window:
  - the context middleware uses it instead of the 32,000 fallback;
  - request preparation stops a request that exceeds it, where llama.cpp used to reject the request.
- No change to config keys, the session DB, Python bindings or typeshare types.

**Docs and changelog**
- Docs:
  - `docs/docs/agent/middleware.md`: where the context limit comes from.
  - `docs/docs/agent/hooks.md`: where the context hook's `context_window` comes from.
  - `docs/docs/agent/mesh.md`: the quota ceiling source.
  - `docs/docs/core/available-providers.md`: llama.cpp default fit, what an unset `n_ctx` means, and the memory the fit can take.
- CHANGELOG "Unreleased" entry.
