# run-history-consistency Specification

## Purpose

Keeps the conversation history a run sends to the model identical to the history stored for the session, so that reloading a session never changes what the model has already seen. A run holds the stored messages, and one projection turns them into what a provider is sent.

## Requirements

### Requirement: History sent in a run matches the stored session
At every model request of a run, the durable messages sent SHALL equal, in order and content, the messages that loading the stored session at that moment and preparing the same request would send. Cache hints and the request-scoped tail are not part of the comparison.

#### Scenario: Request after a tool step matches a reload
- **WHEN** a run stores an assistant reply with tool calls and their results and prepares the next model request
- **THEN** the durable messages of that request equal those of a request prepared from a fresh load of the session

#### Scenario: Request after a reply with provider reasoning matches a reload
- **WHEN** a run stores an assistant reply that carries provider-native reasoning (a signature or encrypted content) and tool calls, stores their results and prepares the next model request for the same provider and model
- **THEN** the durable messages of that request, the native reasoning included, equal those of a request prepared from a fresh load of the session

#### Scenario: Request after a stored tool change matches a reload
- **WHEN** a tool baseline and then a tool change are stored for a provider that takes tool changes as messages
- **THEN** the durable messages and the tool list of the next request equal those of a request prepared from a fresh load of the session

#### Scenario: Request after a stored notice matches a reload
- **WHEN** a notice is stored before a model request
- **THEN** the durable messages of that request equal those of a request prepared from a fresh load of the session

#### Scenario: Request after a mid-run compaction matches a reload
- **WHEN** history is compacted in the middle of a run and the run prepares its next model request
- **THEN** the durable messages of that request equal those of a request prepared from a fresh load of the session

#### Scenario: First request of the next run continues the previous one
- **WHEN** a run completes without end-of-run pruning changing any message, and the session starts another run
- **THEN** the durable messages of the new run's first request begin with the durable messages of the previous run's last request

### Requirement: One projection builds every request from the stored messages
The messages of a model request and of a compaction request SHALL be produced from the session's stored messages by the same projection, which SHALL be the only place that decides how a stored part is sent. For the same stored messages and the same target (provider, protocol, model, endpoint, prompt size limit, and whether the provider takes tool changes as messages) it SHALL produce the same messages.

#### Scenario: Notice is sent as user text
- **WHEN** the stored history holds a notice
- **THEN** a model request and a compaction request both carry its text as user text at its position

#### Scenario: Baseline is the tool list and never a message
- **WHEN** the stored history holds a tool baseline and the request is for a provider that takes tool changes as messages
- **THEN** the request's tool list is the baseline's and no message of the request represents the baseline

#### Scenario: Tool changes follow the provider's declaration
- **WHEN** the stored history holds a tool change after the baseline in effect
- **THEN** a request for a provider that takes tool changes as messages contains it at its position
- **AND** a request for a provider that does not, and a compaction request, do not contain it

#### Scenario: Native output is replayed only to its origin
- **WHEN** the stored history holds an assistant reply with provider-native reasoning
- **THEN** a request for the provider and model that produced it carries the native form
- **AND** a request for another model carries the portable form

### Requirement: State read from the history follows the history
What a run reads from its history (the tool baseline in effect, the most recent mode reminder, the number of user turns) SHALL be what the stored messages hold at that moment, including after a compaction or an undo in the same run.

#### Scenario: Mode reminder compacted away is stored again
- **WHEN** a compaction removes the stored mode reminder and the session is still in that mode
- **THEN** the next request of the same run stores the reminder again

#### Scenario: Baseline compacted away is stored again
- **WHEN** a compaction removes the stored tool baseline on a provider that takes tool changes as messages
- **THEN** the next request of the same run stores a new baseline and leads with the tools offered now

### Requirement: Token estimates of a history agree
Every token estimate the agent makes of a session's history SHALL be computed by the same estimate over the projected request: the request budget, the figure that starts a compaction, the before and after figures of a compaction, and the delegation summary budget. The estimate SHALL count every part the request sends, including steering, reasoning, compaction summaries, tool-change definitions and the tool list.

#### Scenario: Compaction figure equals the request estimate
- **WHEN** a history holds steering messages, reasoning and a tool change, and a compaction starts
- **THEN** the token count reported at the start of the compaction equals the estimate of a model request prepared from the same history without its tail

#### Scenario: Tool-change definitions are counted
- **WHEN** a stored tool change adds a tool whose definition is 4,000 bytes
- **THEN** every estimate of that history grows by the estimate of that definition

### Requirement: Skipped tool results are stored before the steering that skipped them
When steering is applied before a tool batch starts, every call of the batch SHALL get one skipped result, and the message holding those results SHALL be stored directly after the assistant message that made the calls and before the steering message. The stored order SHALL be the order sent to the model.

#### Scenario: Steering arrives before a tool batch
- **WHEN** the model requests two tool calls and steering is applied before either runs
- **THEN** the stored history holds the assistant message, then one message with two skipped results, then the steering message
- **AND** the next model request sends them in that order

#### Scenario: Steering arrives while tools run
- **WHEN** steering is accepted while a tool batch is running
- **THEN** the batch finishes, its results are stored directly after the assistant message, and the steering message is stored after them before the next model request

### Requirement: A message that cannot be stored is not sent
When storing a message fails, the run SHALL fail with that error, and no later model request of that run SHALL contain the message.

#### Scenario: Storing an assistant reply fails
- **WHEN** the store rejects the write of an assistant reply
- **THEN** the run fails and no further model request is sent in that run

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
- **THEN** no notice with source `compaction` is stored, and the next stored user message is the user's next prompt, or, when repository cards are restored, the user message holding those cards, stored directly after the summary and before the user's next prompt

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
