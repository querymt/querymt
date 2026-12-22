# Spec Delta

## MODIFIED Requirements

### Requirement: Stop reasons map to generic finish reasons
Anthropic stop reasons SHALL map to finish reasons as follows:
- `end_turn` and `stop_sequence` → stop;
- `tool_use` → tool calls;
- `max_tokens` and `model_context_window_exceeded` → length;
- `refusal` → content filter;
- `pause_turn` → other;
- `schema_enforcement_failed` → error;
- any unknown value → unknown.

Streaming and non-streaming paths SHALL use the same mapping. For `refusal`, the reported `stop_details.category` SHALL be logged when present.

#### Scenario: Context window exhausted
- **WHEN** a response ends with `model_context_window_exceeded`
- **THEN** the finish reason is length

#### Scenario: Refusal
- **WHEN** a response ends with `refusal`
- **THEN** the finish reason is content filter

#### Scenario: Strict tool schema not kept
- **WHEN** a response ends with `schema_enforcement_failed`
- **THEN** the finish reason is error

## ADDED Requirements

### Requirement: Refusal explanations are kept
For a `refusal` with a non-empty `stop_details.explanation`, the reply SHALL hold the explanation as refusal text, apart from its ordinary text, on the streaming and the non-streaming path.

#### Scenario: Refusal with an explanation
- **WHEN** a response ends with `refusal` and `stop_details.explanation` "Declined: cyber harm."
- **THEN** the reply's refusal text is "Declined: cyber harm." and its ordinary text does not contain it
