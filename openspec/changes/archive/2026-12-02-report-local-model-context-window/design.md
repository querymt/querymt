# Design: report-local-model-context-window

## Context

See proposal.md (Why). The current state the approach builds on:

- **Where the size lives in llama.cpp.**
  - `crates/providers/llama-cpp/src/provider.rs` `with_fitted_n_ctx` writes the size the fit picked into `cfg.n_ctx`; a configured `n_ctx` is never overridden.
  - `fit_settings` runs a fit only for `fit = Some(true)`, and skips it when `n_gpu_layers`, a device placement or `speculative` is configured. A fit that finds no allocation (`FitError::Failure`) loads unfitted.
  - `LlamaCppProvider::capabilities` does not report a size.
- **One size exists exactly when `cfg.n_ctx` is set.** The provider creates a context per request, at five sites:
  - With `cfg.n_ctx` set, all five use it: both builders in `generation.rs`, both prefill paths through `tools/prefill.rs` `prefill_bounds`, and `mtp.rs`.
  - With it unset, there are two rules. `generation.rs` leaves llama.cpp's library default (512). `prefill_bounds` and `mtp.rs` use `min(needed, n_ctx_train)`.
- **What `llama-server` does** (llama.cpp `171527522`, the commit the provider builds against):
  - `n_ctx` defaults to 0, meaning the model's trained size (`common/common.h`, `src/llama-context.cpp`). The 512 is the library default, which the tools override.
  - The fit is on by default (`fit_params = true`), with a 4096-token minimum and a 1 GiB margin per device. These equal the provider's `fit_min_ctx` and `fit_margin_mib` defaults.
  - With `n_ctx` unset the fit starts from the trained size and keeps it when it fits (`common/fit.cpp`). Otherwise it shrinks the context, to the minimum at the least, then moves layers off the GPU. It never returns 0.
  - The server creates one context at startup and holds it. The provider does not; see Risks.
- **Agent readers ask models.dev**, via `querymt_agent_services::model_info::get_model_info`:
  - `crates/agent-runtime/src/middleware/context.rs` `ContextTurn::max_tokens`;
  - `crates/agent-runtime/src/agent/agent_config.rs` `AgentConfig::context_window`, read by request preparation in `agent/execution/transitions.rs`. It applies the `context_window_override` test hook first, and turns unknown into `u32::MAX`. The same value is the context hook's `context_window`, and the bound of the existing output-cap override clamp;
  - `crates/agent-runtime/src/middleware/output_limit.rs` `context_room`.

  Session start (`agent/session_materializer.rs`) and model switch (`agent/session_actor.rs`) also read it for `ProviderChanged`. This change leaves those two alone.
- **Per-run model facts already exist.**
  - `crates/agent-runtime/src/session/provider.rs` `SessionHandle::resolve_model` builds `ModelProfile` (`crates/agent-runtime/src/middleware/state.rs`) once per run. The profile already holds the provider's `capabilities: ChatCapabilities`.
  - Hooks read it through `HookCx::profile`, steps through `TurnEnv.model.profile`.
  - A prompt run resolves its model through `execution::resolve_model` (`agent/execution/stage.rs`), called from `session_actor.rs`. Native `/compact` resolves through `resolve_model_once` in the same file.
- **Quota-only side channels.**
  - `session/provider.rs` `llama_cpp_context_limit` fills `ProviderSnapshot::llama_cpp_n_ctx` and `ProviderQuotaInputs::llama_cpp_n_ctx`, matching on `"llama_cpp" | "llama.cpp"`.
  - `crates/querymt-remote/src/provider_backend.rs` `RemoteProviderBackend::prepare_chat` matches on `"llama_cpp" | "llama-cpp"` and reads `n_ctx` from request params.
  - `ProviderSnapshot::from_remote_contract` sets the field to `None`.
- **Capabilities already reach the mesh.** `crates/querymt-remote/src/provider_protocol.rs` `ProviderContractInfo` already carries `ChatCapabilities`, and has no `deny_unknown_fields`.
  - Host side: `ProviderSnapshot::contract_info` and `RemoteProviderBackend::contract_info` send `provider.capabilities()`.
  - Client side: `provider_client_runtime.rs` `capabilities` returns the negotiated contract's capabilities, and `mesh_client.rs` and `remote_chat_provider.rs` forward it.
- **Automatic compaction is bounded.** `TurnBudgets::mark_automatic_compaction` (`agent/execution/turn.rs`) fails when the previous automatic compaction happened at the same request count. A request that compaction cannot shrink enough therefore ends the run with an error instead of looping.

## Goals / Non-Goals

