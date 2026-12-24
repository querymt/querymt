# Spec Delta

## MODIFIED Requirements

### Requirement: A run announces the window its provider reports
After a run resolves its model, when the provider reports a context window, the agent SHALL emit `provider_changed` before the run's first model request, unless the session's most recent `provider_changed` already records the same selection and window. The event SHALL name the session's provider, model and configuration and carry the window as `context_limit`. A repeated event of the same window SHALL leave the session's context measurement unchanged.

#### Scenario: Fitted size announced after the model loads
- **WHEN** a session on a llama.cpp model with no `n_ctx` runs its first prompt and the fit picks 24,576 tokens
- **THEN** a `provider_changed` with `context_limit` 24,576 is emitted before the run's first `llm_request_start`
- **AND** the following `usage_update` reports `size` 24,576

#### Scenario: Repeated announcement stores nothing
- **WHEN** that session runs a second prompt, the provider reports 24,576 tokens again and the session's most recent `provider_changed`, read successfully, records them
- **THEN** the run emits and stores no `provider_changed`
- **AND** a client that is connected, or that loads the session, still shows `size` 24,576 in its `usage_update`

#### Scenario: Changed window is announced
- **WHEN** that session runs a later prompt and the provider reports 32,768 tokens
- **THEN** the run emits `provider_changed` with `context_limit` 32,768 before its first `llm_request_start`

#### Scenario: Unreadable record still announces
- **WHEN** a run's provider reports a window and the session's most recent `provider_changed` cannot be read
- **THEN** the run does not fail and emits `provider_changed` with the reported window

#### Scenario: Repeated announcement keeps the measurement
- **WHEN** a session's journal, written by an older version or received from an older peer, holds `provider_changed` with `context_limit` 24,576 twice, with a measurement between them
- **THEN** the session's last context measurement is kept

#### Scenario: No announcement when the provider reports none
- **WHEN** a run resolves a hosted model whose provider reports no window
- **THEN** the run emits no `provider_changed`
