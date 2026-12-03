# Tasks

## 1. Chat capabilities carry a context window (`querymt`)

- [x] 1.1 In `crates/querymt/src/chat/mod.rs`:
  - mark `ChatCapabilities` `#[non_exhaustive]`;
  - add `context_window: Option<NonZeroU64>` with `#[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "window_or_none")]`, where `window_or_none` reads an optional `u64` and maps `0` to `None`;
  - add `#[must_use] pub const fn with_context_window(self, NonZeroU64)`, and `#[must_use]` on every other `ChatCapabilities` builder;
  - set `None` in `ChatCapabilities::NONE`;
  - document the field (including that `0` is read as none) and the builder.

  Move the struct literal in `crates/querymt-remote/src/provider_share/guarded/tests.rs` to `NONE` plus builders. Verify: `cargo check -p querymt --all-features` and `cargo check -p querymt-remote --all-features --tests`.
- [x] 1.2 Tests next to `plugin_capabilities_carry_the_prompt_cache_declaration` in `crates/querymt/src/plugin/extism_impl/host/mod.rs`:
  - `plugin_capabilities_carry_the_context_window`: no field gives `None`, and `"context_window": 8192` gives 8,192.
  - `plugin_capabilities_reporting_zero_window_report_none`: `0` gives `None` and keeps `streaming`. Covers model-context-window / A plugin reporting zero reports no window.
  - `capabilities_without_a_window_serialize_without_the_field`.

  Verify: `cargo nextest run -p querymt --all-features -E 'test(/context_window|zero_window|without_a_window/)'`.
- [x] 1.3 `cargo fmt -p querymt -- --check` and `cargo clippy -p querymt --all-targets --all-features -- -D warnings`.
- [x] 1.4 Confirm Extism provider plugins still build: `cargo build -p qmt-openai --release --target wasm32-wasip1`.

## 2. llama.cpp: default fit, window reported, load warning (`qmt-llama-cpp`)

- [x] 2.1 Fit by default, in `crates/providers/llama-cpp/src/provider.rs`:
  - extract the skip rules of `fit_settings` into a pure `fn fit_skip_reason(cfg, placement) -> Option<&'static str>`; it also returns a reason when the build has no `common` feature and `fit` was not configured;
  - make `fit_settings` read `cfg.fit.unwrap_or(true)`;
  - log the skip message at `info` only when `fit = true` was configured, and at `debug` when the fit was defaulted on.

  Update the `fit` doc comment in `config.rs`: "Defaults to `true`, as in llama.cpp. Picks `n_ctx` only when it is not set; with `n_ctx` set, places the model so that context fits." Update tests that assumed an unset `fit` means no fit. Tests:
  - `unconfigured_model_is_fitted`: `offload` gives `Offload::Fit` for a cfg with neither `n_ctx` nor `fit`, and its fit params leave the context size for the fit to pick. Covers model-context-window / Unconfigured model is fitted.
  - `configured_n_ctx_is_kept_by_the_fit`: a cfg with `n_ctx = 65536` and no `fit` gives `Offload::Fit`, and `with_fitted_n_ctx` keeps 65,536. Covers model-context-window / Configured n_ctx is kept by the fit.
  - `fit_can_be_turned_off`: `fit = false` gives `Offload::Fixed`. Covers model-context-window / Fit can be turned off.

  Keep the existing cache-key and `fitted_context_never_overrides_a_configured_one` tests passing. Verify: `cargo check -p qmt-llama-cpp --no-default-features --features native`.
- [x] 2.2 Report the window. Factor the body of `LlamaCppProvider::capabilities` into a free `fn chat_capabilities(n_ctx: Option<u32>) -> ChatCapabilities`, which adds `with_context_window` only for a non-zero `n_ctx`, and call it with `self.cfg.n_ctx`. Unit tests in `provider.rs`:
  - `configured_n_ctx_is_reported`. Covers model-context-window / Configured n_ctx is reported.
  - `fitted_size_is_reported` (via `with_fitted_n_ctx`). Covers model-context-window / Fitted size is reported.
  - `configured_n_ctx_wins_over_a_fit`. Covers model-context-window / Configured n_ctx wins over a fit.
  - `no_window_is_reported_without_a_size`: an unset `n_ctx` and `n_ctx = 0` both report none. Covers model-context-window / No window is reported without a size.