**Goals:**
- One definition of "the model's context window", used by every in-run consumer.
- No provider-name matching for context size anywhere.
- llama.cpp reports a size only when every context it creates uses that size.
- A zero window cannot be represented, so no reader filters for it.

**Non-Goals:**
- Any change to how llama.cpp sizes a context (see proposal, Deferred).
- A cache of provider-reported windows across runs or sessions; each run reads its own provider's report.
- Changing the meaning of an unknown window (see proposal Non-goals).

## Decisions

### 1. The provider reports the window through `ChatCapabilities`

**What changes** in `crates/querymt/src/chat/mod.rs`:

```rust
#[non_exhaustive]
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ChatCapabilities {
    // ...existing fields...
    /// Context window of the configured model, in tokens. `None` when the
    /// provider does not know it; the caller then uses its catalog.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "window_or_none")]
    pub context_window: Option<NonZeroU64>,
}

impl ChatCapabilities {
    #[must_use]
    pub const fn with_context_window(mut self, window: NonZeroU64) -> Self { /* ... */ }
}
```

- `window_or_none` deserializes an optional `u64` and maps `0` to `None` (rule `serde-custom-with`). A plugin that sends `0` therefore reports no window, and its other capabilities are still read. The field's doc comment says that `0` is read as none, because the generated schema gives a minimum of 1.
- `ChatCapabilities::NONE` gets `None`. The type stays `Copy + Eq`.
- Every `ChatCapabilities` builder gets `#[must_use]` (rule `api-builder-must-use`).

**Why `Option<NonZeroU64>`** (rule `num-nonzero`, `api-parse-dont-validate`):
- A zero window means nothing, and the type forbids it. Readers then need no `> 0` filter like the one in today's `llama_cpp_context_limit`.
- `u64` matches the catalog's `context_limit()`, so both sources share one type.

**Why `#[non_exhaustive]` now** (rule `api-non-exhaustive`): the new field already breaks struct literals outside the crate. Marking the struct now means later fields break nobody. The one workspace literal (`crates/querymt-remote/src/provider_share/guarded/tests.rs`) moves to builders. Assigning a field on a `Default` value (`agent/remote/provider_host_backend.rs`) still compiles.

**Why `ChatCapabilities` and not something new:**
- Every provider returns it, and the wrappers already forward it (`validated_llm.rs`, `metered_provider.rs`, `mesh_client.rs`, `remote_chat_provider.rs`).
- Plugins return it through Extism (`plugin_capabilities`), and it already travels in the mesh contract.

One field reaches every path with no new plumbing.

**Alternatives considered:**
- A new `LLMProvider::context_window()` method. It would need forwarding in every wrapper and a new Extism export and mesh field.
- Reading `n_ctx` back from the resolved config, which is today's quota approach. It never sees the fitted size and needs name matching.

**Compatibility:**
- An old Extism plugin omits the field and deserializes to `None`. This follows the precedent of `plugin_capabilities_without_prompt_cache_declare_no_breakpoints`, so no contract version bump is needed.
- An old mesh peer likewise sends `None`; the client then uses the catalog value.
- An old peer receiving the field ignores it.

### 2. llama.cpp: fit by default, report `cfg.n_ctx`

**2a. Fit by default.** `fit_settings` reads `cfg.fit.unwrap_or(true)`:
- `fit = None` and `fit = true` fit, whether or not `n_ctx` is set;
- `fit = false` turns it off;
- the existing skip rules (`n_gpu_layers`, placement, `speculative`) and the failure fallback are unchanged.

`n_ctx` and `fit` stay independent, as in llama.cpp:
- the fit always chooses the placement (`n_gpu_layers`, tensor split, MoE experts kept on the CPU);
- it chooses the context size only when `n_ctx` is unset (`fit_target_params` returns a size only then);
- with `n_ctx` set, `ContextSettings::fit_params` passes it in, and the fit places the model so the weights plus that KV cache fit.

Details:
- The skip rules move into a pure `fn fit_skip_reason(cfg, placement) -> Option<&'static str>`, which `fit_settings` and the warning in 2c share.
- The skip message ("fit = true has no effect: …") stays at `info` only when `fit = true` was configured. When the fit was only defaulted on, the skip is logged at `debug`, so configuring `n_gpu_layers` does not produce a message about a setting the user never made.
- A build without the `common` feature has no fit. There a defaulted fit is skipped like any other skip, and the existing "needs the `common` feature" warning stays for a configured `fit = true`. Every shipped feature set includes `common` (`native`, `cuda`, `metal`, `rocm`, `vulkan`).
- The `LlamaCppConfig::fit` doc comment and its `config_schema()` description state the new default.

