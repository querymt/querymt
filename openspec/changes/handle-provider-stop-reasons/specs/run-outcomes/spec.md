# Spec Delta

## Purpose

Defines what the way a model reply finished does to a run, and how the end of a run is reported to in-process callers, delegations and schedules.

## ADDED Requirements

### Requirement: Chat Completions finish reasons are mapped
OpenAI-compatible Chat Completions replies SHALL map `length`, `model_length` and `model_context_window_exceeded` to length; `content_filter` and `sensitive` to content filter; and `error`, `network_error`, `insufficient_system_resource` and `aborted` to error. A reply with refusal text SHALL finish as content filter. Streamed and non-streamed replies SHALL map alike, and unknown values SHALL be logged.

#### Scenario: Refusal that ends with stop
- **WHEN** a reply has `refusal` text and `finish_reason` `stop`
- **THEN** its finish reason is content filter

#### Scenario: Null refusal field
- **WHEN** a reply has text, `refusal` null and `finish_reason` `stop`
- **THEN** its finish reason is stop

### Requirement: Gemini finish reasons are mapped
Gemini SHALL map safety, recitation and blocklist reasons and a blocked prompt to content filter; `MALFORMED_FUNCTION_CALL`, `MALFORMED_RESPONSE` and `UNEXPECTED_TOOL_CALL` to error; and other named early ends to other. `STOP` SHALL mean pending tool calls when the reply, over all its stream chunks, holds a function call.

#### Scenario: Finish reason in a chunk of its own
- **WHEN** a stream delivers two function calls in separate chunks and then a chunk with `STOP` and no call
- **THEN** the reply finishes as tool calls, with two calls that have different ids

#### Scenario: Blocked prompt
- **WHEN** a response has `promptFeedback.blockReason` and no candidates
- **THEN** the reply finishes as content filter

### Requirement: A failed reply is discarded and requested again
A reply that finishes as error SHALL NOT be stored, and none of its tool calls SHALL run. The request SHALL be sent again within the configured retry limits, and the run SHALL fail when they are used up. The cost of the discarded reply SHALL be recorded.

#### Scenario: Broken reply with a tool call
- **WHEN** a reply with a valid `edit` call finishes as error and the next reply is "done"
- **THEN** the call does not run and the run completes with "done"

### Requirement: Calls run only in a reply that finished
Valid tool calls SHALL run when a reply finishes as stop, tool calls, unknown or without a reason. When it finishes as length, content filter or other, every call SHALL get an error result instead. A content filter finish SHALL always stop the run.

#### Scenario: Refused reply with a call
- **WHEN** a reply with a valid call finishes as content filter
- **THEN** the call gets one error result, does not run, and the run stops with stop type `content_filter`

#### Scenario: Reply broken off without a call
- **WHEN** a reply without calls finishes as other
- **THEN** the run stops with stop type `other`

### Requirement: Summaries come from a finished reply
A compaction summary or a delegation summary SHALL be taken only from a reply that finished as stop, unknown or without a reason, and that holds no tool call.

#### Scenario: Compaction reply broken off
- **WHEN** the reply to a compaction request finishes as other
- **THEN** its text is not used as the summary

### Requirement: chat() returns what its own run ended with
The Rust `chat()` calls SHALL return the final text of the run their prompt started, for local and remote sessions. When the run did not complete they SHALL return an error that identifies the outcome and gives its reason.

#### Scenario: Reply cut off while reasoning
- **WHEN** a session has the reply "first" and the run of the next `chat()` is cut off before any text
- **THEN** that `chat()` returns an error with stop type `model_token_limit`, not "first"

#### Scenario: Built-in command
- **WHEN** `chat("/compact")` is called on an empty session
- **THEN** it returns "Nothing to compact: the conversation is empty"

#### Scenario: Remote session
- **WHEN** a prompt runs on another node of the mesh and the model replies "hello"
- **THEN** the reply the calling node receives says that the run completed with the text "hello"

### Requirement: Delegations and schedules use the run outcome
A delegation SHALL succeed only when the delegate's run completed; otherwise its failure SHALL give the reason of the stop. A scheduled run that stops on a refusal or a broken-off reply SHALL be recorded as failed. One that stops on a limit SHALL be recorded as completed.

#### Scenario: Delegate's reply broken off
- **WHEN** the provider breaks off a delegate's reply, so its ACP stop reason is `end_turn`
- **THEN** the parent gets a failed delegation that says the provider ended the response early

#### Scenario: Declined scheduled run
- **WHEN** a scheduled run is declined
- **THEN** a scheduled-execution-failed event with the reason is recorded
