# model-context-window Specification

## Purpose

Defines how the agent determines a model's effective context window, including for local models absent from the models.dev catalog, how a run uses it, and how it is reported to clients and mesh peers.

## Requirements

### Requirement: The effective context window has one precedence
A model's effective context window SHALL be the first known of:
- the window the provider reports;
- the model's models.dev context limit.

When neither is known, the window SHALL be unknown. A reported window of 0 SHALL count as no window.

#### Scenario: Provider-reported window wins over the catalog
- **WHEN** a session's provider reports a context window of 16,384 tokens and the catalog lists the model with 131,072
- **THEN** the run's effective context window is 16,384

#### Scenario: Catalog window used when the provider reports none
- **WHEN** a session uses a hosted model whose provider reports no window and the catalog lists 200,000
- **THEN** the run's effective context window is 200,000

#### Scenario: Window unknown when no source has one
- **WHEN** a session uses a model the catalog lacks, on a provider that reports no window
- **THEN** the run's effective context window is unknown

#### Scenario: A plugin reporting zero reports no window
- **WHEN** a provider plugin's capabilities carry `"context_window": 0`
- **THEN** the provider reports no context window and its other capabilities are kept

### Requirement: llama.cpp fits the model by default
Unless `fit` is set to `false`, the llama.cpp provider SHALL fit the model to free device memory at load. The fit SHALL pick the context size only when `n_ctx` is not configured; a configured `n_ctx` SHALL be kept. The existing conditions that skip a fit (`n_gpu_layers`, a device placement or `speculative` configured) SHALL still apply.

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

### Requirement: llama.cpp context parameters
The llama.cpp provider SHALL read two parameters that decide its context size:
- `fit`: boolean, unset by default and then read as `true`; `false` turns the fit off.
- `n_ctx`: unsigned integer, in tokens, unset by default; a configured `0` is not a valid size.

A value of the wrong type for either parameter SHALL be rejected when the provider configuration is parsed. When the fit runs, a configured `n_ctx` of `0` SHALL be rejected at load; when no fit runs, the provider SHALL report no context window for it and generation SHALL reject it. This differs from a provider-reported capability of 0, which counts as no window.

#### Scenario: Unset fit reads as on
- **WHEN** a llama.cpp model's configuration omits `fit`
- **THEN** the provider behaves as with `fit = true`

#### Scenario: Zero n_ctx is rejected when the fit runs
- **WHEN** a llama.cpp model is configured with `n_ctx = 0` and the fit runs
- **THEN** loading the model fails because `n_ctx` must be greater than zero

#### Scenario: Zero n_ctx reports no window without a fit
- **WHEN** a llama.cpp model is configured with `n_ctx = 0` and `fit = false`
- **THEN** the provider reports no context window
- **AND** generation rejects the request because `n_ctx` must be greater than zero

#### Scenario: Wrong parameter type is rejected
- **WHEN** a llama.cpp model's configuration sets `fit = "yes"`
- **THEN** parsing the provider configuration fails

### Requirement: llama.cpp reports the context size it was configured or fitted with
The llama.cpp provider SHALL report as its context window the configured `n_ctx`, else the size the fit picked. With neither, it SHALL report no context window.

#### Scenario: Configured n_ctx is reported
- **WHEN** a llama.cpp model is configured with `n_ctx = 32768`
- **THEN** the provider reports a context window of 32,768

#### Scenario: Fitted size is reported
- **WHEN** a llama.cpp model has no `n_ctx` and the fit picks 24,576 tokens
- **THEN** the provider reports a context window of 24,576

#### Scenario: Configured n_ctx wins over a fit
- **WHEN** a llama.cpp model is configured with `fit = true` and `n_ctx = 8192`
- **THEN** the provider reports a context window of 8,192

#### Scenario: No window is reported without a size
- **WHEN** a llama.cpp model is configured with `fit = false` and no `n_ctx`
- **THEN** the provider reports no context window

### Requirement: llama.cpp warns when no context size is set
When no `n_ctx` is configured and the fit is off, skipped or finds no allocation, the llama.cpp provider SHALL log a warning at load that names the reason and `n_ctx`. It SHALL then size its contexts as it did before this change.

#### Scenario: Fit turned off
- **WHEN** a llama.cpp model with `fit = false` and no `n_ctx` is loaded
- **THEN** the provider logs a warning that names `fit = false` and `n_ctx`

#### Scenario: Fit skipped by another setting
- **WHEN** a llama.cpp model with `n_gpu_layers = 99` and no `n_ctx` is loaded
- **THEN** no fit runs
- **AND** the provider logs a warning that names `n_gpu_layers` and `n_ctx`