*Why:* the user wants a model with neither `n_ctx` nor `fit` to get a sensible size, not 512. Matching `llama-server`'s defaults does that without the provider inventing a policy of its own. The fitted size lands in `cfg.n_ctx`, so every context site already uses it and 2b reports it.

*Alternatives considered:*
- Leaving the provider as it is and having the agent set `fit = true` for local models. Rejected for this change: callers outside the agent would keep the 512 default, and the provider would keep differing from its upstream's tools.
- Using the model's trained size when the fit does not run, as `llama-server` does with `--fit off`. Deferred (proposal, Deferred): it changes how generation sizes its contexts, and nothing has checked that the trained size fits.
- Fitting by default only when `n_ctx` is unset (`fit.unwrap_or(n_ctx.is_none())`). Rejected: it ties the context size to placement, and leaves a large configured `n_ctx` unfitted, which is the case where fitting helps most. It also differs from llama.cpp.
- Folding both into one setting (for example `n_ctx = "auto"`). Rejected: the fit also decides placement, which matters with a fixed size too.

**2b. What is reported.** `LlamaCppProvider::capabilities` adds `with_context_window` when `self.cfg.n_ctx` holds a non-zero value, and nothing otherwise. After the load, `cfg.n_ctx` is the configured size or the fitted one (`with_fitted_n_ctx`), on a fresh and on a cached load.

- The body moves to a free `fn chat_capabilities(n_ctx: Option<u32>) -> ChatCapabilities`, so it is tested without a model.
- With `cfg.n_ctx` unset the provider reports nothing, because no single size exists then (Context). The agent uses its catalog or fallback, as today.
- llama.cpp rounds a context up to a multiple of 256. The reported size is the requested one, which is never larger than the real one. Tests compare the reported size with the configuration, not with `ctx.n_ctx()`.

*Alternative considered:* reporting 512 when nothing is set. Rejected: prefill and MTP do not use 512, so the report would be wrong for them, and it would make the agent stop nearly every request.

**2c. The warning.** A fresh (non-cached) load with `cfg.n_ctx` still unset logs one warning, from `log_memory_advisory`, which today only handles the set case. The reason is the first that applies:
1. `fit = false`;
2. the `fit_skip_reason` (a named setting, or a build without `common`);
3. otherwise the fit ran and picked nothing (no allocation fits, or the model path was unusable).

The text names the reason, says that the provider reports no context window and that generation uses llama.cpp's 512-token default, and says to set `n_ctx`.

**2d. Side effects of the default fit.** No context site changes, but more loads now have a fitted `cfg.n_ctx`:
- prefill and MTP contexts use the fitted size instead of sizing up to the trained size, as they already do with `fit = true`;
- a configured `n_ctx = 0` fails at load when the fit runs (`fit_params` rejects it), instead of on the first request;
- the model cache key holds `Offload::Fit` where it held `Offload::Fixed(None)`. A cached load keeps reusing its fitted size.

### 3. One helper decides the window

The provider's report needs no new plumbing in the agent. `SessionHandle::resolve_model` already copies the provider's `capabilities` onto `ModelProfile` once per run, so the report is on the profile as soon as decision 1 lands. `ModelProfile` gains no field. It gains one method, in `middleware/state.rs`:

```rust
impl ModelProfile {
    /// The model's context window: the provider's report, else the models.dev
    /// limit of `provider`/`model`. `None` when neither knows it.
    pub fn context_window(&self, provider: &str, model: &str) -> Option<NonZeroU64> {
        first_known_window(self.capabilities.context_window, || {
            get_model_info(provider, model)?.context_limit()
        })
    }
}

fn first_known_window(
    reported: Option<NonZeroU64>,
    catalog: impl FnOnce() -> Option<u64>,
) -> Option<NonZeroU64> {
    reported.or_else(|| catalog().and_then(NonZeroU64::new))
}
```

- The catalog is asked only when the provider reports nothing. A local model therefore needs no catalog lookup, and a hosted model does the lookups it does today.
- `first_known_window` is pure, so the precedence is tested without a catalog.
- A remote session needs no separate path. The client-side provider's capabilities are the host's contract capabilities, so the host's reported window is on the profile too.
- `resolve_model` does not change. `ProviderSnapshot` gains no field, and loses `llama_cpp_n_ctx` (decision 6).

*Alternatives considered:*
- A resolved field on `ModelProfile`, filled in `resolve_model` (the earlier draft). Rejected: it put the number in two places on one struct and broke struct literals of `ModelProfile`. Its only gain was removing catalog lookups that hosted models already do today.
- Writing the catalog value into `capabilities.context_window`. Rejected: the announcement (decision 5) fires only for a provider's own report, and could then no longer tell it from a catalog value.
- A configured-`n_ctx` step between the two sources, for providers whose configuration has that key. Rejected: only llama.cpp has the key, and it reports its window, so the step would never decide anything.

