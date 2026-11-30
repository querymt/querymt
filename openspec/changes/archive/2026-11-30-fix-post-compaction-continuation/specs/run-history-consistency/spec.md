# Spec Delta

## ADDED Requirements

### Requirement: A model request ends with a user turn
Every model request SHALL end with a user-role message: a prompt, tool results, a notice, or request-scoped context. This holds for every provider and protocol. No provider SHALL be asked to continue an assistant message, and a run SHALL NOT fail because of this shape. A request about to be sent that does not end with a user-role message SHALL be completed with a request-scoped continuation that is never stored, an error SHALL be logged, and an error notice event SHALL be emitted.

#### Scenario: Request after automatic compaction ends with a user turn
- **WHEN** a run is compacted automatically, its agent mode has no reminder, no repository cards are restored and no request tail is configured
- **THEN** the next model request ends with a user message that follows the summary

#### Scenario: Same request shape for every provider
- **WHEN** the same run is compacted automatically with an Anthropic, an OpenAI Chat Completions, an OpenAI Responses, a Google and a llama.cpp model
- **THEN** each next request ends with the same user message after the summary, and no provider receives an assistant message as the last message

#### Scenario: Outgoing request ending on an assistant message is completed and reported
- **WHEN** the request about to be sent ends with an assistant message after all stored notices and the request tail
- **THEN** the request is sent with a continuation user message appended, nothing extra is stored, an error is logged and an error notice event is emitted

#### Scenario: Request after a provider that refuses prefill
- **WHEN** a run on a model that rejects assistant prefill, on a provider that stores a tool baseline after the summary, is compacted automatically and continues
- **THEN** the next request is accepted and the run continues its work instead of failing with an invalid-request error

### Requirement: A context hook cannot end a request on an assistant message
A context hook replacement whose last message is not user-role, for messages that ended on a user-role message, SHALL be rejected with a control notice, and the messages the hook received SHALL be used.

#### Scenario: Context hook that ends the request on an assistant message
- **WHEN** a context hook returns replacement messages that end with an assistant message, for a request whose messages ended with a user message
- **THEN** the replacement is rejected with a control notice, the request is sent with the messages the hook received, and it ends with a user message

### Requirement: A stored history that ends on a summary or a reply is completed before the request
When, after the queued notices are stored, the stored message a request follows (ignoring tool records) is a compaction summary or an assistant reply without tool calls, the run SHALL store a continuation notice with source `compaction` before the request, log an error naming the session and what the history follows, and emit an error notice event.

#### Scenario: Stored history that ends on a compaction summary is completed and reported
- **WHEN** a run prepares a request and its stored history, ignoring tool records, ends on a compaction summary with no notice after it
- **THEN** a notice with source `compaction` is stored before the request, the request ends with that notice, an error is logged naming the session and what the history follows, and an error notice event is emitted

### Requirement: Automatic compaction continues the run with a stored notice
After an automatic compaction, the run SHALL store a continuation notice with source `compaction` before its next model request. The notice SHALL tell the model to continue the task from the summary, and it SHALL be stored in the same user message as any other notice queued for that request. Manual `/compact` SHALL NOT store a continuation notice.

#### Scenario: Continuation notice after automatic compaction
- **WHEN** a run reaches the context threshold and is compacted automatically
- **THEN** a notice with source `compaction` is stored after the summary and before the next model request
- **AND** loading the session shows that notice after the compaction

#### Scenario: Continuation and mode reminder share one message
- **WHEN** a run in a mode that has a reminder is compacted automatically
- **THEN** one user message after the summary holds both the mode reminder and the continuation notice

#### Scenario: Manual compaction stores no continuation
- **WHEN** the user runs `/compact`
- **THEN** no notice with source `compaction` is stored, and the next stored user message is the user's next prompt

#### Scenario: Older build loads the continuation notice
- **WHEN** a build that does not know the source `compaction` loads a session that holds the notice
- **THEN** the history loads and the notice text is still sent to the model

### Requirement: Notices not yet sent survive compaction
A notice queued or stored for a model request that was never sent SHALL be stored again after a compaction boundary, verbatim and in its original order. This SHALL hold whether the compaction was triggered before the notices were stored or after the prepared request exceeded the context window. A notice SHALL NOT be stored twice after one boundary.

#### Scenario: Stop-hook continuation survives a compaction before notices are stored
- **WHEN** a Stop hook asks the run to continue with a reason, and the next step reaches the compaction threshold before the notice is stored
- **THEN** the notice with the Stop hook's reason is stored after the summary

#### Scenario: Stop-hook continuation survives a compaction after notices are stored
- **WHEN** a Stop hook asks the run to continue with a reason, its notice is stored, and the prepared request then exceeds the context window and triggers compaction
- **THEN** the notice with the Stop hook's reason is stored again after the summary, not only paraphrased inside it

#### Scenario: Mode reminder is not duplicated
- **WHEN** a mode reminder was stored for the request that triggered compaction
- **THEN** exactly one mode reminder follows the summary

### Requirement: Restored repository cards stay at the compaction boundary
Repository cards restored after a compaction SHALL be stored as one user message directly after the summary, when the compaction is committed, for automatic and manual compaction alike. After an automatic compaction, the carried-over notices, the mode reminder and the continuation notice SHALL be stored as one further user message before the next model request.

#### Scenario: Repository cards and continuation after an automatic compaction
- **WHEN** repository knowledge delivery is enabled, recent repository cards are restored after an automatic compaction, and the continuation notice is stored
- **THEN** the history after the summary holds one user message with the restored cards, followed by one user message with the notices, and the next request ends with the notices

#### Scenario: Restored cards survive a run that ends before its next request
- **WHEN** recent repository cards are restored after an automatic compaction and the run is cancelled before its next model request
- **THEN** the restored cards are stored after the summary, and the next run's first request includes them

#### Scenario: Restored cards after a manual compaction
- **WHEN** recent repository cards are restored after `/compact`
- **THEN** they are stored as one user message after the summary
