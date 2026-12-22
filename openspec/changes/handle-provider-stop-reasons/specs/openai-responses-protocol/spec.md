# Spec Delta

## MODIFIED Requirements

### Requirement: Responses status and usage retain meaning
Responses parsing SHALL preserve structured items, refusal data, annotations, terminal cause, provider failure details, and available partial output. Token counts SHALL normalize to QueryMT's non-overlapping cached-input, ordinary-input, reasoning-output, and ordinary-output categories. Unsupported provider actions requiring local participation SHALL fail explicitly and never enter the local function executor.

#### Scenario: Completed function response
- **WHEN** a successful response contains two local function calls plus reasoning and text
- **THEN** both calls remain available for execution, ordered output remains intact, and cached/reasoning tokens are counted once.

#### Scenario: Function call appears only in final snapshot
- **WHEN** streaming deltas omit a function-call item but the final completed response snapshot contains it
- **THEN** snapshot reconciliation adds the call before terminal classification
- **AND** the result indicates pending tool execution rather than stop.

#### Scenario: Incomplete or failed response
- **WHEN** a streaming or non-streaming response is incomplete or failed after producing output items
- **THEN** the outcome retains its partial canonical output together with the terminal cause or classified error
- **AND** it does not report successful stop or dispatch incomplete calls.

## ADDED Requirements

### Requirement: Completed responses finish by what they hold
The parser SHALL reconcile any final response snapshot before deriving terminal meaning. Completed responses with supported local calls, including calls discovered only in the final snapshot, SHALL indicate pending tool execution; completed responses without such calls SHALL indicate stop. A completed response that holds refusal text SHALL indicate content filter, whatever else it holds.

#### Scenario: Completed response with a refusal
- **WHEN** a streaming or non-streaming response is `completed` and its message holds a refusal part "I can't help."
- **THEN** the finish reason is content filter and the reply's refusal text is "I can't help."
