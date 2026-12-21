# Spec Delta

## MODIFIED Requirements

### Requirement: Speculative decoding reuses with its draft state
A request with speculative decoding (any `speculative.type`: `mtp`, `dflash` or `dflash2`) SHALL reuse under the same rules. The target and the draft state SHALL be kept, checkpointed and restored together, so that after preparation both stand at the same position. Draft tokens the target rejected SHALL NOT remain in the kept state.

#### Scenario: Speculative request continues a conversation
- **GIVEN** a completed speculative request with a prompt of 8,238 tokens
- **WHEN** the next speculative request's prompt starts with those tokens
- **THEN** it reuses as a request without speculative decoding would, and its usage reports the reused tokens as `cache_read`

#### Scenario: Rejected drafts are not kept
- **GIVEN** a speculative request during which the target rejected draft tokens
- **WHEN** the next request is prepared
- **THEN** the kept tokens are the prompt and the accepted reply tokens only

#### Scenario: Draft state cannot be restored
- **WHEN** a checkpoint's draft state cannot be restored for a speculative request
- **THEN** the whole prompt is processed for target and draft, and the reply is still generated

#### Scenario: Switching speculative decoding on or off
- **WHEN** a request with `speculative` follows one without it on the same model, or the other way round
- **THEN** the kept context is released and the whole prompt is processed

#### Scenario: DFlash request continues a conversation
- **GIVEN** a completed request with `speculative = { type = "dflash", model = <a DFlash draft> }`
- **WHEN** the next request's prompt starts with that request's prompt and reply
- **THEN** it reports the shared tokens as `cache_read`, and its reply equals the reply of the same request run without a kept context at temperature 0

#### Scenario: Changing the speculative type releases the kept context
- **WHEN** a request with `speculative.type = "dflash"` follows one with `speculative.type = "mtp"` on the same target model
- **THEN** the kept context is released and the whole prompt is processed