- [x] 2.3 Warn when no size is set. Add a pure `fn missing_context_size_warning(cfg, placement) -> Option<String>`: `None` when `cfg.n_ctx` is set; otherwise a message that names the reason (`fit = false`, else the `fit_skip_reason`, else that the fit picked no size), says the provider reports no context window and generation uses llama.cpp's 512-token default, and says to set `n_ctx`. Log it at `warn` from `log_memory_advisory`, which runs on a fresh load only. Unit tests in `provider.rs`:
  - `warns_when_the_fit_is_off`: names `fit = false` and `n_ctx`. Covers model-context-window / Fit turned off.
  - `warns_when_the_fit_is_skipped`: with `n_gpu_layers = 99`, names `n_gpu_layers` and `n_ctx`. Covers model-context-window / Fit skipped by another setting.
  - `warns_when_the_fit_picked_no_size`: a default-fit cfg whose `n_ctx` is still unset names `n_ctx`. Covers the warning of model-context-window / No allocation fits; the unfitted load on `FitError::Failure` is existing, unchanged code.
  - `no_warning_when_a_size_is_set`. Covers model-context-window / No warning when a size is set.
- [x] 2.4 Update `docs/docs/core/available-providers.md` under llama.cpp, and verify each statement against the code:
  - `fit`: on unless `fit = false`; it picks the size only when `n_ctx` is unset, and otherwise only the placement;
  - `n_ctx`: replace "default: model native size". Unset, the fit picks it: the model's trained size when that fits free memory, else the largest that fits. When no fit runs, generation uses 512 tokens and the load logs a warning;
  - memory: the fitted size can take all free memory but `fit_margin_mib`, measured once at load; set `n_ctx` or raise `fit_margin_mib` on a machine that runs other heavy work;
  - the window the provider reports is the configured or fitted size.
- [x] 2.5 Run `cargo nextest run -p qmt-llama-cpp --no-default-features --features native -E 'test(/reported|wins_over_a_fit|fitted|fit_can|kept_by_the_fit|warns_when|no_warning|cache_key/)'`, then `cargo fmt -p qmt-llama-cpp -- --check` and `cargo clippy -p qmt-llama-cpp --all-targets --no-default-features --features native -- -D warnings`.

## 3. One helper for the window, used by every reader (`querymt-agent-runtime`)

- [x] 3.1 In `crates/agent-runtime/src/middleware/state.rs`, add to `ModelProfile` the documented method `context_window(&self, provider: &str, model: &str) -> Option<NonZeroU64>`: the provider's report in `capabilities.context_window`, else the `get_model_info` limit. Put the precedence in a pure `fn first_known_window(reported: Option<NonZeroU64>, catalog: impl FnOnce() -> Option<u64>) -> Option<NonZeroU64>`. `ModelProfile` gains no field, and `SessionHandle::resolve_model` does not change. Tests on the pure function, so no catalog or network is needed:
  - `provider_reported_window_wins_over_the_catalog` (also asserts the catalog closure is not called). Covers model-context-window / Provider-reported window wins over the catalog.
  - `catalog_window_used_when_the_provider_reports_none`. Covers model-context-window / Catalog window used when the provider reports none.
  - `window_unknown_when_no_source_has_one` (also a catalog limit of 0). Covers model-context-window / Window unknown when no source has one.
- [x] 3.2 `ContextTurn::max_tokens` also takes `&ModelProfile`. `FromSession` uses `profile.context_window(provider, model)` (converted with `usize::try_from`, saturating), else `fallback_max_tokens`; `Manual` is unchanged. Tests in `middleware/context.rs`:
  - `context_warning_uses_the_provider_reported_window`. Covers model-context-window / Context warning uses the provider-reported window.
  - `manual_limit_is_kept`: a profile reporting 16,384 with a manual limit of 8,000 computes against 8,000. Covers model-context-window / Manual limit is kept.
  - `unknown_window_keeps_the_middleware_fallback`. Covers model-context-window / Unknown window keeps the middleware fallback.

  Existing agent-middleware context-warning tests must keep passing.