### 4. Readers call the helper

| Reader | Change |
|---|---|
| `ContextTurn::max_tokens` | Also takes `&ModelProfile`. `FromSession` uses `profile.context_window(provider, model)`, converted with `usize::try_from(window.get()).unwrap_or(usize::MAX)` (rule `num-cast-try-from`); else `fallback_max_tokens`, with the existing warning. `Manual` is unchanged: its own limit, else `fallback_max_tokens`. |
| Request preparation (`transitions.rs`) | `AgentConfig::context_window(&self, profile: &ModelProfile, provider: &str, model: &str) -> u32` returns the `context_window_override` test hook (`cfg(any(test, feature = "test-support"))`) first. Otherwise it returns `profile.context_window(provider, model)`, converted with `u32::try_from(window.get()).unwrap_or(u32::MAX)`, and unknown stays `u32::MAX`. It stays on `AgentConfig` so that no `cfg(test)` line hides the transitions' dispatch sites from `dispatch_coverage_tests`. The size check, the context hook's `context_window` and the existing override clamp all keep using this one value. |
| `output_limit.rs` `context_room` | Also takes `&ModelProfile`, and uses `profile.context_window(provider, model)`. |

Each reader already has the profile and the provider and model names in hand (`HookCx::profile`, `TurnEnv.model.profile`). After this, none of the three calls `get_model_info` itself, and each keeps its own meaning of an unknown window.

### 5. Announcement: after resolve, when the provider reports a window

Right after the prompt run's `execution::resolve_model` succeeds in `session_actor.rs`, the actor checks `model.profile.capabilities.context_window`. If it is `Some(window)`, it emits `ProviderChanged` with:
- `provider`, `model` and `config_id` from the handle's `LLMConfig`;
- `provider_node_id` from `SessionHandle::provider_node_id`;
- `context_limit: Some(window.get())`.

It is emitted through `AgentConfig::emit_event` on the session stream, before `run_turn`, so it precedes the run's `llm_request_start`. No window is resolved, compared or remembered.

The run is pinned to the binding it started with, and a model switch can commit (and announce the new model) while the run is still loading its model. Clients read `provider_changed` as the selection. So before emitting, the actor reads the session's control state, and it skips the announcement when the effective binding (`llm_config_id`, `provider_node_id`) is no longer the pinned one. The next run announces for the new model.

Native `/compact` (`resolve_model_once`) does not announce. It runs no model turn, and the next prompt run announces. Its compaction request reads the window through the same helper.

Session start and model switch are unchanged. They keep announcing the catalog limit, which is none for a local model, so the meter appears when the first run resolves the model.

```mermaid
sequenceDiagram
  participant UI as Client
  participant Actor as Session actor
  participant SP as SessionProvider
  participant LP as LlamaCppProvider
  UI->>Actor: session/new
  Actor-->>UI: provider_changed (catalog limit, none for a local model)
  UI->>Actor: prompt
  Actor->>SP: resolve_model
  SP->>LP: from_config (fit runs by default)
  LP-->>SP: capabilities.context_window = N
  SP-->>Actor: ModelProfile.capabilities.context_window = N
  Actor-->>UI: provider_changed (N), on every run
  loop each step
    Actor->>Actor: middleware, request prep, hooks, recovery call the helper
    Actor-->>UI: llm_request_end, then usage_update size N
  end
```

**Why every run, and why it is safe:**
- The fitted size is known only after a load, and it can differ between loads (Risks). An agent restart also replays session start with the catalog limit. Announcing on every run covers both without any state.
- Once the identity (provider, model, limit) matches the last one, the repeat is a no-op in all three `ProviderChanged` reducers:
  - `acp/shared.rs` `SessionUsageProjection::selects_other_model`;
  - the history-window summary;
  - the ACP replay fold.
- The first announcement on a fresh session changes the limit from `None` to N, which sends one `contextInvalidated` update. No measurement exists yet at that point.

*Alternatives considered:*
- Announcing only when the window differs from a declared one (the earlier draft). Rejected: it resolved the local provider configuration on every prompt run, and compared against the wrong configuration for a session routed to a mesh node.
- Announcing only when the window differs from the last announced limit. It stores fewer events but needs the last limit on the actor or a history read. It is the upgrade if event volume matters.
- Announcing from the cold provider build in `SessionHandle::snapshot`. Rejected: compaction and hosted builds also go through it, and it has no event sink.