#### Scenario: No allocation fits
- **WHEN** a llama.cpp model with no `n_ctx` is loaded and the fit finds no allocation that fits free device memory
- **THEN** the model loads unfitted
- **AND** the provider logs a warning that names `n_ctx`

#### Scenario: No warning when a size is set
- **WHEN** a llama.cpp model with `n_ctx = 8192` and `fit = false` is loaded
- **THEN** the provider logs no such warning

### Requirement: Every in-run reader uses the effective window
Within a run, these readers SHALL all use the run's effective context window:
- the context middleware's usage warning and auto-compaction threshold;
- request preparation's size check and its clamp of an output-cap override;
- the `context_window` given to context hooks;
- output-limit recovery's room calculation.

#### Scenario: Context warning uses the provider-reported window
- **WHEN** a llama.cpp model reports 16,384 tokens, `warn_at_percent = 80`, and context usage reaches 13,500 tokens
- **THEN** the run stores a `context_usage` notice that reports usage against 16,384 tokens

#### Scenario: Oversized request stopped before sending
- **WHEN** a llama.cpp model reports 8,192 tokens and the prepared request is estimated at 9,000 tokens
- **THEN** the run stops with a context-threshold stop and no model request is sent

#### Scenario: Context hooks see the reported window
- **WHEN** a llama.cpp model reports 16,384 tokens and a context hook is configured
- **THEN** the hook's input carries `context_window` 16,384

#### Scenario: Recovery room uses the reported window
- **WHEN** a model reports 8,192 tokens and a response that hit its output cap used 6,000 input tokens
- **THEN** output-limit recovery computes 2,192 tokens of room

### Requirement: The context middleware keeps its configured limits
A context middleware configured with a manual limit SHALL keep using that limit, whatever the run's effective context window is. A context middleware that reads the session's window SHALL use `fallback_max_tokens` only when the effective window is unknown.

#### Scenario: Manual limit is kept
- **WHEN** a model reports 16,384 tokens and the context middleware is configured with a manual limit of 8,000
- **THEN** the middleware's warning and compaction thresholds are computed against 8,000

#### Scenario: Unknown window keeps the middleware fallback
- **WHEN** the run's effective context window is unknown and the context middleware has `fallback_max_tokens = 32000`
- **THEN** the middleware's warning and compaction thresholds are computed against 32,000

### Requirement: A run announces the window its provider reports
After a run resolves its model, when the provider reports a context window, the agent SHALL emit `provider_changed` before the run's first model request. That event SHALL name the session's provider, model and configuration and SHALL carry the reported window as `context_limit`. A repeated announcement of the same window SHALL leave the session's context measurement unchanged.

#### Scenario: Fitted size announced after the model loads
- **WHEN** a session on a llama.cpp model with no `n_ctx` runs its first prompt and the fit picks 24,576 tokens
- **THEN** a `provider_changed` with `context_limit` 24,576 is emitted before the run's first `llm_request_start`
- **AND** the following `usage_update` reports `size` 24,576

#### Scenario: Repeated announcement keeps the measurement
- **WHEN** that session runs a second prompt and the provider reports 24,576 tokens again
- **THEN** the run emits `provider_changed` with `context_limit` 24,576
- **AND** the session's last context measurement is kept

#### Scenario: No announcement when the provider reports none
- **WHEN** a run resolves a hosted model whose provider reports no window
- **THEN** the run emits no `provider_changed`

### Requirement: Mesh peers see a hosted model's window
A model hosted on a mesh peer SHALL report to the requesting node the context window the host's provider reports. The host SHALL cap its quota reservation at that window. When the host's provider reports none, the host SHALL keep its existing ceiling: the catalog limit, or, for a model the catalog lacks, the hosting agent's `fallback_max_tokens`.

#### Scenario: Remote llama.cpp window reaches the client
- **WHEN** a session uses a llama.cpp model hosted on a mesh peer whose fit picked 24,576 tokens
- **THEN** the session's effective context window is 24,576

#### Scenario: Peer without the field falls back to the catalog
- **WHEN** a session uses a model hosted on a mesh peer whose contract carries no context window, and the catalog lists the model with 200,000 tokens
- **THEN** the session's effective context window is 200,000

#### Scenario: Host quota capped at the reported window
- **WHEN** a host's llama.cpp provider reports 8,192 tokens and a peer's request is estimated at 6,000 prompt tokens with a 4,000-token output cap
- **THEN** the host reserves 8,192 tokens for the request

#### Scenario: Host quota keeps the catalog ceiling
- **WHEN** a host's provider reports no window, the catalog lists the model with 200,000 tokens, and a peer's request is estimated at 6,000 prompt tokens with a 4,000-token output cap
- **THEN** the host reserves 10,000 tokens for the request