- [x] 3.3 `AgentConfig::context_window(&self, profile: &ModelProfile, provider: &str, model: &str) -> u32` keeps the `context_window_override` test hook first. Otherwise it reads `profile.context_window(provider, model)` (converted with `u32::try_from`, saturating), and unknown stays `u32::MAX`. Request preparation's size check, its override clamp and the context hook input use it. Confirm `recovery_cap_is_clamped_after_preparing_the_request` and the tests that use `with_context_window_override` (`history_consistency_tests.rs`, `test_utils/delegation.rs`, `delegation_loop_tests.rs`) pass unchanged. Tests with a fixture provider reporting a window:
  - `oversized_request_stopped_before_sending`. Covers model-context-window / Oversized request stopped before sending.
  - `context_hooks_see_the_reported_window`. Covers model-context-window / Context hooks see the reported window.
- [x] 3.4 `output_limit.rs` `context_room` also takes `&ModelProfile` and uses `profile.context_window(provider, model)`. Verify the existing output-limit-recovery tests pass, and add `recovery_room_uses_the_reported_window`. Covers model-context-window / Recovery room uses the reported window.
- [x] 3.5 Update the docs:
  - `docs/docs/agent/middleware.md`: the context limit is the window the provider reports, then the models.dev limit; `fallback_max_tokens` applies when neither is known.
  - `docs/docs/agent/hooks.md`, under "context projection": the hook's `context_window` is that same window, or `u32::MAX` when unknown.
- [x] 3.6 Verify that the helper is the only window lookup of the three readers: `rg get_model_info crates/agent-runtime/src/middleware/context.rs crates/agent-runtime/src/middleware/output_limit.rs crates/agent-runtime/src/agent/agent_config.rs` finds no call. Then run `cargo check -p querymt-agent-runtime --features remote,oauth,plugin-loaders,api`, `cargo t-runtime -E 'test(/window|context|output_limit|recovery|oversized|hooks_see|manual_limit/)'`, `cargo fmt -p querymt-agent-runtime -- --check`, `cargo cl-runtime`.

## 4. Announce the window (`querymt-agent-runtime`)

- [x] 4.1 After the prompt run's `execution::resolve_model` succeeds in `session_actor.rs`, emit `ProviderChanged` when `model.profile.capabilities.context_window` is `Some`: provider, model and `config_id` from the handle's `LLMConfig`, `provider_node_id` from the handle, and the window as `context_limit`. Leave session start, model switch and native `/compact` unchanged. Tests:
  - `fitted_size_announced_after_the_model_loads`: a mock provider reports 24,576. Assert from the durable journal that the event comes before `llm_request_start`, and check the ACP `usage_update` size from `replay_agent_events_to_session_notifications` over those events. Covers model-context-window / Fitted size announced after the model loads.
  - `no_announcement_when_the_provider_reports_none`. Covers model-context-window / No announcement when the provider reports none.
  - `superseded_binding_is_not_announced`: after a model switch commits, the pinned run's binding is not announced.
- [x] 4.2 Test that a second run announces again and that the repeated `ProviderChanged` keeps the last measurement on every path: live ACP projection, history replay and the history-window summary (`repeated_window_announcement_keeps_the_measurement`). Covers model-context-window / Repeated announcement keeps the measurement, and guards acp-session-updates / Same model selected again.
- [x] 4.3 Run `cargo t-runtime -E 'test(/announce|announcement|repeated_window/)'`, `cargo fmt -p querymt-agent-runtime -- --check`, `cargo cl-runtime`.

## 5. Mesh and host quota (`querymt-agent-runtime`, `querymt-remote`)

- [x] 5.1 In `crates/querymt-remote/src/provider_backend.rs`:
  - change the `QuotaEstimate::for_chat`/`from_call` parameter `n_ctx: Option<u64>` to `context_window: Option<NonZeroU64>`, and drop the `> 0` filter;
  - make `RemoteProviderBackend::prepare_chat` pass `provider.capabilities().context_window` instead of matching provider names.

  Tests in `provider_backend.rs`:
  - `host_quota_capped_at_the_reported_window`. Covers model-context-window / Host quota capped at the reported window.
  - `host_quota_keeps_the_catalog_ceiling`. Covers model-context-window / Host quota keeps the catalog ceiling.

  Keep `reservation_uses_profile_fallback_only_for_a_model_missing_from_models_dev` passing.