### 6. Host-side quota reads the built provider

- `ProviderSnapshot::quota_inputs` already reads `self.provider.capabilities()` for the option support. It now takes `context_window` from the same value. `ProviderSnapshot::llama_cpp_n_ctx`, `ProviderQuotaInputs::llama_cpp_n_ctx` and `llama_cpp_context_limit` are removed, in all four snapshot literals and in `from_remote_contract`.
- `QuotaEstimate::for_chat` and `from_call` take `context_window: Option<NonZeroU64>`, and `from_call` drops its `> 0` filter.
- `RemoteProviderBackend::prepare_chat` drops the provider-name match. It already builds the provider before estimating, and passes `provider.capabilities().context_window`.

When the provider reports none, `from_call` keeps its existing ceiling: the catalog limit when the catalog has the model, else the caller's profile fallback. The agent host passes `fallback_context_tokens()` for that (`agent/remote/provider_host_backend.rs`); `RemoteProviderBackend` passes none. `Middleware::fallback_context_tokens` stays.

The ceiling changes in two cases, both for the better: a fitted size now caps the estimate, and a size set in the host's own provider configuration counts even when the request params do not carry it.

**Affected crates and builds:**
- `querymt` (chat), `qmt-llama-cpp` (native and GPU features; no wasm32 build exists for it), `querymt-agent-runtime` (`remote` paths for the quota and host; the rest unconditional), `querymt-remote`.
- Extism provider plugins (wasm32-wasip1) recompile against the new `ChatCapabilities`. They need no code change, because they build capabilities through `NONE` and builders, but they must still build.
- Python and mobile-ffi are unaffected beyond recompiling.

## Risks / Trade-offs

| Risk | Mitigation |
|---|---|
| The default fit can take most free memory. With `n_ctx` unset it picks up to the model's trained size, leaving only `fit_margin_mib` (1 GiB by default) free per device. On unified memory that squeezes everything else running. | `n_ctx` chooses a smaller size, `fit_margin_mib` leaves more free, `fit = false` restores the old behaviour. The fit logs the size it picked. Docs and CHANGELOG state the memory it can take. A default upper bound is deferred (proposal, Deferred). |
| The fit measures free memory once, at load, but the provider creates a full-size context on every request. If another process takes memory later, a request can run out, which on Metal or CUDA can abort the process. | Same exposure as `fit = true` today. Docs say to pin `n_ctx` or raise `fit_margin_mib` on a machine that runs other heavy work. |
| The fitted size is not stable. It depends on the memory free at load, and the model cache holds one model, so switching models and back fits again. A session's window can shrink between runs, and history that fit before then triggers compaction. | Each run announces the size it resolved, so the meter is right. Setting `n_ctx` pins the size. |
| A large fitted window is slow locally. Compaction is relative to the window, and every request decodes the whole prompt again. | `n_ctx` chooses a smaller size. |
| An image request needs a larger compute buffer (`n_ubatch` = `n_batch`) that the fit does not reserve. With a fitted size, image prefill now runs at that size too. | Same exposure generation has with `fit = true` today. The `fit_margin_mib` docs already say to raise it for large images. |
| The fit is skipped (`n_gpu_layers`, placement, `speculative`) or fails. The window is then unknown and generation runs at 512, so most agent requests fail in llama.cpp, as today. | The load warning names the reason and `n_ctx`. The single sizing rule that removes this case is deferred (proposal, Deferred). |
| The default fit lengthens every fitted load, and lets the fit choose `n_gpu_layers` for users with `n_ctx` set. | A model that already fits stays fully on the GPU. One that did not fit loads with layers or experts on the CPU instead of failing. `fit = false` restores the previous behaviour. |
| The request-size estimate undercounts, so llama.cpp still rejects a request the agent let through. | Out of scope (proposal Non-goals). |
| `#[non_exhaustive]` and the new field break struct literals of `ChatCapabilities` outside `querymt`. | One workspace test provider moves to builders. External crates get a compile error, not silent misbehaviour. |
| One extra `provider_changed` is stored per run for every session whose provider reports a window. | It is small, durable and idempotent in every reducer; dedupe was explicitly declined. |
| A mesh peer built before this change reports no window. | The client falls back to the catalog, which is today's behaviour. |

## Migration Plan

- No storage migration: `provider_changed` keeps its shape, and older stored events keep their catalog-derived limits.
- llama.cpp users who want the previous placement and memory profile set `fit = false`. Users who want a fitted placement with a smaller context set `n_ctx`.
- Roll back by reverting. Stored extra `provider_changed` events remain valid.