- [x] 5.2 In `crates/agent-runtime/src/session/provider.rs`, remove `llama_cpp_context_limit`, `ProviderSnapshot::llama_cpp_n_ctx` (four literals and `from_remote_contract`) and `ProviderQuotaInputs::llama_cpp_n_ctx`. `quota_inputs` takes `context_window` from `self.provider.capabilities()`. Replace the `llama_cpp_context_limit` assertions with `quota_inputs_read_the_reported_window` (a mock provider reporting 8,192 caps the estimate at 8,192; an aliased provider name makes no difference). Verify: `rg 'llama_cpp_n_ctx|llama_cpp_context_limit|"llama-cpp"' crates/agent-runtime/src crates/querymt-remote/src` finds no context-size code.
- [x] 5.3 Remote window tests:
  - `remote_llama_cpp_window_reaches_the_client`: a host snapshot of a provider reporting 24,576 sends its `contract_info()` through a JSON round trip as `ProviderContractInfo`; a profile built from the deserialized capabilities returns 24,576 from `context_window`. (The client side copies the negotiated contract's capabilities onto the profile; a `MeshChatProvider` with a canned contract cannot be built without a mesh.) Covers model-context-window / Remote llama.cpp window reaches the client.
  - `peer_without_the_window_falls_back_to_the_catalog`: a contract serialized without the field deserializes to no window, and `first_known_window` then takes the catalog limit. Covers model-context-window / Peer without the field falls back to the catalog.
- [x] 5.4 Update `docs/docs/agent/mesh.md`: the quota ceiling is the window the host's provider reports, then the model's models.dev limit, then, for a model missing from models.dev, the profile's `fallback_max_tokens`.
- [x] 5.5 Run `cargo nextest run -p querymt-remote --all-features -E 'test(/quota|reservation|window/)'` and `cargo t-runtime -E 'test(/window|quota/)'`. Then `cargo fmt -p querymt-remote -- --check`, `cargo fmt -p querymt-agent-runtime -- --check`, `cargo clippy -p querymt-remote --all-targets --all-features -- -D warnings`, and `cargo cl-runtime`.

## 6. Integration and release notes

- [x] 6.1 Add an "Unreleased" CHANGELOG.md entry:
  - the local llama.cpp context window is reported to the agent, clients and mesh peers;
  - **BREAKING:** llama.cpp fits by default, as `llama-server` does, with or without `n_ctx`. Without `n_ctx` the fit can pick the model's trained size and take all free memory but `fit_margin_mib`; placement is chosen by the fit; loads take longer. `fit = false` keeps the old behaviour, and `n_ctx` chooses the size;
  - llama.cpp warns at load when no context size is set;
  - **BREAKING (Rust API):** `ChatCapabilities` is `#[non_exhaustive]` and gains `context_window: Option<NonZeroU64>`; `QuotaEstimate::for_chat` takes `context_window`.
- [x] 6.2 Build the downstream packages: `cargo t-agent --no-run` and `cargo t-gpui --no-run`.
- [x] 6.3 Manual check in qmtcode with a cached GGUF model and neither `n_ctx` nor `fit` (run against `unsloth/Qwen3.5-9B-GGUF:Q5_K_M` on Metal; results in deviations.md DEV-4):
  - the model is fitted at load, and the log names the fitted size;
  - `session/new` shows no context meter;
  - the meter shows the fitted size after the first prompt, and a second prompt keeps the measurement.

  Repeat with `n_ctx = 65536` and confirm the fit runs and the meter shows 65,536 after the first prompt. Repeat with `fit = false` and no `n_ctx`, and confirm the load warning names `fit = false` and `n_ctx` and no meter appears. Repeat with an image prefill request on a fitted model and confirm it completes. This covers the end-to-end path of model-context-window / Fitted size announced after the model loads, which needs a real model and is not automated.
- [x] 6.4 `openspec validate report-local-model-context-window --strict`.
